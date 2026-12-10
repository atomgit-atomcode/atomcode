//! Where a phone gets an HTTPS git credential, and where git finds it.
//!
//! A phone has no terminal and no credential prompt — `atomcode-android` sets
//! `GIT_TERMINAL_PROMPT=0` so a missing credential fails a turn instead of
//! hanging one. The only way a private clone or push can work is a token handed
//! over once and stored where git's own `credential.helper = store` reads it.
//! This module is that hand-over, and nothing more.
//!
//! The file is `$HOME/.git-credentials`, which is exactly how git resolves `~`
//! for that helper. The Android host sets `HOME` to the app-private product dir
//! before the daemon starts, so one implementation is right on both platforms.
//!
//! Tokens never leave this module: no API response, config tree or `describe_self`
//! answer carries one (`AGENTS.md` credential rule). [`list`](list_credentials)
//! returns hosts and usernames only.

use std::path::{Path, PathBuf};

use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json};
use serde::{Deserialize, Serialize};

use crate::json_error;

/// What a person may see about a stored credential: the scheme, the host it
/// belongs to and the account name. Never the token.
///
/// The scheme is part of what is shown because it is the thing that decides
/// whether the token travels in cleartext: git's `store` helper matches the
/// stored prefix against the remote URL, so `http://` here is exactly "this
/// token may go out unencrypted", and a person should be able to see that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialSummary {
    pub scheme: String,
    pub host: String,
    pub username: String,
}

#[derive(Debug, Deserialize)]
pub struct StoreRequest {
    /// Bare host name, e.g. `atomgit.com`. A scheme or a path is refused.
    pub host: String,
    /// `https` (the default) or `http`. The latter is an explicit per-host
    /// opt-in: without it a stored token is never offered to a plaintext remote.
    #[serde(default)]
    pub scheme: Option<String>,
    /// Account the token belongs to. Required: a token alone cannot be placed
    /// on the right account, and guessing produces a 401 nobody can explain.
    pub username: String,
    /// The personal access token. Stored, never echoed back.
    pub token: String,
}

