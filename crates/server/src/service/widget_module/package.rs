use std::collections::HashMap;
use std::io::{Cursor, Read};

use super::WidgetModuleError;

/// In-memory representation of a module package, addressable by path.
pub struct UnpackedPackage {
    pub entries: HashMap<String, Vec<u8>>,
}

impl UnpackedPackage {
    /// A single-file package: entry_path is treated as the only file name.
    pub fn from_single_file(entry_path: &str, code: Vec<u8>) -> Self {
        let mut entries = HashMap::new();
        entries.insert(entry_path.to_string(), code);
        Self { entries }
    }

    /// Unpack a zip blob (defends against zip-slip, oversize entries, and
    /// zip-bomb style total uncompressed size or excessive entry counts).
    pub fn from_zip(blob: &[u8]) -> Result<Self, WidgetModuleError> {
        const MAX_ENTRY_BYTES: u64 = 5 * 1024 * 1024;
        const MAX_ZIP_ENTRIES: usize = 64;
        const MAX_TOTAL_UNCOMPRESSED: u64 = 32 * 1024 * 1024;

        let reader = Cursor::new(blob);
        let mut zip = zip::ZipArchive::new(reader)
            .map_err(|e| WidgetModuleError::ManifestExtraction(format!("invalid zip: {e}")))?;
        if zip.len() > MAX_ZIP_ENTRIES {
            return Err(WidgetModuleError::ManifestExtraction(
                "too many entries".into(),
            ));
        }
        let mut entries = HashMap::new();
        let mut total: u64 = 0;
        for i in 0..zip.len() {
            let mut entry = zip
                .by_index(i)
                .map_err(|e| WidgetModuleError::ManifestExtraction(format!("zip entry: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry
                .enclosed_name()
                .ok_or(WidgetModuleError::InvalidAssetPath)?
                .to_string_lossy()
                .to_string();
            if entry.size() > MAX_ENTRY_BYTES {
                return Err(WidgetModuleError::ManifestExtraction(format!(
                    "entry too large: {name}"
                )));
            }
            let remaining_total = MAX_TOTAL_UNCOMPRESSED.saturating_sub(total);
            if entry.size() > remaining_total {
                return Err(WidgetModuleError::ManifestExtraction(
                    "zip too large".into(),
                ));
            }
            let entry_cap = MAX_ENTRY_BYTES.min(remaining_total);
            // Cap initial preallocation so a forged large header cannot force an
            // oversized allocation before decompression begins, and cap actual
            // decompressed bytes with `Read::take(entry_cap + 1)` so a forged
            // small header cannot trigger unbounded decompression (zip-bomb OOM).
            let mut buf = Vec::with_capacity(entry.size().min(entry_cap).min(64 * 1024) as usize);
            (&mut entry)
                .take(entry_cap.saturating_add(1))
                .read_to_end(&mut buf)
                .map_err(|e| WidgetModuleError::ManifestExtraction(format!("read: {e}")))?;
            let actual_len = buf.len() as u64;
            if actual_len > MAX_ENTRY_BYTES {
                return Err(WidgetModuleError::ManifestExtraction(format!(
                    "entry too large: {name}"
                )));
            }
            total = total.saturating_add(actual_len);
            if total > MAX_TOTAL_UNCOMPRESSED {
                return Err(WidgetModuleError::ManifestExtraction(
                    "zip too large".into(),
                ));
            }
            entries.insert(name, buf);
        }
        Ok(Self { entries })
    }

    /// Extract a single file from a zip blob without decompressing sibling entries,
    /// enforcing the same zip-slip, entry-count, and zip-bomb bounds as `from_zip`.
    pub fn extract_single_from_zip(
        blob: &[u8],
        target_path: &str,
    ) -> Result<Option<Vec<u8>>, WidgetModuleError> {
        const MAX_ENTRY_BYTES: u64 = 5 * 1024 * 1024;
        const MAX_ZIP_ENTRIES: usize = 64;

        let normalised = target_path.trim_start_matches('/');
        if normalised.is_empty() || normalised.contains("..") {
            return Err(WidgetModuleError::InvalidAssetPath);
        }

        let reader = Cursor::new(blob);
        let mut zip = zip::ZipArchive::new(reader)
            .map_err(|e| WidgetModuleError::ManifestExtraction(format!("invalid zip: {e}")))?;
        if zip.len() > MAX_ZIP_ENTRIES {
            return Err(WidgetModuleError::ManifestExtraction(
                "too many entries".into(),
            ));
        }

        for i in 0..zip.len() {
            let mut entry = zip
                .by_index(i)
                .map_err(|e| WidgetModuleError::ManifestExtraction(format!("zip entry: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry
                .enclosed_name()
                .ok_or(WidgetModuleError::InvalidAssetPath)?
                .to_string_lossy()
                .to_string();
            if name != normalised {
                continue;
            }
            if entry.size() > MAX_ENTRY_BYTES {
                return Err(WidgetModuleError::ManifestExtraction(format!(
                    "entry too large: {name}"
                )));
            }
            let mut buf =
                Vec::with_capacity(entry.size().min(MAX_ENTRY_BYTES).min(64 * 1024) as usize);
            (&mut entry)
                .take(MAX_ENTRY_BYTES.saturating_add(1))
                .read_to_end(&mut buf)
                .map_err(|e| WidgetModuleError::ManifestExtraction(format!("read: {e}")))?;
            if buf.len() as u64 > MAX_ENTRY_BYTES {
                return Err(WidgetModuleError::ManifestExtraction(format!(
                    "entry too large: {name}"
                )));
            }
            return Ok(Some(buf));
        }
        Ok(None)
    }

    pub fn get(&self, path: &str) -> Option<&[u8]> {
        let normalised = path.trim_start_matches('/');
        if normalised.contains("..") {
            return None;
        }
        self.entries.get(normalised).map(|v| v.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    /// Build a valid deflated ZIP archive, then forge every entry's declared
    /// uncompressed size in both Local File Headers and Central Directory Headers
    /// to `forged_uncompressed_size` so header-only size checks are bypassed.
    fn build_forged_size_zip(files: &[(&str, usize)], forged_uncompressed_size: u32) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated);
            for (name, real_size) in files {
                writer.start_file(*name, options).unwrap();
                writer.write_all(&vec![0u8; *real_size]).unwrap();
            }
            writer.finish().unwrap();
        }
        let mut bytes = cursor.into_inner();
        let forged = forged_uncompressed_size.to_le_bytes();

        // Patch Local File Header (0x04034b50) uncompressed_size at offset +22..+26
        // and Central Directory Header (0x02014b50) uncompressed_size at offset +24..+28.
        let mut i = 0;
        while i + 28 <= bytes.len() {
            if &bytes[i..i + 4] == b"PK\x03\x04" {
                bytes[i + 22..i + 26].copy_from_slice(&forged);
                i += 26;
            } else if &bytes[i..i + 4] == b"PK\x01\x02" {
                bytes[i + 24..i + 28].copy_from_slice(&forged);
                i += 28;
            } else {
                i += 1;
            }
        }
        bytes
    }

    #[test]
    fn from_zip_rejects_forged_header_single_entry_zip_bomb() {
        // Real uncompressed size (6 MiB) exceeds MAX_ENTRY_BYTES (5 MiB), while
        // the ZIP headers lie and declare only 10 bytes.
        let blob = build_forged_size_zip(&[("index.js", 6 * 1024 * 1024)], 10);
        let err = match UnpackedPackage::from_zip(&blob) {
            Ok(_) => panic!("forged-header oversized entry must be rejected"),
            Err(err) => err,
        };
        assert!(
            matches!(err, WidgetModuleError::ManifestExtraction(ref m) if m.contains("entry too large")),
            "expected entry too large error, got {err:?}"
        );
    }

    #[test]
    fn from_zip_rejects_forged_header_total_uncompressed_zip_bomb() {
        // 9 entries of 4 MiB each (each < 5 MiB limit, total 36 MiB > 32 MiB limit),
        // all declaring only 10 bytes in their ZIP headers.
        let files: Vec<(String, usize)> = (0..9)
            .map(|i| (format!("part-{i}.js"), 4 * 1024 * 1024))
            .collect();
        let file_refs: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let blob = build_forged_size_zip(&file_refs, 10);
        let err = match UnpackedPackage::from_zip(&blob) {
            Ok(_) => panic!("forged-header oversized total zip must be rejected"),
            Err(err) => err,
        };
        assert!(
            matches!(err, WidgetModuleError::ManifestExtraction(ref m) if m.contains("zip too large")),
            "expected zip too large error, got {err:?}"
        );
    }

    #[test]
    fn extract_single_from_zip_returns_target_and_enforces_bounds() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer.start_file("sub/index.js", options).unwrap();
            writer.write_all(b"export default 42;").unwrap();
            writer.start_file("assets/big.bin", options).unwrap();
            writer.write_all(&vec![7u8; 64 * 1024]).unwrap();
            writer.finish().unwrap();
        }
        let blob = cursor.into_inner();

        let found = UnpackedPackage::extract_single_from_zip(&blob, "sub/index.js")
            .unwrap()
            .expect("target must be found");
        assert_eq!(found, b"export default 42;");

        let missing = UnpackedPackage::extract_single_from_zip(&blob, "sub/missing.js").unwrap();
        assert!(missing.is_none());

        let err = UnpackedPackage::extract_single_from_zip(&blob, "../escape.js").unwrap_err();
        assert!(matches!(err, WidgetModuleError::InvalidAssetPath));

        let bomb = build_forged_size_zip(&[("index.js", 6 * 1024 * 1024)], 10);
        let bomb_err = UnpackedPackage::extract_single_from_zip(&bomb, "index.js").unwrap_err();
        assert!(
            matches!(bomb_err, WidgetModuleError::ManifestExtraction(ref m) if m.contains("entry too large")),
            "expected entry too large error, got {bomb_err:?}"
        );
    }
}
