use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use dashmap::DashMap;
use serverbee_common::constants::MAX_FILE_CHUNK_SIZE;
use serverbee_common::protocol::AgentMessage;
use serverbee_common::types::{FileEntry, FileType};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, mpsc};

use crate::config::FileConfig;

/// Events produced by background file transfer tasks, sent to the reporter loop.
#[allow(clippy::enum_variant_names)]
pub enum FileEvent {
    DownloadReady {
        transfer_id: String,
        size: u64,
    },
    DownloadChunk {
        transfer_id: String,
        offset: u64,
        data: String,
    },
    DownloadEnd {
        transfer_id: String,
    },
    DownloadError {
        transfer_id: String,
        error: String,
    },
}

impl From<FileEvent> for AgentMessage {
    fn from(event: FileEvent) -> Self {
        match event {
            FileEvent::DownloadReady { transfer_id, size } => {
                AgentMessage::FileDownloadReady { transfer_id, size }
            }
            FileEvent::DownloadChunk {
                transfer_id,
                offset,
                data,
            } => AgentMessage::FileDownloadChunk {
                transfer_id,
                offset,
                data,
            },
            FileEvent::DownloadEnd { transfer_id } => AgentMessage::FileDownloadEnd { transfer_id },
            FileEvent::DownloadError { transfer_id, error } => {
                AgentMessage::FileDownloadError { transfer_id, error }
            }
        }
    }
}

struct UploadInner {
    file: Option<tokio::fs::File>,
    size: u64,
    next_offset: u64,
}

struct UploadHandle {
    path: PathBuf,
    tmp_path: PathBuf,
    inner: Arc<Mutex<UploadInner>>,
}

/// Transfer IDs cancelled by [`FileManager::cancel_all_transfers`].
pub struct CancelledTransfers {
    pub downloads: Vec<String>,
    pub uploads: Vec<String>,
}

struct DownloadState {
    handle: tokio::task::JoinHandle<()>,
}

pub struct FileManager {
    config: FileConfig,
    canonical_roots: Vec<PathBuf>,
    active_downloads: Arc<DashMap<String, DownloadState>>,
    active_uploads: DashMap<String, UploadHandle>,
    active_upload_targets: DashMap<PathBuf, String>,
    upload_start_lock: Mutex<()>,
}

impl FileManager {
    pub fn new(config: FileConfig) -> Self {
        let canonical_roots: Vec<PathBuf> = config
            .root_paths
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
            .collect();
        Self {
            config,
            canonical_roots,
            active_downloads: Arc::new(DashMap::new()),
            active_uploads: DashMap::new(),
            active_upload_targets: DashMap::new(),
            upload_start_lock: Mutex::new(()),
        }
    }

    /// Check local file configuration. The Reporter owns capability admission.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Validate that the given path is within an allowed root and does not match deny patterns.
    pub fn validate_path(&self, path: &str) -> anyhow::Result<PathBuf> {
        if self.config.root_paths.is_empty() {
            anyhow::bail!("No root paths configured");
        }

        let canonical = std::fs::canonicalize(path)
            .map_err(|e| anyhow::anyhow!("Cannot resolve path '{}': {}", path, e))?;

        let within_root = self
            .canonical_roots
            .iter()
            .any(|root_canonical| canonical.starts_with(root_canonical));

        if !within_root {
            anyhow::bail!("Path '{}' is outside allowed root paths", path);
        }

        // Check deny patterns against the filename
        if let Some(filename) = canonical.file_name().and_then(|f| f.to_str()) {
            for pattern in &self.config.deny_patterns {
                if matches_deny_pattern(filename, pattern) {
                    anyhow::bail!("Path '{}' matches deny pattern '{}'", path, pattern);
                }
            }
        }

        Ok(canonical)
    }