/// POST /git/credentials
pub(crate) async fn store_credential(Json(req): Json<StoreRequest>) -> impl IntoResponse {
    let path = match credentials_path() {
        Ok(path) => path,
        Err(error) => {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    match store_at(
        &path,
        &req.host,
        &req.username,
        &req.token,
        req.scheme.as_deref(),
    ) {
        Ok(host) => Json(serde_json::json!({ "success": true, "host": host })).into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

/// GET /git/credentials
pub(crate) async fn list_credentials() -> impl IntoResponse {
    let path = match credentials_path() {
        Ok(path) => path,
        Err(error) => {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    Json(serde_json::json!({
        "success": true,
        "credentials": list_at(&path),
    }))
    .into_response()
}

/// DELETE /git/credentials/:host
pub(crate) async fn remove_credential(UrlPath(host): UrlPath<String>) -> impl IntoResponse {
    let path = match credentials_path() {
        Ok(path) => path,
        Err(error) => {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    match remove_at(&path, &host) {
        Ok(removed) => {
            Json(serde_json::json!({ "success": true, "removed": removed })).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}

/// `$HOME/.git-credentials`, the path git's `store` helper uses.
fn credentials_path() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(windows_home);
    match home {
        Some(home) => Ok(home.join(".git-credentials")),
        None => anyhow::bail!(
            "HOME is not set: git's credential store has no place to live. \
             Start the daemon with HOME pointing at the product tree."
        ),
    }
}

/// Windows has no `HOME`; the daemon may still be started from a shell that only
/// set `USERPROFILE`.
#[cfg(windows)]
fn windows_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(not(windows))]
fn windows_home() -> Option<PathBuf> {
    None
}

/// The scheme a credential is stored under.
///
/// `https` unless the caller opted into `http` for this host. git's `store`
/// helper matches the stored prefix against the remote URL, so this value is
/// also the safety property: a token stored as `https` is never offered to a
/// plaintext remote. `http` exists for a self-hosted remote on a LAN, and it is
/// the caller's explicit call — never a fallback.
fn normalize_scheme(scheme: Option<&str>) -> anyhow::Result<&'static str> {
    match scheme
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("https") => Ok("https"),
        Some("http") => Ok("http"),
        Some(other) => {
            anyhow::bail!("unsupported scheme {other:?}: give `https` (default) or `http`")
        }
    }
}

/// Store (or replace) the credential for `host`. Returns the normalised host.
fn store_at(
    path: &Path,
    host: &str,
    username: &str,
    token: &str,
    scheme: Option<&str>,
) -> anyhow::Result<String> {
    let host = normalize_host(host)?;
    let scheme = normalize_scheme(scheme)?;
    let username = require_single_line(username, "username")?;
    let token = require_single_line(token, "token")?;

    let mut lines = read_lines(path);
    // One entry per host: re-storing replaces the old line whether or not the
    // scheme changed, so a host cannot end up with both an `http` and an
    // `https` line and leave git to pick.
    lines.retain(|line| host_of(line).as_deref() != Some(host.as_str()));
    lines.push(format!(
        "{}://{}:{}@{}",
        scheme,
        encode(&username),
        encode(&token),
        host
    ));
    write_lines(path, &lines)?;
    Ok(host)
}

/// The credentials this file holds: scheme, host and username.
fn list_at(path: &Path) -> Vec<CredentialSummary> {
    read_lines(path)
        .into_iter()
        .filter_map(|line| {
            let (scheme, rest) = line.split_once("://").unwrap_or(("https", line.as_str()));
            let (userinfo, host) = rest.rsplit_once('@')?;
            let (username, _token) = userinfo.split_once(':')?;
            Some(CredentialSummary {
                scheme: scheme.to_ascii_lowercase(),
                host: host.to_string(),
                username: decode(username),
            })
        })
        .collect()
}

/// Delete the credential for `host`, if there is one. The file disappears with
/// its last entry so a cleared credential leaves nothing behind.
fn remove_at(path: &Path, host: &str) -> anyhow::Result<bool> {
    let host = normalize_host(host)?;
    let lines = read_lines(path);
    let kept: Vec<String> = lines
        .iter()
        .filter(|line| host_of(line).as_deref() != Some(host.as_str()))
        .cloned()
        .collect();
    let removed = kept.len() != lines.len();
    if removed {
        write_lines(path, &kept)?;
    }
    Ok(removed)
}

fn read_lines(path: &Path) -> Vec<String> {
    let Ok(body) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    body.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Replace the file atomically: a half-written credential file would make git's
/// `store` helper fail to parse the very entry it is looking for.
fn write_lines(path: &Path, lines: &[String]) -> anyhow::Result<()> {
    if lines.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Sibling of the target, not a name derived from its extension: the target
    // is `.git-credentials`, and `with_extension` would produce a second dotted
    // name that no cleanup ever recognises (an interrupted write would leave it
    // in `$HOME` for good).
    let staging = match path.file_name() {
        Some(name) => path.with_file_name(format!("{}.tmp", name.to_string_lossy())),
        None => path.with_extension("tmp"),
    };
    let mut body = lines.join("\n");
    body.push('\n');
    {
        use std::io::Write;
        // `create_new`, not `create`: the staging name is predictable, and
        // `create` follows a pre-planted symlink — which would write the token
        // wherever that link points instead of into this directory. A leftover
        // from an interrupted write is ours to remove (the name is derived from
        // our own target), so one retry is enough.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = match options.open(&staging) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::remove_file(&staging)?;
                options.open(&staging)?
            }
            Err(error) => return Err(error.into()),
        };
        restrict_permissions(&staging)?;
        file.write_all(body.as_bytes())?;
        // A token file that exists but is empty is a credential that silently
        // stopped working: push the bytes out before the rename publishes it.
        file.sync_all()?;
    }
    std::fs::rename(&staging, path)?;
    // The rename itself lives in the directory entry; without this a power cut
    // can leave the old file in place while the caller was told "stored".
    sync_parent(path);
    Ok(())
}

/// Best effort: durability of the directory entry outranks the tidiness of
/// reporting it, and Windows cannot open a directory for this at all.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Owner-only: the file is a token in plain text, and on a phone the product
/// tree is shared with everything the app itself runs.
#[cfg(unix)]
fn restrict_permissions(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn host_of(line: &str) -> Option<String> {
    let (_, host) = line.rsplit_once('@')?;
    Some(host.to_string())
}

/// A host, not a URL: the helper matches on host, and a pasted repository URL
/// would silently never match anything.
fn normalize_host(host: &str) -> anyhow::Result<String> {
    let host = host.trim().to_ascii_lowercase();
    let bad = host.is_empty()
        || host.contains("://")
        || host
            .chars()
            .any(|c| c == '/' || c == '@' || c == '\\' || c.is_whitespace());
    if bad {
        anyhow::bail!("not a host name: {host:?} (give `atomgit.com`, not a repository URL)");
    }
    Ok(host)
}

fn require_single_line(value: &str, what: &str) -> anyhow::Result<String> {
    if value.trim().is_empty() {
        anyhow::bail!("{what} is empty");
    }
    if value.contains('\n') || value.contains('\r') {
        anyhow::bail!("{what} must be one line");
    }
    Ok(value.to_string())
}

/// Percent-encode what git splits on in `user:token@host`.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let plain = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if plain {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            // Byte-level on purpose. `encode` only ever writes ASCII hex after a
            // `%`, but this reader is handed whatever is in the file — a
            // hand-edited line, or one another helper wrote with a raw
            // non-ASCII account name. Slicing the `&str` there (`&value[i+1..i+3]`)
            // splits the character and panics, on a plain `GET`.
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_token_is_listed_only_as_a_host_and_account() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "AtomGit.com", "alice", "tok_123", None).unwrap();

        let listed = list_at(&path);
        assert_eq!(
            listed,
            vec![CredentialSummary {
                scheme: "https".into(),
                host: "atomgit.com".into(),
                username: "alice".into(),
            }]
        );
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "https://alice:tok_123@atomgit.com\n");
        assert!(!format!("{listed:?}").contains("tok_123"));
    }

    #[test]
    fn http_is_opt_in_per_host_and_replaces_the_https_entry() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");

        // Default stays https: nothing is ever offered to a plaintext remote
        // unless the caller says so for that host.
        store_at(&path, "git.lan", "alice", "tok", None).unwrap();
        assert_eq!(list_at(&path)[0].scheme, "https");

        // Opting in rewrites the same host rather than adding a second line —
        // two lines for one host would leave git to pick between them.
        store_at(&path, "git.lan", "alice", "tok", Some("http")).unwrap();
        let listed = list_at(&path);
        assert_eq!(listed.len(), 1, "one entry per host: {listed:?}");
        assert_eq!(listed[0].scheme, "http");
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "http://alice:tok@git.lan\n");

        // Back to https the same way.
        store_at(&path, "git.lan", "alice", "tok", Some("HTTPS")).unwrap();
        assert_eq!(list_at(&path)[0].scheme, "https");
    }

    #[test]
    fn an_unknown_scheme_is_refused() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        for bad in ["ftp", "git", "file"] {
            assert!(
                store_at(&path, "git.lan", "alice", "tok", Some(bad)).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn storing_the_same_host_twice_keeps_one_entry() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "atomgit.com", "alice", "old", None).unwrap();
        store_at(&path, "atomgit.com", "alice", "new", None).unwrap();
        store_at(&path, "gitcode.com", "bob", "other", None).unwrap();

        let listed = list_at(&path);
        assert_eq!(listed.len(), 2, "one entry per host: {listed:?}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("alice:new@atomgit.com"));
        assert!(!body.contains("old"));
    }

    #[test]
    fn removing_the_last_credential_removes_the_file() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "atomgit.com", "alice", "tok", None).unwrap();
        assert!(remove_at(&path, "atomgit.com").unwrap());
        assert!(!path.exists(), "an empty credential file must not linger");
        assert!(!remove_at(&path, "atomgit.com").unwrap());
    }

    #[test]
    fn a_repository_url_is_not_a_host() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        for bad in [
            "https://atomgit.com/a/b.git",
            "atomgit.com/a",
            "git@atomgit.com",
            "",
            "atom git.com",
        ] {
            assert!(
                store_at(&path, bad, "alice", "tok", None).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_token_with_the_separators_is_encoded() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "atomgit.com", "al ice", "to:k@en", None).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "https://al%20ice:to%3Ak%40en@atomgit.com\n");
        assert_eq!(list_at(&path)[0].username, "al ice");
        assert_eq!(host_of(body.trim()).as_deref(), Some("atomgit.com"));
    }

    /// The file is not ours alone: a person may edit it, and another helper may
    /// write userinfo verbatim. A `%` in front of a multi-byte character used to
    /// be sliced out of the `&str` as if it were two ASCII hex digits, which
    /// splits the character and panics — on a `GET`, which only reads.
    #[test]
    fn a_percent_before_a_multi_byte_character_does_not_panic() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        std::fs::write(&path, "https://%€:tok@atomgit.com\n").unwrap();

        let listed = list_at(&path);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].host, "atomgit.com");
        assert!(
            listed[0].username.contains('€'),
            "the bytes that were not an escape must survive as text: {:?}",
            listed[0].username
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "atomgit.com", "alice", "tok", None).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "a token file must not be group-readable"
        );
    }

    #[test]
    fn a_multi_line_token_is_refused() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        assert!(store_at(&path, "atomgit.com", "alice", "a\nb", None).is_err());
        assert!(store_at(&path, "atomgit.com", "alice", "", None).is_err());
    }
}
