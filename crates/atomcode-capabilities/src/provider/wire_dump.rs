//! Opt-in diagnostics. Free text (including prompts and tool output) may still
//! contain secrets. Treat the whole file as sensitive even after field masking.
use serde_json::Value;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const SUFFIX: &str = ".private.req.json";

fn mask_fields(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(mask_fields),
        Value::Object(fields) => {
            for (key, child) in fields {
                let key = key.to_ascii_lowercase().replace(['-', '_'], "");
                match key.as_str() {
                    "apikey" | "xapikey" | "token" | "accesstoken" | "refreshtoken"
                    | "authorization" | "proxyauthorization" | "password" | "cookie"
                    | "setcookie" | "secret" | "clientsecret" | "privatekey" => {
                        *child = Value::String("[redacted]".into());
                    }
                    // Some providers encode tool arguments as opaque JSON strings.
                    "arguments" if child.is_string() => *child = Value::String("[redacted]".into()),
                    _ => mask_fields(child),
                }
            }
        }
        _ => {}
    }
}

fn prepare_directory(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::other("expected a diagnostics directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if meta.permissions().mode() & 0o077 != 0 {
            // Only tighten the dedicated product directory, never a caller's
            // arbitrary parent. Use the opened handle so we don't chmod a link.
            if dir.file_name() != Some("wire-dump".as_ref()) {
                return Err(io::Error::other("diagnostics directory is not private"));
            }
            let directory = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(dir)?;
            directory.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

// Only expire the new, explicitly managed format. Keep legacy captures and
// other user files intact. Never descend into directories or follow links.
fn expire(dir: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(SUFFIX)) else {
            continue;
        };
        let mut parts = stem.splitn(3, '-');
        if parts.next().and_then(|s| s.parse::<u64>().ok()).is_none()
            || parts.next().and_then(|s| s.parse::<u128>().ok()).is_none()
            || parts.next().is_none()
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file()
            && meta
                .modified()
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= RETENTION)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(super) fn write_dump(dir: &Path, model: &str, body: &Value) -> io::Result<()> {
    prepare_directory(dir)?;
    let now = SystemTime::now();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    // An opt-in session sweeps on its first capture, not on every request.
    if seq == 0 {
        expire(dir, now);
    }
    let ts = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let model: String = model
        .chars()
        .take(96)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("{seq:06}-{ts}-{model}{SUFFIX}"));
    #[cfg(windows)]
    let mut tmp = atomcode_config::windows_private_file::tempfile_in(dir)?;
    #[cfg(not(windows))]
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let mut copy = body.clone();
    mask_fields(&mut copy);
    serde_json::to_writer_pretty(tmp.as_file_mut(), &copy)?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn writes_body_as_req_json_into_dir() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("wire-dump");
        let body = json!({"model": "deepseek-v4", "messages": [{"role": "user", "content": "hi"}]});
        write_dump(&dir, "deepseek-v4", &body).unwrap();

        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 1, "one dump file written: {files:?}");
        let name = &files[0];
        assert!(name.ends_with(".req.json"), "req.json suffix: {name}");
        assert!(name.contains("deepseek-v4"), "model in filename: {name}");

        // Ordinary fields still round-trip for the prompt-size analysis tool.
        let written = std::fs::read_to_string(dir.join(name)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(parsed, body, "dumped JSON equals the outbound body");
    }

    #[test]
    fn model_name_is_filename_sanitized() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("wire-dump");
        // A slash / colon in a model id must not escape the dir or break the path.
        write_dump(&dir, "org/model:v1", &json!({})).unwrap();
        let name = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(
            !name.contains('/') && !name.contains(':'),
            "unsafe chars stripped: {name}"
        );
        assert!(
            name.contains("org_model_v1"),
            "sanitized model retained: {name}"
        );
    }
    #[test]
    fn masks_nested_fields_without_mutating_the_outgoing_request() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("wire-dump");
        fs::create_dir(&dir).unwrap();
        let body = json!({"input":[{"api_key":"hidden", "X-Api-Key":"hidden",
            "accessToken":"hidden","authorization":"hidden","arguments":"hidden"}],
            "max_tokens":500});
        write_dump(&dir, "test", &body).unwrap();
        let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        let data = fs::read_to_string(&path).unwrap();
        assert!(!data.contains("hidden"));
        assert_eq!(
            serde_json::from_str::<Value>(&data).unwrap()["max_tokens"],
            500
        );
        assert_eq!(body["input"][0]["api_key"], "hidden");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn expiry_leaves_legacy_and_unrelated_files_alone() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("wire-dump");
        write_dump(&dir, "test", &json!({})).unwrap();
        let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        let start = path.metadata().unwrap().modified().unwrap();
        for file in ["000000-123-old.req.json", "notes.private.req.json"] {
            fs::write(dir.join(file), b"keep").unwrap();
        }
        expire(&dir, start + Duration::from_secs(1));
        assert!(path.exists());
        expire(&dir, start + RETENTION + Duration::from_secs(10));
        assert!(!path.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_directory_is_left_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("wire-dump");
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), &dir).unwrap();
        assert!(write_dump(&dir, "test", &json!({})).is_err());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