    /// List directory entries, sorted with directories first, then alphabetically.
    /// When path is outside root_paths but is an ancestor of one or more root_paths,
    /// returns those root_paths as virtual directory entries for navigation.
    pub async fn list_dir(&self, path: &str) -> anyhow::Result<Vec<FileEntry>> {
        if self.config.root_paths.is_empty() {
            anyhow::bail!("No root paths configured");
        }

        // Try normal validation first
        match self.validate_path(path) {
            Ok(canonical) => {
                // Path is within root_paths, list normally
                return self.list_dir_entries(&canonical).await;
            }
            Err(_) => {
                // Path is outside root_paths. Check if it's an ancestor of any root_path.
                // If so, return those root_paths as virtual directory entries.
                let request_path = if path == "/" {
                    std::path::PathBuf::from("/")
                } else {
                    std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path))
                };

                let mut entries = Vec::new();
                for root_canonical in &self.canonical_roots {
                    if root_canonical.starts_with(&request_path) {
                        let name = root_canonical.to_string_lossy().to_string();
                        let metadata = tokio::fs::metadata(root_canonical).await.ok();
                        let modified = metadata
                            .as_ref()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                        let (permissions, owner, group) = metadata
                            .as_ref()
                            .map(get_platform_metadata)
                            .unwrap_or_default();
                        entries.push(FileEntry {
                            name,
                            path: root_canonical.to_string_lossy().to_string(),
                            file_type: FileType::Directory,
                            size,
                            modified,
                            permissions,
                            owner,
                            group,
                        });
                    }
                }

                if entries.is_empty() {
                    anyhow::bail!("Path '{}' is outside allowed root paths", path);
                }
                entries.sort_by_key(|a| a.name.to_lowercase());
                Ok(entries)
            }
        }
    }

    async fn list_dir_entries(
        &self,
        canonical: &std::path::Path,
    ) -> anyhow::Result<Vec<FileEntry>> {
        let dir_path = canonical.to_path_buf();
        tokio::task::spawn_blocking(move || list_dir_entries_blocking(&dir_path))
            .await
            .map_err(|e| anyhow::anyhow!("Directory listing task failed: {e}"))?
    }

    /// Get metadata for a single file or directory.
    pub async fn stat(&self, path: &str) -> anyhow::Result<FileEntry> {
        let canonical = self.validate_path(path)?;
        let metadata = tokio::fs::metadata(&canonical).await?;

        let file_type = if metadata.is_dir() {
            FileType::Directory
        } else {
            FileType::File
        };

        let name = canonical
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();

        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let (permissions, owner, group) = get_platform_metadata(&metadata);

        Ok(FileEntry {
            name,
            path: canonical.to_string_lossy().to_string(),
            file_type,
            size: metadata.len(),
            modified,
            permissions,
            owner,
            group,
        })
    }

    /// Read a file and return its content as base64-encoded string.
    pub async fn read_file(&self, path: &str, max_size: u64) -> anyhow::Result<String> {
        let canonical = self.validate_path(path)?;
        let metadata = tokio::fs::metadata(&canonical).await?;

        if metadata.len() > max_size {
            anyhow::bail!("File size {} exceeds max_size {}", metadata.len(), max_size);
        }

        let content = tokio::fs::read(&canonical).await?;
        Ok(BASE64.encode(&content))
    }

    /// Write base64-encoded content to a file atomically (via unique .sb-tmp rename).
    pub async fn write_file(&self, path: &str, content: &str) -> anyhow::Result<()> {
        let canonical = self.validate_path(path)?;
        let decoded = BASE64
            .decode(content)
            .map_err(|e| anyhow::anyhow!("Invalid base64 content: {}", e))?;

        let parent = canonical
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Cannot determine parent directory"))?;
        let file_name = canonical
            .file_name()
            .map(|name| name.to_string_lossy())
            .ok_or_else(|| anyhow::anyhow!("Invalid target filename"))?;
        let tmp_path = parent.join(format!(
            ".{file_name}.{}.sb-tmp",
            uuid::Uuid::new_v4().simple()
        ));

        let write_result = async {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .await?;
            file.write_all(&decoded).await?;
            file.flush().await?;
            Ok::<(), std::io::Error>(())
        }
        .await;
        if let Err(err) = write_result {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }
        if let Err(err) = tokio::fs::rename(&tmp_path, &canonical).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }

        Ok(())
    }

    /// Delete a file or directory.
    pub async fn delete(&self, path: &str, recursive: bool) -> anyhow::Result<()> {
        let canonical = self.validate_path(path)?;
        let metadata = tokio::fs::metadata(&canonical).await?;

        if metadata.is_dir() {
            if recursive {
                tokio::fs::remove_dir_all(&canonical).await?;
            } else {
                tokio::fs::remove_dir(&canonical).await?;
            }
        } else {
            tokio::fs::remove_file(&canonical).await?;
        }

        Ok(())
    }

    /// Create a directory and all parent directories.
    pub async fn mkdir(&self, path: &str) -> anyhow::Result<()> {
        // For mkdir, the target path doesn't exist yet, so we find the closest
        // existing ancestor, validate it is within an allowed root, and then
        // append only normal relative components onto the canonical ancestor so
        // `..` segments after nonexistent components cannot escape root_paths.
        let target = PathBuf::from(path);

        let existing_ancestor = find_existing_ancestor(&target)
            .ok_or_else(|| anyhow::anyhow!("Cannot find any existing ancestor for '{}'", path))?;

        let ancestor_canonical = self.validate_path(
            existing_ancestor
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid ancestor path"))?,
        )?;

        let suffix = target
            .strip_prefix(&existing_ancestor)
            .map_err(|_| anyhow::anyhow!("Invalid target path '{}'", path))?;

        let mut resolved_target = ancestor_canonical;
        for component in suffix.components() {
            match component {
                std::path::Component::Normal(part) => {
                    resolved_target.push(part);
                }
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_) => {
                    anyhow::bail!("Path '{}' contains invalid traversal component", path);
                }
            }
        }

        let within_root = self
            .canonical_roots
            .iter()
            .any(|root_canonical| resolved_target.starts_with(root_canonical));
        if !within_root {
            anyhow::bail!("Path '{}' is outside allowed root paths", path);
        }

        tokio::fs::create_dir_all(&resolved_target).await?;
        Ok(())
    }

    /// Rename/move a file or directory. Both paths must be validated.
    pub async fn rename_path(&self, from: &str, to: &str) -> anyhow::Result<()> {
        let from_canonical = self.validate_path(from)?;

        // For the destination, validate the parent directory (the target may not exist yet)
        // and require a normal final filename component (rejecting `..`, `.`, `/`, or empty).
        let to_path = PathBuf::from(to);
        let to_file_name = match to_path.components().next_back() {
            Some(std::path::Component::Normal(name)) => name,
            _ => anyhow::bail!("Invalid destination filename in '{}'", to),
        };
        let filename = to_file_name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid destination filename"))?;
        let to_parent = to_path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Cannot determine destination parent directory"))?;
        let to_parent_canonical = self.validate_path(
            to_parent
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid destination parent path"))?,
        )?;

        // Also check that the destination filename doesn't match deny patterns
        for pattern in &self.config.deny_patterns {
            if matches_deny_pattern(filename, pattern) {
                anyhow::bail!(
                    "Destination filename '{}' matches deny pattern '{}'",
                    filename,
                    pattern
                );
            }
        }

        let to_canonical = to_parent_canonical.join(to_file_name);
        tokio::fs::rename(&from_canonical, &to_canonical).await?;
        Ok(())
    }

    /// Start a background download task that streams file chunks.
    pub fn start_download(&self, transfer_id: String, path: String, tx: mpsc::Sender<FileEvent>) {
        let validated = match self.validate_path(&path) {
            Ok(p) => p,
            Err(e) => {
                let tid = transfer_id.clone();
                let error = e.to_string();
                tokio::spawn(async move {
                    let _ = tx
                        .send(FileEvent::DownloadError {
                            transfer_id: tid,
                            error,
                        })
                        .await;
                });
                return;
            }
        };

        let tid = transfer_id.clone();
        let downloads = Arc::clone(&self.active_downloads);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = ready_rx.await;
            if let Err(e) = download_file(tid.clone(), validated, tx.clone()).await {
                let _ = tx
                    .send(FileEvent::DownloadError {
                        transfer_id: tid.clone(),
                        error: e.to_string(),
                    })
                    .await;
            }
            downloads.remove(&tid);
        });

        self.active_downloads
            .insert(transfer_id, DownloadState { handle });
        let _ = ready_tx.send(());
    }

    /// Cancel a single download transfer.
    pub fn cancel_download(&self, transfer_id: &str) {
        if let Some((_, state)) = self.active_downloads.remove(transfer_id) {
            state.handle.abort();
            tracing::debug!("Cancelled download {transfer_id}");
        }
    }

    /// Cancel all active transfers (downloads and uploads), returning their IDs.
    pub fn cancel_all_transfers(&self) -> CancelledTransfers {
        let download_ids: Vec<String> = self
            .active_downloads
            .iter()
            .map(|entry| entry.key().clone())
            .collect();
        let mut downloads = Vec::with_capacity(download_ids.len());
        for id in download_ids {
            if let Some((id, state)) = self.active_downloads.remove(&id) {
                state.handle.abort();
                downloads.push(id);
            }
        }

        let upload_ids: Vec<String> = self
            .active_uploads
            .iter()
            .map(|entry| entry.key().clone())
            .collect();
        let mut uploads = Vec::with_capacity(upload_ids.len());
        for id in upload_ids {
            if let Some((id, handle)) = self.active_uploads.remove(&id) {
                let tmp_path = handle.tmp_path;
                let target_path = handle.path;
                drop(handle.inner);
                self.active_upload_targets.remove(&target_path);
                let _ = std::fs::remove_file(&tmp_path);
                uploads.push(id);
            }
        }

        CancelledTransfers { downloads, uploads }
    }

    /// Start an upload: create the .sb-part temporary file.
    pub async fn start_upload(
        &self,
        transfer_id: String,
        path: String,
        size: u64,
    ) -> anyhow::Result<()> {
        // For upload, the target file may not exist yet. Validate the parent directory
        // and require a normal final filename component (rejecting `..`, `.`, `/`, or empty).
        let raw_target = PathBuf::from(&path);
        let file_name_os = match raw_target.components().next_back() {
            Some(std::path::Component::Normal(name)) => name,
            _ => anyhow::bail!("Invalid target filename in '{}'", path),
        };
        let file_name = file_name_os
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid target filename"))?;
        let parent = raw_target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Cannot determine parent directory"))?;
        let parent_canonical = self.validate_path(
            parent
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid parent path"))?,
        )?;

        // Check the target filename against deny patterns
        for pattern in &self.config.deny_patterns {
            if matches_deny_pattern(file_name, pattern) {
                anyhow::bail!(
                    "Filename '{}' matches deny pattern '{}'",
                    file_name,
                    pattern
                );
            }
        }

        if size > self.config.max_file_size {
            anyhow::bail!(
                "Upload size {} exceeds max_file_size {}",
                size,
                self.config.max_file_size
            );
        }

        let target_canonical = parent_canonical.join(file_name_os);

        let _start_guard = self.upload_start_lock.lock().await;
        if self.active_uploads.contains_key(&transfer_id) {
            anyhow::bail!("Upload transfer '{}' already exists", transfer_id);
        }
        match self.active_upload_targets.entry(target_canonical.clone()) {
            dashmap::mapref::entry::Entry::Occupied(_) => {
                anyhow::bail!("Another upload already targets '{}'", path);
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                entry.insert(transfer_id.clone());
            }
        }

        let transfer_hash = hex::encode(Sha256::digest(transfer_id.as_bytes()));
        let tmp_path =
            parent_canonical.join(format!(".{file_name}.{}.sb-part", &transfer_hash[..16]));
        let file = match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .await
        {
            Ok(file) => file,
            Err(error) => {
                self.active_upload_targets.remove(&target_canonical);
                return Err(error.into());
            }
        };

        self.active_uploads.insert(
            transfer_id,
            UploadHandle {
                path: target_canonical,
                tmp_path,
                inner: Arc::new(Mutex::new(UploadInner {
                    file: Some(file),
                    size,
                    next_offset: 0,
                })),
            },
        );

        Ok(())
    }

    pub async fn receive_chunk(
        &self,
        transfer_id: &str,
        offset: u64,
        data: &str,
    ) -> anyhow::Result<u64> {
        let decoded = BASE64
            .decode(data)
            .map_err(|e| anyhow::anyhow!("Invalid base64 chunk: {}", e))?;
        if decoded.len() > MAX_FILE_CHUNK_SIZE {
            anyhow::bail!(
                "Upload chunk size {} exceeds maximum {}",
                decoded.len(),
                MAX_FILE_CHUNK_SIZE
            );
        }

        let inner = self
            .active_uploads
            .get(transfer_id)
            .map(|entry| Arc::clone(&entry.inner))
            .ok_or_else(|| anyhow::anyhow!("Unknown upload transfer '{}'", transfer_id))?;

        let mut state = inner.lock().await;
        if offset != state.next_offset {
            anyhow::bail!(
                "Unexpected upload offset {} (expected {})",
                offset,
                state.next_offset
            );
        }
        let new_offset = offset
            .checked_add(decoded.len() as u64)
            .ok_or_else(|| anyhow::anyhow!("Upload offset overflow"))?;
        if new_offset > state.size || new_offset > self.config.max_file_size {
            anyhow::bail!(
                "Upload data exceeds declared size {} (would write {})",
                state.size,
                new_offset
            );
        }

        use tokio::io::AsyncWriteExt;
        let file = state
            .file
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Upload file handle already closed"))?;
        file.write_all(&decoded).await?;
        file.flush().await?;
        state.next_offset = new_offset;

        Ok(new_offset)
    }

    pub async fn abort_upload(&self, transfer_id: &str) {
        if let Some((_, handle)) = self.active_uploads.remove(transfer_id) {
            {
                let mut state = handle.inner.lock().await;
                state.file.take();
            }
            self.active_upload_targets.remove(&handle.path);
            let _ = tokio::fs::remove_file(&handle.tmp_path).await;
        }
    }

    pub async fn finish_upload(&self, transfer_id: &str) -> anyhow::Result<()> {
        let (_, handle) = self
            .active_uploads
            .remove(transfer_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown upload transfer '{}'", transfer_id))?;

        let (next_offset, size) = {
            let mut state = handle.inner.lock().await;
            state.file.take();
            (state.next_offset, state.size)
        };

        if next_offset != size {
            let _ = tokio::fs::remove_file(&handle.tmp_path).await;
            self.active_upload_targets.remove(&handle.path);
            anyhow::bail!(
                "Upload incomplete: received {} of {} bytes",
                next_offset,
                size
            );
        }

        if let Err(error) = tokio::fs::rename(&handle.tmp_path, &handle.path).await {
            let _ = tokio::fs::remove_file(&handle.tmp_path).await;
            self.active_upload_targets.remove(&handle.path);
            return Err(error.into());
        }
        self.active_upload_targets.remove(&handle.path);
        Ok(())
    }
}

