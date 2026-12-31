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

use atomcode_config::i18n::{t, Msg};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use axum::extract::{Path as UrlPath, Query};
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
        Err(error) => json_error(error_status(&error), error.to_string()).into_response(),
    }
}

/// A bad request is the caller's to fix; a file that could not be read or
/// written is not, and must not be reported as if the input were wrong.
fn error_status(error: &anyhow::Error) -> StatusCode {
    if error.downcast_ref::<std::io::Error>().is_some() {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::BAD_REQUEST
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
    match list_at(&path) {
        Ok(credentials) => Json(serde_json::json!({
            "success": true,
            "credentials": credentials,
        }))
        .into_response(),
        // An unreadable file is not an empty one: showing "no credentials"
        // would invite storing one, and storing must not happen blind either.
        Err(error) => json_error(error_status(&error), error.to_string()).into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct RemoveQuery {
    /// Only this account's entry. Without it every entry for the host goes,
    /// which is what the panel's per-host remove button asks for.
    #[serde(default)]
    pub username: Option<String>,
}

/// DELETE /git/credentials/:host?username=
pub(crate) async fn remove_credential(
    UrlPath(host): UrlPath<String>,
    Query(query): Query<RemoveQuery>,
) -> impl IntoResponse {
    let path = match credentials_path() {
        Ok(path) => path,
        Err(error) => {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    };
    match remove_at(&path, &host, query.username.as_deref()) {
        Ok(removed) => {
            Json(serde_json::json!({ "success": true, "removed": removed })).into_response()
        }
        Err(error) => json_error(error_status(&error), error.to_string()).into_response(),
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
        None => anyhow::bail!(t(Msg::WebHomeSetGitSCredentialStore)),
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
            anyhow::bail!(t(Msg::WebUnsupportedSchemeGiveHttpsDefaultHttp {
                value: &format!("{:?}", other)
            }))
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

    let mut lines = read_lines(path)?;
    // One entry per account on a host: re-storing replaces that account's line
    // whether or not the scheme changed, so it cannot end up with both an
    // `http` and an `https` line and leave git to pick. Other accounts on the
    // same host are not ours to drop — on a desktop this is the person's own
    // `~/.git-credentials`, written by their own `git` long before us.
    lines.retain(|line| !is_account(line, &host, Some(&username)));
    let entry = format!(
        "{}://{}:{}@{}",
        scheme,
        encode(&username),
        encode(&token),
        host
    )
    .into_bytes();
    // git's `store` helper answers with the first line that matches, and a
    // remote URL usually names no account. The account just stored goes ahead
    // of the host's other accounts so it is the one git uses — the same
    // outcome as when storing replaced every entry for the host — while the
    // rest of the file keeps its order.
    let at = lines
        .iter()
        .position(|line| is_account(line, &host, None))
        .unwrap_or(lines.len());
    lines.insert(at, entry);
    write_lines(path, &lines)?;
    Ok(host)
}

/// The credentials this file holds: scheme, host and username.
fn list_at(path: &Path) -> anyhow::Result<Vec<CredentialSummary>> {
    Ok(read_lines(path)?
        .iter()
        .filter_map(|line| {
            let (scheme, userinfo, host) = split_line(line)?;
            let (username, _token) = split_at_byte(userinfo, b':')?;
            Some(CredentialSummary {
                scheme: String::from_utf8_lossy(scheme).to_ascii_lowercase(),
                host: String::from_utf8_lossy(host).into_owned(),
                username: decode(username),
            })
        })
        .collect())
}

/// Delete the credential for `host` — only `username`'s when one is given,
/// every account's otherwise — if there is one. The file disappears with its
/// last entry so a cleared credential leaves nothing behind.
fn remove_at(path: &Path, host: &str, username: Option<&str>) -> anyhow::Result<bool> {
    let host = normalize_host(host)?;
    let lines = read_lines(path)?;
    let kept: Vec<Line> = lines
        .iter()
        .filter(|line| !is_account(line, &host, username))
        .cloned()
        .collect();
    let removed = kept.len() != lines.len();
    if removed {
        write_lines(path, &kept)?;
    }
    Ok(removed)
}

/// One line of the file, as the bytes it holds. Not a `String`: the file is
/// not ours alone, and a line another tool wrote in some other encoding must
/// be written back exactly as it was, not dropped or "repaired".
type Line = Vec<u8>;

/// The file's entries. A missing file holds none; any other failure to read
/// it is an error, never an empty list — every write rewrites the whole file,
/// so reading "nothing" by mistake would erase every credential in it.
fn read_lines(path: &Path) -> anyhow::Result<Vec<Line>> {
    let body = match std::fs::read(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| {
                t(Msg::WebCannotReadLeftUntouched {
                    path: &path.display().to_string(),
                })
                .into_owned()
            })
        }
    };
    Ok(body
        .split(|&byte| byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// Replace the file atomically: a half-written credential file would make git's
/// `store` helper fail to parse the very entry it is looking for.
fn write_lines(path: &Path, lines: &[Line]) -> anyhow::Result<()> {
    let (path, through_link) = write_target(path)?;
    let path = path.as_path();
    if lines.is_empty() && !through_link {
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
    let mut body = lines.join(&b'\n');
    if !body.is_empty() {
        body.push(b'\n');
    }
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
        file.write_all(&body)?;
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

/// The file a write must replace, and whether it was reached through a link.
///
/// The rename that publishes a write replaces whatever directory entry it
/// lands on, so renaming onto a symlink would swap the person's link (a
/// dotfiles checkout, say) for a plain file and silently cut it off from what
/// it pointed at. A link is followed to its real file instead, and the link is
/// left as it was. A link that points at nothing is refused rather than
/// guessed at: nothing is written anywhere.
///
/// Through a link, clearing the last entry empties the real file instead of
/// deleting it — deleting would leave the person's link dangling.
fn write_target(path: &Path) -> anyhow::Result<(PathBuf, bool)> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = std::fs::canonicalize(path).with_context(|| {
                t(Msg::WebLinkFileCannotReachedLeftUntouched {
                    path: &path.display().to_string(),
                })
                .into_owned()
            })?;
            Ok((target, true))
        }
        _ => Ok((path.to_path_buf(), false)),
    }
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

/// `scheme://userinfo@host` → (scheme, userinfo, host). A line without a
/// scheme reads as `https`, the way git's `store` helper writes its own.
fn split_line(line: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (scheme, rest) = match line.windows(3).position(|window| window == b"://") {
        Some(at) => (&line[..at], &line[at + 3..]),
        None => (&b"https"[..], line),
    };
    let at = rest.iter().rposition(|&byte| byte == b'@')?;
    Some((scheme, &rest[..at], &rest[at + 1..]))
}

fn split_at_byte(bytes: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|&byte| byte == separator)?;
    Some((&bytes[..at], &bytes[at + 1..]))
}

#[cfg(test)]
fn host_of(line: &[u8]) -> Option<&[u8]> {
    split_line(line).map(|(_, _, host)| host)
}

/// Whether `line` is the entry of `username` on `host` (any account on `host`
/// when `username` is `None`). Hosts compare case-insensitively, as DNS does;
/// a hand-written `AtomGit.com` line is still that host's entry.
fn is_account(line: &[u8], host: &str, username: Option<&str>) -> bool {
    let Some((_, userinfo, line_host)) = split_line(line) else {
        return false;
    };
    if !line_host.eq_ignore_ascii_case(host.as_bytes()) {
        return false;
    }
    let Some(username) = username else {
        return true;
    };
    let line_user = split_at_byte(userinfo, b':').map_or(userinfo, |(user, _)| user);
    decode(line_user) == username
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
        anyhow::bail!(t(Msg::WebHostNameGiveAtomgitComRepository {
            host: &format!("{:?}", host)
        }));
    }
    Ok(host)
}

fn require_single_line(value: &str, what: &str) -> anyhow::Result<String> {
    if value.trim().is_empty() {
        anyhow::bail!(t(Msg::WebEmpty {
            what: &what.to_string()
        }));
    }
    if value.contains('\n') || value.contains('\r') {
        anyhow::bail!(t(Msg::WebOneLine {
            what: &what.to_string()
        }));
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

fn decode(bytes: &[u8]) -> String {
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

        let listed = list_at(&path).unwrap();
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
        assert_eq!(list_at(&path).unwrap()[0].scheme, "https");

        // Opting in rewrites the same host rather than adding a second line —
        // two lines for one host would leave git to pick between them.
        store_at(&path, "git.lan", "alice", "tok", Some("http")).unwrap();
        let listed = list_at(&path).unwrap();
        assert_eq!(listed.len(), 1, "one entry per host: {listed:?}");
        assert_eq!(listed[0].scheme, "http");
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body, "http://alice:tok@git.lan\n");

        // Back to https the same way.
        store_at(&path, "git.lan", "alice", "tok", Some("HTTPS")).unwrap();
        assert_eq!(list_at(&path).unwrap()[0].scheme, "https");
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

        let listed = list_at(&path).unwrap();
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
        assert!(remove_at(&path, "atomgit.com", None).unwrap());
        assert!(!path.exists(), "an empty credential file must not linger");
        assert!(!remove_at(&path, "atomgit.com", None).unwrap());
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
        assert_eq!(list_at(&path).unwrap()[0].username, "al ice");
        assert_eq!(host_of(body.trim().as_bytes()), Some(&b"atomgit.com"[..]));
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

        let listed = list_at(&path).unwrap();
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

    /// The whole file is rewritten on every store, so a file that could not be
    /// read must stop the write: reading it as empty used to replace every
    /// credential in it with the one being stored.
    #[test]
    fn an_unreadable_file_is_left_untouched() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        // A directory where the file should be: `read` fails with something
        // other than NotFound on every platform.
        std::fs::create_dir(&path).unwrap();
        let error = store_at(&path, "atomgit.com", "alice", "tok", None).unwrap_err();
        assert_eq!(error_status(&error), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(remove_at(&path, "atomgit.com", None).is_err());
        assert!(list_at(&path).is_err());
        assert!(path.is_dir(), "nothing may be written over it");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_without_read_permission_is_left_untouched() {
        use std::os::unix::fs::PermissionsExt;
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        std::fs::write(&path, "https://bob:keep@github.com\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
        if std::fs::read(&path).is_ok() {
            return; // running as root: permissions do not apply
        }
        assert!(store_at(&path, "atomgit.com", "alice", "tok", None).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "https://bob:keep@github.com\n"
        );
    }

    /// A line another tool wrote in some other encoding is not ours to drop:
    /// storing next to it must keep its bytes exactly.
    #[test]
    fn a_line_that_is_not_utf8_survives_a_store() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        let foreign: &[u8] = b"https://caf\xe9:keep@gitlab.com";
        let mut body = foreign.to_vec();
        body.push(b'\n');
        std::fs::write(&path, &body).unwrap();

        store_at(&path, "atomgit.com", "alice", "tok", None).unwrap();

        let written = std::fs::read(&path).unwrap();
        assert!(
            written
                .windows(foreign.len())
                .any(|window| window == foreign),
            "the foreign line must be kept byte for byte: {written:?}"
        );
        assert_eq!(list_at(&path).unwrap().len(), 2);
    }

    /// On a desktop the file is the person's own, and one host often has more
    /// than one account on it. Storing one account replaces only that one.
    #[test]
    fn storing_one_account_keeps_the_other_accounts_on_the_host() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        std::fs::write(
            &path,
            "https://work:w1@github.com\nhttps://home:h1@GitHub.com\n",
        )
        .unwrap();

        store_at(&path, "github.com", "work", "w2", None).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("home:h1@GitHub.com"), "{body}");
        assert!(body.contains("work:w2@github.com"), "{body}");
        assert!(!body.contains("w1"), "{body}");
        assert_eq!(list_at(&path).unwrap().len(), 2);
    }

    #[test]
    fn removing_with_a_username_removes_only_that_account() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        store_at(&path, "github.com", "work", "w", None).unwrap();
        store_at(&path, "github.com", "home", "h", None).unwrap();
        store_at(&path, "gitlab.com", "work", "g", None).unwrap();

        assert!(remove_at(&path, "github.com", Some("work")).unwrap());
        assert!(!remove_at(&path, "github.com", Some("work")).unwrap());
        let users: Vec<_> = list_at(&path)
            .unwrap()
            .into_iter()
            .map(|c| (c.host, c.username))
            .collect();
        assert_eq!(
            users,
            vec![
                ("github.com".to_string(), "home".to_string()),
                ("gitlab.com".to_string(), "work".to_string()),
            ]
        );

        // Without a username the host's every entry goes, as before.
        assert!(remove_at(&path, "github.com", None).unwrap());
        assert_eq!(list_at(&path).unwrap().len(), 1);
    }

    /// A dotfiles setup often makes `~/.git-credentials` a link. Publishing a
    /// write by renaming onto the link used to replace the link with a plain
    /// file; the write now lands in the file the link points at.
    #[cfg(unix)]
    #[test]
    fn storing_through_a_symlink_keeps_the_link() {
        let work = tempfile::tempdir().unwrap();
        let real = work.path().join("dotfiles").join("git-credentials");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "https://bob:keep@github.com\n").unwrap();
        let link = work.path().join(".git-credentials");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        store_at(&link, "atomgit.com", "alice", "tok", None).unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link must still be a link"
        );
        let body = std::fs::read_to_string(&real).unwrap();
        assert!(body.contains("bob:keep@github.com"), "{body}");
        assert!(body.contains("alice:tok@atomgit.com"), "{body}");
        let leftovers: Vec<_> = std::fs::read_dir(real.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 1, "no staging file left: {leftovers:?}");
    }

    /// Through a link, the last entry going empties the real file: deleting it
    /// would leave the person's link pointing at nothing.
    #[cfg(unix)]
    #[test]
    fn removing_the_last_entry_through_a_symlink_keeps_the_target() {
        let work = tempfile::tempdir().unwrap();
        let real = work.path().join("git-credentials");
        std::fs::write(&real, "https://alice:tok@atomgit.com\n").unwrap();
        let link = work.path().join(".git-credentials");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(remove_at(&link, "atomgit.com", None).unwrap());

        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"");
        assert!(list_at(&link).unwrap().is_empty());
    }

    /// A link to nothing is refused, and nothing is created where it points or
    /// in its place.
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_refused() {
        let work = tempfile::tempdir().unwrap();
        let missing = work.path().join("missing").join("git-credentials");
        let link = work.path().join(".git-credentials");
        std::os::unix::fs::symlink(&missing, &link).unwrap();

        let error = store_at(&link, "atomgit.com", "alice", "tok", None).unwrap_err();
        assert_eq!(error_status(&error), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!missing.parent().unwrap().exists());
    }

    /// git uses the first line that matches a remote, and a remote URL rarely
    /// names an account. The account stored last must be the one git finds,
    /// as it was when storing replaced the host's every entry.
    #[test]
    fn the_account_stored_last_is_the_one_git_finds_first() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join(".git-credentials");
        std::fs::write(
            &path,
            "https://x:1@gitlab.com\nhttps://old:o@atomgit.com\nhttps://y:2@gitee.com\n",
        )
        .unwrap();

        store_at(&path, "atomgit.com", "new", "n", None).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "https://x:1@gitlab.com\nhttps://new:n@atomgit.com\n\
             https://old:o@atomgit.com\nhttps://y:2@gitee.com\n"
        );
    }
}
