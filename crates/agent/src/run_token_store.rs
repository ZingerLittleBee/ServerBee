use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::Context;

fn validate_toml_string_value(key: &str, value: &str) -> anyhow::Result<()> {
    if value.chars().any(char::is_control) {
        anyhow::bail!("refusing to persist {key}: value contains control characters");
    }
    Ok(())
}

fn render_top_level_string(existing: &str, key: &str, value: &str) -> anyhow::Result<String> {
    validate_toml_string_value(key, value)?;
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    let assignment = format!("{key} = \"{escaped}\"");
    let had_trailing_newline = existing.ends_with('\n');
    let mut lines: Vec<String> = existing.lines().map(ToOwned::to_owned).collect();
    let preamble_end = lines
        .iter()
        .position(|line| is_table_header(line))
        .unwrap_or(lines.len());
    let preamble = &mut lines[..preamble_end];

    if let Some(pos) = preamble
        .iter()
        .position(|line| is_top_level_key_line(line, key))
    {
        lines[pos] = assignment;
    } else {
        lines.insert(preamble_end, assignment);
    }

    let mut rendered = lines.join("\n");
    if had_trailing_newline {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn is_top_level_key_line(line: &str, key: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix(key) else {
        return false;
    };

    rest.trim_start().starts_with('=')
}

#[cfg(test)]
fn is_token_line(line: &str) -> bool {
    is_top_level_key_line(line, "token")
}

fn is_table_header(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with('[') && trimmed.ends_with(']')
}

pub(crate) fn persist_run_token(path: impl AsRef<Path>, token: &str) -> anyhow::Result<()> {
    persist_top_level_string(path.as_ref(), "token", token, "run-token")
}

pub(crate) fn persist_server_url(
    path: impl AsRef<Path>,
    server_url: &str,
) -> anyhow::Result<()> {
    persist_top_level_string(path.as_ref(), "server_url", server_url, "server-url")
}

fn persist_top_level_string(
    path: &Path,
    key: &str,
    value: &str,
    temp_tag: &str,
) -> anyhow::Result<()> {
    validate_toml_string_value(key, value)?;
    let existing = if path.exists() {
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?
    } else {
        String::new()
    };
    let rendered = render_top_level_string(&existing, key, value)?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().unwrap_or_else(|| OsStr::new("agent.toml"));
    let temp_path = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        temp_tag,
        uuid::Uuid::new_v4()
    ));

    let write_result = (|| -> anyhow::Result<()> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut temp_file = options
            .open(&temp_path)
            .with_context(|| format!("failed to create {}", temp_path.display()))?;
        temp_file
            .write_all(rendered.as_bytes())
            .with_context(|| format!("failed to write {}", temp_path.display()))?;
        temp_file
            .sync_all()
            .with_context(|| format!("failed to sync {}", temp_path.display()))?;
        #[cfg(not(unix))]
        if path.exists()
            && let Ok(metadata) = fs::metadata(path)
        {
            let _ = fs::set_permissions(&temp_path, metadata.permissions());
        }
        replace_file(&temp_path, path)?;

        #[cfg(unix)]
        {
            if let Some(dir) = path.parent()
                && let Ok(dir_file) = fs::File::open(dir)
            {
                let _ = dir_file.sync_all();
            }
        }

        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    write_result
}

#[cfg(unix)]
fn replace_file(temp_path: &Path, path: &Path) -> anyhow::Result<()> {
    fs::rename(temp_path, path).with_context(|| {
        format!(
            "failed to atomically replace {} with {}",
            temp_path.display(),
            path.display()
        )
    })
}

#[cfg(windows)]
fn replace_file(temp_path: &Path, path: &Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let mut temp_wide: Vec<u16> = temp_path.as_os_str().encode_wide().collect();
    temp_wide.push(0);
    let mut path_wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    path_wide.push(0);

    let ok = unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };

    if ok == 0 {
        Err(std::io::Error::last_os_error()).with_context(|| {
            format!(
                "failed to atomically replace {} with {}",
                temp_path.display(),
                path.display()
            )
        })
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn assert_persist_run_token() {
    let tempdir = tempfile::TempDir::new().expect("tempdir");
    let path = tempdir.path().join("agent.toml");
    fs::write(&path, "server_url = \"http://127.0.0.1:9527\"\n").expect("seed file");

    persist_run_token(&path, "focused-token").expect("persist");

    let content = fs::read_to_string(&path).expect("read file");
    assert_eq!(
        content,
        r#"server_url = "http://127.0.0.1:9527"
token = "focused-token"
"#
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    #[test]
    fn persist_run_token_creates_owner_only_config() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");

        super::persist_run_token(&path, "fresh-token").expect("persist");

        let mode = fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn persist_run_token_replaces_existing_token_line_without_touching_other_lines() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(
            &path,
            r#"server_url = "http://127.0.0.1:9527"
token = "old-token"
log.level = "debug""#,
        )
        .expect("seed file");

        super::persist_run_token(&path, "new-token").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(
            content,
            r#"server_url = "http://127.0.0.1:9527"
token = "new-token"
log.level = "debug""#
        );
    }

    #[test]
    fn persist_run_token_appends_token_line_when_missing() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(&path, "server_url = \"http://127.0.0.1:9527\"\n").expect("seed file");

        super::persist_run_token(&path, "fresh-token").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(
            content,
            r#"server_url = "http://127.0.0.1:9527"
token = "fresh-token"
"#
        );
    }

    #[test]
    fn persist_run_token_inserts_before_first_table_header() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(
            &path,
            r#"server_url = "http://127.0.0.1:9527"
[collector]
interval = 3
[log]
level = "info""#,
        )
        .expect("seed file");

        super::persist_run_token(&path, "fresh-token").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(
            content,
            r#"server_url = "http://127.0.0.1:9527"
token = "fresh-token"
[collector]
interval = 3
[log]
level = "info""#
        );
    }

    #[test]
    fn persist_run_token_preserves_trailing_newline() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(&path, "server_url = \"http://127.0.0.1:9527\"\n").expect("seed file");

        super::persist_run_token(&path, "fresh-token").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert!(content.ends_with('\n'));
    }

    #[test]
    fn persist_run_token_preserves_nested_token_and_inserts_top_level_token() {
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(
            &path,
            r#"server_url = "http://127.0.0.1:9527"
[collector]
token = "nested"
interval = 3
[log]
level = "info""#,
        )
        .expect("seed file");

        super::persist_run_token(&path, "top-level").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(
            content,
            r#"server_url = "http://127.0.0.1:9527"
token = "top-level"
[collector]
token = "nested"
interval = 3
[log]
level = "info""#
        );
    }

    #[test]
    fn persist_run_token_creates_file_when_absent() {
        // Path does not exist → existing is empty; the rendered output is just
        // the token line with no trailing newline.
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        assert!(!path.exists());

        super::persist_run_token(&path, "brand-new").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(content, "token = \"brand-new\"");
    }

    #[test]
    fn persist_run_token_replaces_indented_token_line() {
        // A leading-whitespace token line is recognised and replaced wholesale
        // (the replacement is not indented).
        let tempdir = TempDir::new().expect("tempdir");
        let path = tempdir.path().join("agent.toml");
        fs::write(
            &path,
            "server_url = \"http://127.0.0.1:9527\"\n  token = \"old\"\n",
        )
        .expect("seed file");

        super::persist_run_token(&path, "replaced").expect("persist");

        let content = fs::read_to_string(&path).expect("read file");
        assert_eq!(
            content,
            "server_url = \"http://127.0.0.1:9527\"\ntoken = \"replaced\"\n"
        );
    }

    #[test]
    fn is_token_line_matches_only_real_token_assignments() {
        // Real assignments, including spaced and indented forms.
        assert!(is_token_line("token = \"x\""));
        assert!(is_token_line("token=\"x\""));
        assert!(is_token_line("   token   =   \"x\""));
        // Not a token assignment: similarly named keys or missing '='.
        assert!(!is_token_line("tokens = \"x\""));
        assert!(!is_token_line("token_dir = \"x\""));
        assert!(!is_token_line("token"));
        assert!(!is_token_line("# token = \"x\""));
        assert!(!is_token_line(""));
    }

    #[test]
    fn is_table_header_matches_only_bracketed_lines() {
        assert!(is_table_header("[collector]"));
        assert!(is_table_header("  [log]"));
        assert!(is_table_header("[a.b.c]"));
        // Not headers: partial brackets or key/value lines.
        assert!(!is_table_header("collector"));
        assert!(!is_table_header("[collector"));
        assert!(!is_table_header("collector]"));
        assert!(!is_table_header("key = \"[v]\""));
        assert!(!is_table_header(""));
    }

    #[test]
    fn run_assert_persist_run_token_helper() {
        // Exercise the standalone shared assertion helper.
        super::assert_persist_run_token();
    }
}