/// Walk up the directory tree to find the closest existing ancestor.
fn find_existing_ancestor(path: &std::path::Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Check if a filename matches a deny pattern.
///
/// Patterns:
/// - `*.ext` — file ends with `.ext`
/// - `prefix*` — file starts with `prefix`
/// - `exact` — exact match
fn matches_deny_pattern(filename: &str, pattern: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix('*') {
        // *.key -> ends with .key
        filename.ends_with(suffix)
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        // id_rsa* -> starts with id_rsa
        filename.starts_with(prefix)
    } else {
        // exact match
        filename == pattern
    }
}

#[derive(Default)]
struct UidGidCache {
    #[cfg(unix)]
    users: HashMap<u32, Option<String>>,
    #[cfg(unix)]
    groups: HashMap<u32, Option<String>>,
}

impl UidGidCache {
    #[cfg(unix)]
    fn user(&mut self, uid: u32) -> Option<String> {
        self.users
            .entry(uid)
            .or_insert_with(|| get_username_by_uid(uid))
            .clone()
    }

    #[cfg(unix)]
    fn group(&mut self, gid: u32) -> Option<String> {
        self.groups
            .entry(gid)
            .or_insert_with(|| get_groupname_by_gid(gid))
            .clone()
    }
}

fn list_dir_entries_blocking(canonical: &std::path::Path) -> anyhow::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let mut cache = UidGidCache::default();

    for entry in std::fs::read_dir(canonical)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        let file_type = if metadata.is_dir() {
            FileType::Directory
        } else if metadata.is_symlink() {
            FileType::Symlink
        } else {
            FileType::File
        };

        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let entry_path = path.to_string_lossy().to_string();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let (permissions, owner, group) = get_platform_metadata_cached(&metadata, &mut cache);

        entries.push(FileEntry {
            name,
            path: entry_path,
            file_type,
            size: metadata.len(),
            modified,
            permissions,
            owner,
            group,
        });
    }

    entries.sort_by(|a, b| {
        let a_is_dir = matches!(a.file_type, FileType::Directory);
        let b_is_dir = matches!(b.file_type, FileType::Directory);
        b_is_dir
            .cmp(&a_is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

#[cfg(unix)]
fn get_platform_metadata_cached(
    metadata: &std::fs::Metadata,
    cache: &mut UidGidCache,
) -> (Option<String>, Option<String>, Option<String>) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let mode = metadata.permissions().mode();
    let permissions = Some(format_unix_permissions(mode));
    let owner = cache.user(metadata.uid());
    let group = cache.group(metadata.gid());
    (permissions, owner, group)
}

#[cfg(not(unix))]
fn get_platform_metadata_cached(
    _metadata: &std::fs::Metadata,
    _cache: &mut UidGidCache,
) -> (Option<String>, Option<String>, Option<String>) {
    (None, None, None)
}

#[cfg(unix)]
fn get_platform_metadata(
    metadata: &std::fs::Metadata,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut cache = UidGidCache::default();
    get_platform_metadata_cached(metadata, &mut cache)
}

#[cfg(not(unix))]
fn get_platform_metadata(
    _metadata: &std::fs::Metadata,
) -> (Option<String>, Option<String>, Option<String>) {
    (None, None, None)
}

#[cfg(unix)]
fn format_unix_permissions(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    let flags = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (bit, ch) in flags {
        if mode & bit != 0 {
            s.push(ch);
        } else {
            s.push('-');
        }
    }
    s
}

#[cfg(unix)]
fn get_username_by_uid(uid: u32) -> Option<String> {
    let mut buf = vec![0u8; 1024];
    let mut passwd = unsafe { std::mem::zeroed::<libc::passwd>() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    loop {
        let ret = unsafe {
            libc::getpwuid_r(
                uid,
                &mut passwd,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };

        if ret == libc::ERANGE {
            buf.resize(buf.len() * 2, 0);
            if buf.len() > 65536 {
                return Some(uid.to_string());
            }
            continue;
        }

        if ret != 0 || result.is_null() {
            return Some(uid.to_string());
        }

        let name = unsafe { std::ffi::CStr::from_ptr(passwd.pw_name) };
        return Some(name.to_string_lossy().to_string());
    }
}

#[cfg(unix)]
fn get_groupname_by_gid(gid: u32) -> Option<String> {
    let mut buf = vec![0u8; 1024];
    let mut group = unsafe { std::mem::zeroed::<libc::group>() };
    let mut result: *mut libc::group = std::ptr::null_mut();

    loop {
        let ret = unsafe {
            libc::getgrgid_r(
                gid,
                &mut group,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };

        if ret == libc::ERANGE {
            buf.resize(buf.len() * 2, 0);
            if buf.len() > 65536 {
                return Some(gid.to_string());
            }
            continue;
        }

        if ret != 0 || result.is_null() {
            return Some(gid.to_string());
        }

        let name = unsafe { std::ffi::CStr::from_ptr(group.gr_name) };
        return Some(name.to_string_lossy().to_string());
    }
}

/// Background task: read a file in chunks and stream via the channel.
async fn download_file(
    transfer_id: String,
    path: PathBuf,
    tx: mpsc::Sender<FileEvent>,
) -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(&path).await?;
    let metadata = file.metadata().await?;
    let file_size = metadata.len();

    // Send ready signal with file size so the server can create the temp file
    tx.send(FileEvent::DownloadReady {
        transfer_id: transfer_id.clone(),
        size: file_size,
    })
    .await
    .map_err(|_| anyhow::anyhow!("Channel closed"))?;

    let mut offset: u64 = 0;
    let mut buf = vec![0u8; MAX_FILE_CHUNK_SIZE];

    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }

        let data = BASE64.encode(&buf[..n]);
        tx.send(FileEvent::DownloadChunk {
            transfer_id: transfer_id.clone(),
            offset,
            data,
        })
        .await
        .map_err(|_| anyhow::anyhow!("Channel closed"))?;

        offset += n as u64;
    }

    tx.send(FileEvent::DownloadEnd {
        transfer_id: transfer_id.clone(),
    })
    .await
    .map_err(|_| anyhow::anyhow!("Channel closed"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_config(root: &str) -> FileConfig {
        FileConfig {
            enabled: true,
            root_paths: vec![root.to_string()],
            max_file_size: 1_073_741_824,
            deny_patterns: vec![
                "*.key".into(),
                "*.pem".into(),
                "id_rsa*".into(),
                ".env*".into(),
                "shadow".into(),
                "passwd".into(),
            ],
        }
    }

    #[test]
    fn test_validate_path_within_root() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        // Create a file inside root
        let file_path = tmp.path().join("hello.txt");
        std::fs::write(&file_path, "content").unwrap();

        let result = mgr.validate_path(file_path.to_str().unwrap());
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_path_outside_root() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("allowed");
        std::fs::create_dir_all(&root).unwrap();

        let config = make_config(root.to_str().unwrap());
        let mgr = FileManager::new(config);

        // A path outside the allowed root
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "content").unwrap();

        let result = mgr.validate_path(outside.to_str().unwrap());
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("outside allowed root")
        );
    }

    #[test]
    fn test_validate_path_traversal_rejected() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();

        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        // Attempt traversal: allowed/../outside.txt
        let outside = tmp.path().join("outside.txt");
        std::fs::write(&outside, "content").unwrap();

        let traversal = format!(
            "{}/../../{}",
            allowed.display(),
            outside.file_name().unwrap().to_str().unwrap()
        );
        // This will fail either because canonicalize resolves the traversal outside root,
        // or because the path doesn't exist
        let result = mgr.validate_path(&traversal);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_path_deny_patterns() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        // Create files matching deny patterns
        let key_file = tmp.path().join("server.key");
        std::fs::write(&key_file, "secret").unwrap();
        assert!(mgr.validate_path(key_file.to_str().unwrap()).is_err());

        let pem_file = tmp.path().join("cert.pem");
        std::fs::write(&pem_file, "secret").unwrap();
        assert!(mgr.validate_path(pem_file.to_str().unwrap()).is_err());

        let rsa_file = tmp.path().join("id_rsa");
        std::fs::write(&rsa_file, "secret").unwrap();
        assert!(mgr.validate_path(rsa_file.to_str().unwrap()).is_err());

        let rsa_pub = tmp.path().join("id_rsa.pub");
        std::fs::write(&rsa_pub, "public").unwrap();
        assert!(mgr.validate_path(rsa_pub.to_str().unwrap()).is_err());

        let env_file = tmp.path().join(".env");
        std::fs::write(&env_file, "secret").unwrap();
        assert!(mgr.validate_path(env_file.to_str().unwrap()).is_err());

        let env_local = tmp.path().join(".env.local");
        std::fs::write(&env_local, "secret").unwrap();
        assert!(mgr.validate_path(env_local.to_str().unwrap()).is_err());

        let shadow = tmp.path().join("shadow");
        std::fs::write(&shadow, "secret").unwrap();
        assert!(mgr.validate_path(shadow.to_str().unwrap()).is_err());

        let passwd = tmp.path().join("passwd");
        std::fs::write(&passwd, "secret").unwrap();
        assert!(mgr.validate_path(passwd.to_str().unwrap()).is_err());

        // Regular file should pass
        let ok_file = tmp.path().join("readme.txt");
        std::fs::write(&ok_file, "ok").unwrap();
        assert!(mgr.validate_path(ok_file.to_str().unwrap()).is_ok());
    }

    #[test]
    fn test_validate_path_empty_roots_denies_all() {
        let config = FileConfig {
            enabled: true,
            root_paths: vec![],
            max_file_size: 1_073_741_824,
            deny_patterns: vec![],
        };
        let mgr = FileManager::new(config);

        let result = mgr.validate_path("/tmp/anything");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No root paths configured")
        );
    }

    #[test]
    fn test_matches_deny_pattern() {
        // Suffix patterns
        assert!(matches_deny_pattern("server.key", "*.key"));
        assert!(matches_deny_pattern("cert.pem", "*.pem"));
        assert!(!matches_deny_pattern("server.txt", "*.key"));

        // Prefix patterns
        assert!(matches_deny_pattern("id_rsa", "id_rsa*"));
        assert!(matches_deny_pattern("id_rsa.pub", "id_rsa*"));
        assert!(matches_deny_pattern(".env", ".env*"));
        assert!(matches_deny_pattern(".env.local", ".env*"));
        assert!(!matches_deny_pattern("myenv", ".env*"));

        // Exact match
        assert!(matches_deny_pattern("shadow", "shadow"));
        assert!(matches_deny_pattern("passwd", "passwd"));
        assert!(!matches_deny_pattern("shadow_copy", "shadow"));
    }

    #[tokio::test]
    async fn test_read_and_write_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        // Write a file
        let file_path = tmp.path().join("test.txt");
        std::fs::write(&file_path, "").unwrap(); // create so validate_path can canonicalize
        let content_b64 = BASE64.encode(b"Hello, World!");
        mgr.write_file(file_path.to_str().unwrap(), &content_b64)
            .await
            .unwrap();

        // Read it back
        let read_b64 = mgr
            .read_file(file_path.to_str().unwrap(), 1024)
            .await
            .unwrap();
        let decoded = BASE64.decode(&read_b64).unwrap();
        assert_eq!(decoded, b"Hello, World!");
    }

    #[tokio::test]
    async fn test_delete_dir_recursive() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        let dir_path = tmp.path().join("mydir");
        std::fs::create_dir(&dir_path).unwrap();
        std::fs::write(dir_path.join("file.txt"), "content").unwrap();

        mgr.delete(dir_path.to_str().unwrap(), true).await.unwrap();
        assert!(!dir_path.exists());
    }

    #[tokio::test]
    async fn test_mkdir() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        let dir_path = tmp.path().join("new_dir").join("nested");
        assert!(!dir_path.exists());

        mgr.mkdir(dir_path.to_str().unwrap()).await.unwrap();
        assert!(dir_path.exists());
        assert!(dir_path.is_dir());
    }

    #[tokio::test]
    async fn test_upload_flow() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        let file_path = tmp.path().join("upload.txt");
        // Touch the parent (root) — it's already there from TempDir.
        // start_upload validates the parent, not the file itself.

        mgr.start_upload("t1".into(), file_path.to_str().unwrap().into(), 13)
            .await
            .unwrap();

        let data = BASE64.encode(b"Hello upload!");
        let new_offset = mgr.receive_chunk("t1", 0, &data).await.unwrap();
        assert_eq!(new_offset, 13); // "Hello upload!" is 13 bytes

        mgr.finish_upload("t1").await.unwrap();
        assert!(file_path.exists());
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "Hello upload!");
    }

    #[test]
    fn test_validate_path_multiple_roots() {
        let tmp1 = TempDir::new().unwrap();
        let tmp2 = TempDir::new().unwrap();
        let config = FileConfig {
            enabled: true,
            root_paths: vec![
                tmp1.path().to_str().unwrap().to_string(),
                tmp2.path().to_str().unwrap().to_string(),
            ],
            max_file_size: 1_073_741_824,
            deny_patterns: vec![
                "*.key".into(),
                "*.pem".into(),
                "id_rsa*".into(),
                ".env*".into(),
                "shadow".into(),
                "passwd".into(),
            ],
        };
        let mgr = FileManager::new(config);

        let f1 = tmp1.path().join("a.txt");
        let f2 = tmp2.path().join("b.txt");
        std::fs::write(&f1, "a").unwrap();
        std::fs::write(&f2, "b").unwrap();

        assert!(mgr.validate_path(f1.to_str().unwrap()).is_ok());
        assert!(mgr.validate_path(f2.to_str().unwrap()).is_ok());
    }

    #[tokio::test]
    async fn test_list_dir_file_metadata() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);
        std::fs::write(tmp.path().join("hello.txt"), "12345").unwrap();

        let entries = mgr.list_dir(tmp.path().to_str().unwrap()).await.unwrap();
        let file_entry = entries.iter().find(|e| e.name == "hello.txt").unwrap();
        assert_eq!(file_entry.size, 5);
        assert!(matches!(file_entry.file_type, FileType::File));
        assert!(file_entry.modified > 0);
    }

    #[tokio::test]
    async fn test_download_sends_chunks() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_str().unwrap();
        let config = make_config(root);
        let mgr = FileManager::new(config);

        let file_path = tmp.path().join("download.txt");
        std::fs::write(&file_path, "Download me!").unwrap();

        let (tx, mut rx) = mpsc::channel::<FileEvent>(16);
        mgr.start_download("d1".into(), file_path.to_str().unwrap().into(), tx);

        // Collect events
        let mut chunks = Vec::new();
        let mut got_ready = false;
        let mut got_end = false;
        while let Some(event) = rx.recv().await {
            match event {
                FileEvent::DownloadReady { size, .. } => {
                    assert_eq!(size, 12); // "Download me!" is 12 bytes
                    got_ready = true;
                }
                FileEvent::DownloadChunk { data, .. } => {
                    chunks.push(data);
                }
                FileEvent::DownloadEnd { .. } => {
                    got_end = true;
                    break;
                }
                FileEvent::DownloadError { error, .. } => {
                    panic!("Unexpected error: {error}");
                }
            }
        }

        assert!(got_ready);
        assert!(got_end);
        assert!(!chunks.is_empty());
        let decoded: Vec<u8> = chunks
            .iter()
            .flat_map(|c| BASE64.decode(c).unwrap())
            .collect();
        assert_eq!(String::from_utf8(decoded).unwrap(), "Download me!");
    }

    // ---- validate_path error branches ----

    #[test]
    fn test_validate_path_nonexistent_cannot_resolve() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let missing = tmp.path().join("does_not_exist.txt");
        let result = mgr.validate_path(missing.to_str().unwrap());
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Cannot resolve path")
        );
    }

    // ---- list_dir branches ----

    #[tokio::test]
    async fn test_list_dir_empty_roots_bails() {
        let config = FileConfig {
            enabled: true,
            root_paths: vec![],
            max_file_size: 1_073_741_824,
            deny_patterns: vec![],
        };
        let mgr = FileManager::new(config);
        let result = mgr.list_dir("/tmp").await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No root paths configured")
        );
    }

    #[tokio::test]
    async fn test_list_dir_outside_and_not_ancestor_bails() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&sibling).unwrap();

        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        // sibling is neither within nor an ancestor of allowed.
        let result = mgr.list_dir(sibling.to_str().unwrap()).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("outside allowed root paths")
        );
    }

    #[tokio::test]
    async fn test_list_dir_includes_symlink_entry() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let target = tmp.path().join("target.txt");
        std::fs::write(&target, "data").unwrap();
        let link = tmp.path().join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();

        #[cfg(unix)]
        {
            let entries = mgr.list_dir(tmp.path().to_str().unwrap()).await.unwrap();
            let link_entry = entries.iter().find(|e| e.name == "link.txt").unwrap();
            assert!(matches!(link_entry.file_type, FileType::Symlink));
        }
    }

    // ---- stat branches ----

    // ---- read_file boundaries ----

    #[tokio::test]
    async fn test_read_file_nonexistent_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let missing = tmp.path().join("missing.txt");
        let result = mgr.read_file(missing.to_str().unwrap(), 1024).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_read_file_exactly_at_limit_ok() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("exact.txt");
        std::fs::write(&path, vec![b'a'; 100]).unwrap();

        // size == max_size must pass (boundary is strictly greater-than).
        let result = mgr.read_file(path.to_str().unwrap(), 100).await;
        assert!(result.is_ok());
        let decoded = BASE64.decode(result.unwrap()).unwrap();
        assert_eq!(decoded.len(), 100);
    }

    #[tokio::test]
    async fn test_read_file_one_over_limit_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("over.txt");
        std::fs::write(&path, vec![b'a'; 101]).unwrap();

        let result = mgr.read_file(path.to_str().unwrap(), 100).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("exceeds max_size"));
    }

    // ---- write_file error branches ----

    #[tokio::test]
    async fn test_write_file_invalid_base64_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("bad.txt");
        std::fs::write(&path, "").unwrap();

        // "!!!" is not valid base64.
        let result = mgr
            .write_file(path.to_str().unwrap(), "!!!not-base64!!!")
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Invalid base64 content")
        );
    }

    // ---- delete error branches ----

    #[tokio::test]
    async fn test_delete_nonexistent_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let missing = tmp.path().join("ghost.txt");
        let result = mgr.delete(missing.to_str().unwrap(), false).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_delete_nonempty_dir_non_recursive_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let dir = tmp.path().join("nonempty");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("child.txt"), "x").unwrap();

        // Non-recursive remove of a non-empty directory must fail.
        let result = mgr.delete(dir.to_str().unwrap(), false).await;
        assert!(result.is_err());
        assert!(dir.exists());
    }

    // ---- mkdir error branches ----

    #[tokio::test]
    async fn test_mkdir_outside_root_errors() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        // Closest existing ancestor (tmp) is outside the allowed root.
        let target = tmp.path().join("brand_new").join("child");
        let result = mgr.mkdir(target.to_str().unwrap()).await;
        assert!(result.is_err());
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn test_mkdir_existing_dir_ok() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let dir = tmp.path().join("already_there");
        std::fs::create_dir(&dir).unwrap();

        // create_dir_all on an existing directory is idempotent.
        mgr.mkdir(dir.to_str().unwrap()).await.unwrap();
        assert!(dir.is_dir());
    }

    #[tokio::test]
    async fn test_mkdir_rejects_traversal_after_nonexistent_component() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        // Regression test for RUST_COMMON_AGENT_1-BUG-001:
        // `nonexistent` does not exist yet, so find_existing_ancestor walks
        // back to `allowed` (valid), while raw create_dir_all would create
        // `nonexistent` and traverse out via `../../escaped_outside`.
        let escaped = tmp.path().join("escaped_outside");
        let traversal = format!("{}/nonexistent/../../escaped_outside", allowed.display());
        let result = mgr.mkdir(&traversal).await;
        assert!(result.is_err(), "traversal path must be rejected");
        assert!(
            !escaped.exists(),
            "directory outside root_paths must not be created"
        );
        assert!(
            !allowed.join("nonexistent").exists(),
            "intermediate nonexistent directory must not be created on rejection"
        );
    }

    #[tokio::test]
    async fn test_mkdir_rejects_traversal_via_existing_subdir_outside_root() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        let sub = allowed.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        let escaped = tmp.path().join("escaped_from_sub");
        let traversal = format!("{}/../../escaped_from_sub", sub.display());
        let result = mgr.mkdir(&traversal).await;
        assert!(result.is_err());
        assert!(!escaped.exists());
    }

    #[tokio::test]
    async fn test_mkdir_allows_existing_parent_traversal_within_root() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        let sub = allowed.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = format!("{}/../sibling", sub.display());
        mgr.mkdir(&path).await.unwrap();
        assert!(allowed.join("sibling").is_dir());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_mkdir_rejects_symlink_ancestor_outside_root() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let escape_link = allowed.join("escape_link");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();

        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        let target = escape_link.join("pwned");
        let result = mgr.mkdir(target.to_str().unwrap()).await;
        assert!(result.is_err());
        assert!(!outside.join("pwned").exists());
    }

    // ---- rename_path error branches ----

    #[tokio::test]
    async fn test_rename_path_dest_deny_pattern_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let from = tmp.path().join("plain.txt");
        std::fs::write(&from, "x").unwrap();
        // Destination filename matches a deny pattern (*.key).
        let to = tmp.path().join("secret.key");

        let result = mgr
            .rename_path(from.to_str().unwrap(), to.to_str().unwrap())
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("deny pattern"));
        assert!(from.exists());
        assert!(!to.exists());
    }

    #[tokio::test]
    async fn test_rename_path_dest_parent_outside_root_errors() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        let from = allowed.join("src.txt");
        std::fs::write(&from, "x").unwrap();
        // Destination parent (tmp) is outside the allowed root.
        let to = tmp.path().join("escaped.txt");

        let result = mgr
            .rename_path(from.to_str().unwrap(), to.to_str().unwrap())
            .await;
        assert!(result.is_err());
        assert!(from.exists());
    }

    // ---- start_download error path ----

    #[tokio::test]
    async fn test_download_empty_file_sends_ready_and_end_only() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("empty.bin");
        std::fs::write(&path, b"").unwrap();

        let (tx, mut rx) = mpsc::channel::<FileEvent>(16);
        mgr.start_download("dempty".into(), path.to_str().unwrap().into(), tx);

        let mut got_ready = false;
        let mut got_end = false;
        let mut chunk_count = 0;
        while let Some(event) = rx.recv().await {
            match event {
                FileEvent::DownloadReady { size, .. } => {
                    assert_eq!(size, 0);
                    got_ready = true;
                }
                FileEvent::DownloadChunk { .. } => chunk_count += 1,
                FileEvent::DownloadEnd { .. } => {
                    got_end = true;
                    break;
                }
                FileEvent::DownloadError { error, .. } => panic!("unexpected error: {error}"),
            }
        }
        assert!(got_ready);
        assert!(got_end);
        assert_eq!(chunk_count, 0);
    }

    // ---- cancel_download / cancel_all_transfers ----

    #[tokio::test]
    async fn test_cancel_download_removes_entry() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("cancel.bin");
        std::fs::write(&path, vec![0u8; MAX_FILE_CHUNK_SIZE * 2]).unwrap();

        let (tx, _rx) = mpsc::channel::<FileEvent>(1);
        mgr.start_download("c1".into(), path.to_str().unwrap().into(), tx);
        assert!(mgr.active_downloads.contains_key("c1"));

        mgr.cancel_download("c1");
        assert!(!mgr.active_downloads.contains_key("c1"));

        // Cancelling an unknown transfer is a no-op.
        mgr.cancel_download("does-not-exist");
    }

    #[tokio::test]
    async fn test_cancel_all_transfers_clears_maps() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        // Seed an active download.
        let dpath = tmp.path().join("dl.bin");
        std::fs::write(&dpath, vec![0u8; MAX_FILE_CHUNK_SIZE * 2]).unwrap();
        let (tx, _rx) = mpsc::channel::<FileEvent>(1);
        mgr.start_download("d".into(), dpath.to_str().unwrap().into(), tx);

        // Seed an active upload.
        let upath = tmp.path().join("up.bin");
        mgr.start_upload("u".into(), upath.to_str().unwrap().into(), 10)
            .await
            .unwrap();

        assert!(!mgr.active_downloads.is_empty());
        assert!(!mgr.active_uploads.is_empty());

        mgr.cancel_all_transfers();

        assert!(mgr.active_downloads.is_empty());
        assert!(mgr.active_uploads.is_empty());
    }

    // ---- start_upload error branches ----

    #[tokio::test]
    async fn test_start_upload_deny_pattern_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("secret.key");
        let result = mgr
            .start_upload("up_deny".into(), path.to_str().unwrap().into(), 10)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("deny pattern"));
        assert!(!mgr.active_uploads.contains_key("up_deny"));
    }

    #[tokio::test]
    async fn test_start_upload_parent_outside_root_errors() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        let config = make_config(allowed.to_str().unwrap());
        let mgr = FileManager::new(config);

        // Parent (tmp) is outside the allowed root.
        let path = tmp.path().join("escape.bin");
        let result = mgr
            .start_upload("up_out".into(), path.to_str().unwrap().into(), 10)
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_start_upload_size_exactly_at_limit_ok() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(tmp.path().to_str().unwrap());
        config.max_file_size = 50;
        let mgr = FileManager::new(config);

        let path = tmp.path().join("exact_upload.bin");
        // size == max_file_size must be allowed (boundary is strictly greater-than).
        mgr.start_upload("up_exact".into(), path.to_str().unwrap().into(), 50)
            .await
            .unwrap();
        assert!(mgr.active_uploads.contains_key("up_exact"));
    }

    // ---- receive_chunk error branches ----

    #[tokio::test]
    async fn test_receive_chunk_invalid_base64_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("chunk.bin");
        mgr.start_upload("uc".into(), path.to_str().unwrap().into(), 100)
            .await
            .unwrap();

        let result = mgr.receive_chunk("uc", 0, "%%%not-base64%%%").await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Invalid base64 chunk")
        );
    }

    #[tokio::test]
    async fn test_receive_chunk_multi_chunk_offsets() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let path = tmp.path().join("multi_upload.bin");
        mgr.start_upload("um".into(), path.to_str().unwrap().into(), 10)
            .await
            .unwrap();

        let chunk_a = BASE64.encode(b"AAAAA");
        let chunk_b = BASE64.encode(b"BBBBB");

        let off1 = mgr.receive_chunk("um", 0, &chunk_a).await.unwrap();
        assert_eq!(off1, 5);
        let off2 = mgr.receive_chunk("um", off1, &chunk_b).await.unwrap();
        assert_eq!(off2, 10);

        mgr.finish_upload("um").await.unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "AAAAABBBBB");
    }

    // ---- finish_upload error branch ----

    #[tokio::test]
    async fn test_finish_upload_unknown_transfer_errors() {
        let tmp = TempDir::new().unwrap();
        let config = make_config(tmp.path().to_str().unwrap());
        let mgr = FileManager::new(config);

        let result = mgr.finish_upload("never-started").await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unknown upload transfer")
        );
    }

    #[tokio::test]
    async fn test_receive_chunk_rejects_data_beyond_declared_size() {
        let tmp = TempDir::new().unwrap();
        let mgr = FileManager::new(make_config(tmp.path().to_str().unwrap()));
        let path = tmp.path().join("bounded.bin");
        mgr.start_upload("bounded".into(), path.to_str().unwrap().into(), 1)
            .await
            .unwrap();

        let error = mgr
            .receive_chunk("bounded", 0, &BASE64.encode(b"xx"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exceeds declared size"));
    }

    #[tokio::test]
    async fn test_finish_upload_rejects_incomplete_data_and_removes_temp_file() {
        let tmp = TempDir::new().unwrap();
        let mgr = FileManager::new(make_config(tmp.path().to_str().unwrap()));
        let path = tmp.path().join("incomplete.bin");
        mgr.start_upload("incomplete".into(), path.to_str().unwrap().into(), 2)
            .await
            .unwrap();
        let temp_path = mgr
            .active_uploads
            .get("incomplete")
            .unwrap()
            .tmp_path
            .clone();
        mgr.receive_chunk("incomplete", 0, &BASE64.encode(b"x"))
            .await
            .unwrap();

        let error = mgr.finish_upload("incomplete").await.unwrap_err();
        assert!(error.to_string().contains("Upload incomplete"));
        assert!(!temp_path.exists());
        assert!(!path.exists());
    }

    // ---- find_existing_ancestor ----

    #[test]
    fn test_find_existing_ancestor_returns_self_when_exists() {
        let tmp = TempDir::new().unwrap();
        let found = find_existing_ancestor(tmp.path());
        assert_eq!(found, Some(tmp.path().to_path_buf()));
    }

    #[test]
    fn test_find_existing_ancestor_none_for_relative_missing() {
        // A relative path with no existing component returns None once pop()
        // exhausts the path.
        let p = std::path::Path::new("definitely_missing_dir_xyz123/sub/leaf");
        let found = find_existing_ancestor(p);
        assert!(found.is_none());
    }

    // ---- format_unix_permissions (via stat, unix only) ----

    // ---- Wave C regression tests ----

    #[tokio::test]
    async fn test_write_file_concurrent_shared_stem_and_sb_tmp_suffix() {
        let tmp = TempDir::new().unwrap();
        let mgr = Arc::new(FileManager::new(make_config(tmp.path().to_str().unwrap())));

        let yaml_path = tmp.path().join("app.yaml");
        let json_path = tmp.path().join("app.json");
        let sbtmp_path = tmp.path().join("archive.sb-tmp");
        std::fs::write(&yaml_path, "init-yaml").unwrap();
        std::fs::write(&json_path, "init-json").unwrap();
        std::fs::write(&sbtmp_path, "init-sbtmp").unwrap();

        let yaml_payload = BASE64.encode(b"yaml-body-content");
        let json_payload = BASE64.encode(b"{\"json\":\"body\"}");
        let sbtmp_payload = BASE64.encode(b"atomic-sb-tmp-payload");

        // Concurrent writes to files sharing the same stem (`app.*`) must not
        // collide on a deterministic `app.sb-tmp` temp filename.
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let m1 = Arc::clone(&mgr);
            let p1 = yaml_path.to_str().unwrap().to_string();
            let c1 = yaml_payload.clone();
            tasks.push(tokio::spawn(async move { m1.write_file(&p1, &c1).await }));

            let m2 = Arc::clone(&mgr);
            let p2 = json_path.to_str().unwrap().to_string();
            let c2 = json_payload.clone();
            tasks.push(tokio::spawn(async move { m2.write_file(&p2, &c2).await }));
        }
        for handle in tasks {
            handle.await.unwrap().unwrap();
        }
        assert_eq!(std::fs::read(&yaml_path).unwrap(), b"yaml-body-content");
        assert_eq!(std::fs::read(&json_path).unwrap(), b"{\"json\":\"body\"}");

        // Writing a `*.sb-tmp` target must not collide with itself and leave
        // stale temp files behind.
        mgr.write_file(sbtmp_path.to_str().unwrap(), &sbtmp_payload)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(&sbtmp_path).unwrap(),
            b"atomic-sb-tmp-payload"
        );
        let leftover_tmp = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                name.starts_with('.') && name.ends_with(".sb-tmp")
            })
            .count();
        assert_eq!(leftover_tmp, 0, "no stray .sb-tmp files should remain");
    }

    #[tokio::test]
    async fn test_rename_path_rejects_parent_dir_and_uses_canonical_parent() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        let sub = allowed.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let mgr = FileManager::new(make_config(allowed.to_str().unwrap()));

        let src = allowed.join("src.txt");
        std::fs::write(&src, "hello").unwrap();

        // Trailing `..` has no normal destination filename and must be rejected
        // before attempting rename.
        let dotdot_dest = format!("{}/..", sub.display());
        let err = mgr
            .rename_path(src.to_str().unwrap(), &dotdot_dest)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Invalid destination filename"),
            "unexpected error: {err}"
        );
        assert!(src.exists());

        // Non-normalized parent inside root (`sub/../dest.txt`) resolves through
        // the canonicalized parent directory.
        let normalized_dest = format!("{}/../dest.txt", sub.display());
        mgr.rename_path(src.to_str().unwrap(), &normalized_dest)
            .await
            .unwrap();
        assert!(!src.exists());
        assert_eq!(
            std::fs::read_to_string(allowed.join("dest.txt")).unwrap(),
            "hello"
        );
    }

    #[tokio::test]
    async fn test_start_upload_deduplicates_unnormalized_paths_and_uses_canonical_parent() {
        let tmp = TempDir::new().unwrap();
        let allowed = tmp.path().join("allowed");
        let sub = allowed.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let canonical_allowed = std::fs::canonicalize(&allowed).unwrap();
        let mgr = FileManager::new(make_config(allowed.to_str().unwrap()));

        let direct = format!("{}/file.bin", allowed.display());
        let dotted = format!("{}/./file.bin", allowed.display());
        let via_sub = format!("{}/../file.bin", sub.display());

        mgr.start_upload("u1".into(), direct, 4).await.unwrap();

        // Unnormalized aliases for the same canonical target must be blocked by
        // active_upload_targets.
        let err_dotted = mgr.start_upload("u2".into(), dotted, 4).await.unwrap_err();
        assert!(
            err_dotted
                .to_string()
                .contains("Another upload already targets"),
            "unexpected error: {err_dotted}"
        );
        let err_via_sub = mgr.start_upload("u3".into(), via_sub, 4).await.unwrap_err();
        assert!(
            err_via_sub
                .to_string()
                .contains("Another upload already targets"),
            "unexpected error: {err_via_sub}"
        );

        // Trailing `..` must also be rejected.
        let err_dotdot = mgr
            .start_upload("u4".into(), format!("{}/..", sub.display()), 4)
            .await
            .unwrap_err();
        assert!(err_dotdot.to_string().contains("Invalid target filename"));

        // Verify stored handle path and temp file live under canonical parent.
        {
            let handle = mgr.active_uploads.get("u1").unwrap();
            assert_eq!(handle.path, canonical_allowed.join("file.bin"));
            assert_eq!(handle.tmp_path.parent(), Some(canonical_allowed.as_path()));
        }

        mgr.abort_upload("u1").await;
        assert!(mgr.active_upload_targets.is_empty());
    }
}
