#![cfg(unix)]

use super::cache::PasswordCache;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use zeroize::Zeroizing;

/// Forwarded to the TUI event loop so it can show a password modal and reply.
pub struct AskpassPrompt {
    pub prompt: String,
    pub reply: tokio::sync::oneshot::Sender<Option<String>>,
}

/// Environment values the caller passes to child processes (sudo/ssh)
/// so they can find the server and authenticate.
#[derive(Clone)]
pub struct AskpassEnv {
    pub sock_path: PathBuf,
    pub token: String,
    /// Path to the wrapper script that sudo/ssh invoke as their ASKPASS helper.
    /// Populated by Task 10 before calling `set_env`; empty placeholder until then.
    pub askpass_script: PathBuf,
}

/// Removes the socket file when dropped.
pub struct AskpassServerGuard {
    sock_path: PathBuf,
}

impl Drop for AskpassServerGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// `home_dir_name` is the user tree's default name under a home
/// (`ProductDirs::home_dir_name`): the socket goes in `$HOME/<name>/run`.
fn socket_path(home_dir_name: &str) -> io::Result<PathBuf> {
    let pid = std::process::id();
    let filename = format!("atomcode-askpass-{}.sock", pid);

    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(dir);
        ensure_private_dir(&dir)?;
        return Ok(dir.join(filename));
    }

    // Deliberately `$HOME`-anchored and NOT the (possibly relocated) user tree,
    // unlike every other path this process writes: `bind()` caps a unix socket
    // path at `SUN_LEN` (104 bytes on macOS, 108 on Linux) and a relocated tree is
    // arbitrary-depth user input, so honouring it here would break askpass outright — every git
    // /ssh credential prompt — on a deep config dir. There is nothing to fix:
    // the filename is pid-namespaced, so parallel installs never collide, and
    // `run/` is not in `uninstall_manifest()` under either spelling.
    let home = std::env::var("HOME")
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "HOME env var not set"))?;
    let dir = PathBuf::from(home).join(home_dir_name).join("run");
    ensure_private_dir(&dir)?;
    Ok(dir.join(filename))
}

/// Make `dir` exist and be 0700 — the socket's whole exposure is decided here.
///
/// `bind()` creates the node with `0777 & ~umask`, and closing that gap used to
/// be done by tightening the *process* umask around the bind. But umask is
/// process-global: every other thread's directory created inside that window
/// came out `0600` — no owner search bit — and every write into it failed with
/// EACCES, which cost an in-process-parallel e2e suite ~35 of its tests. A 0700
/// parent closes the same window without touching anything global: no other
/// user can traverse to the node, so its transient mode is irrelevant.
/// (`XDG_RUNTIME_DIR` is required to be 0700 by spec; this only enforces it.)
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Generate a 32-char hex token from 16 random bytes (reads /dev/urandom;
/// intentionally avoids the `rand` crate).
fn gen_token() -> io::Result<String> {
    use std::io::Read as _;
    let mut f = std::fs::File::open("/dev/urandom")?;
    let mut buf = [0u8; 16];
    f.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{:02x}", b)).collect())
}

// ── public API ────────────────────────────────────────────────────────────────

/// The key an answer to `prompt` is remembered under, `None` for one that is asked
/// every time.
///
/// Only a question that names whose password it wants is remembered, under all of
/// its text: sudo's, and ssh's `<user>@<host>'s password:`. The rest used to share
/// one entry, so git was given the user name typed a moment before as its password,
/// and one server what had been typed for another. A server writes its own
/// questions, which ssh puts behind `(<user>@<host>)`: `[sudo]` counts only as the
/// beginning.
pub fn key_for_prompt(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim();
    // macOS sudo names nobody.
    let sudo = prompt.starts_with("[sudo]") || (cfg!(target_os = "macos") && prompt == "Password:");
    let ssh = prompt
        .strip_suffix("'s password:")
        .is_some_and(|account| account.contains('@'));
    (sudo || ssh).then_some(prompt)
}

/// Handle a single client connection inside the accept loop.
async fn handle_connection(
    stream: tokio::net::UnixStream,
    expected_token: String,
    cache: Arc<PasswordCache>,
    tx: tokio::sync::mpsc::Sender<AskpassPrompt>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let mut line = String::new();

    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }

    let req: super::protocol::Request = match serde_json::from_str(line.trim_end()) {
        Ok(r) => r,
        Err(_) => return,
    };

    // Drop silently on token mismatch.
    if req.token != expected_token {
        return;
    }

    let key = key_for_prompt(&req.prompt);
    let now = Instant::now();

    // Cache hit: respond immediately without queuing a prompt.
    if let Some(pw) = key.and_then(|key| cache.get(key, req.asker, now)) {
        let resp = super::protocol::Response {
            password: Some(pw.as_str().to_string()),
        };
        if let Ok(s) = serde_json::to_string(&resp) {
            let _ = w.write_all(s.as_bytes()).await;
            let _ = w.write_all(b"\n").await;
        }
        return;
    }

    // Cache miss: forward the prompt to the event loop via mpsc.
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let prompt_msg = AskpassPrompt {
        prompt: req.prompt.clone(),
        reply: reply_tx,
    };

    if tx.send(prompt_msg).await.is_err() {
        // No consumer; respond with None.
        let resp = super::protocol::Response { password: None };
        if let Ok(s) = serde_json::to_string(&resp) {
            let _ = w.write_all(s.as_bytes()).await;
            let _ = w.write_all(b"\n").await;
        }
        return;
    }

    // Await the modal reply.
    let password = reply_rx.await.ok().flatten();

    if let (Some(key), Some(pw)) = (key, &password) {
        cache.put(key, req.asker, Zeroizing::new(pw.clone()), Instant::now());
    }

    let resp = super::protocol::Response { password };
    if let Ok(s) = serde_json::to_string(&resp) {
        let _ = w.write_all(s.as_bytes()).await;
        let _ = w.write_all(b"\n").await;
    }
}

/// Bind a 0600 Unix-domain socket, generate an auth token, and spawn the
/// accept loop.  Returns:
/// - `AskpassEnv`  — set as env vars on child processes (sudo/ssh/…)
/// - `Receiver`    — the TUI event loop reads `AskpassPrompt`s from here
/// - `AskpassServerGuard` — removes the socket file on drop
///
/// Must be called from within a Tokio runtime context.
pub fn start(
    cache: Arc<PasswordCache>,
    home_dir_name: &str,
) -> io::Result<(
    AskpassEnv,
    tokio::sync::mpsc::Receiver<AskpassPrompt>,
    AskpassServerGuard,
)> {
    let sock_path = socket_path(home_dir_name)?;

    // Remove any stale socket from a previous run.
    let _ = std::fs::remove_file(&sock_path);

    // The parent dir is 0700 (`socket_path`), so no other user can traverse to
    // the node while it is briefly wider than 0600; the chmod below finishes
    // the job. (This used to tighten the *process* umask around the bind — see
    // `ensure_private_dir` for why that had to go.)
    let listener = tokio::net::UnixListener::bind(&sock_path)?;

    // Belt-and-suspenders: explicitly enforce 0600 regardless of umask.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

    let token = gen_token()?;
    let (tx, rx) = tokio::sync::mpsc::channel::<AskpassPrompt>(32);

    let guard = AskpassServerGuard {
        sock_path: sock_path.clone(),
    };
    let env = AskpassEnv {
        sock_path,
        token: token.clone(),
        askpass_script: std::path::PathBuf::new(),
    };

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let token_c = token.clone();
                    let cache_c = cache.clone();
                    let tx_c = tx.clone();
                    tokio::spawn(handle_connection(stream, token_c, cache_c, tx_c));
                }
                Err(_) => break,
            }
        }
    });

    Ok((env, rx, guard))
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The socket path is pid-namespaced, so every `start(".ours")` in this process
    /// binds the *same* node: two servers alive at once steal each other's
    /// clients (the later bind replaces the path, the earlier server's token no
    /// longer matches, its client gets EOF). Serialize the tests that start one.
    fn server_slot() -> &'static tokio::sync::Mutex<()> {
        static SLOT: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
        SLOT.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    #[test]
    fn only_a_question_that_names_its_account_is_remembered() {
        for remembered in [
            "[sudo] password for alice: ",
            "[sudo] alice 的密码：",
            "alice@host.example.com's password: ",
            "user@proxy@host's password:",
        ] {
            assert_eq!(key_for_prompt(remembered), Some(remembered.trim()));
        }
        for asked in [
            "Enter passphrase for key '/x':",
            "Username for 'https://example.com': ",
            "Password for 'https://alice@example.com': ",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
            // Written by the server.
            "(alice@host) [sudo] password for alice: ",
            "(alice@host) Password: ",
        ] {
            assert_eq!(key_for_prompt(asked), None, "{asked}");
        }
    }

    #[tokio::test]
    async fn server_prompts_then_caches() {
        let _server = server_slot().lock().await;
        let cache = std::sync::Arc::new(crate::askpass::cache::PasswordCache::new(
            Duration::from_secs(300),
        ));
        let (env, mut rx, _guard) = start(cache, ".ours").unwrap();

        // Consumer (stands in for the event loop): answer the first prompt, then expect cache hit (no 2nd prompt).
        tokio::spawn(async move {
            if let Some(p) = rx.recv().await {
                let _ = p.reply.send(Some("secret".to_string()));
            }
            // If a second prompt arrives, fail by sending None — the test asserts only one came.
            if let Some(p) = rx.recv().await {
                let _ = p.reply.send(None);
            }
        });

        // Client #1: miss → prompt → "secret".
        let pw1 = client_ask(&env, "[sudo] password for x:", 1).await;
        assert_eq!(pw1.as_deref(), Some("secret"));
        // Client #2: same sudo key → cache hit, no prompt.
        let pw2 = client_ask(&env, "[sudo] password for x:", 2).await;
        assert_eq!(pw2.as_deref(), Some("secret"));
        // The first one again: its sudo refused that, so the person is asked.
        let again = client_ask(&env, "[sudo] password for x:", 1).await;
        assert_eq!(again, None);
    }

    // Minimal in-test client mirroring the `__askpass` helper.
    async fn client_ask(env: &AskpassEnv, prompt: &str, asker: u32) -> Option<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let stream = tokio::net::UnixStream::connect(&env.sock_path)
            .await
            .unwrap();
        let (r, mut w) = stream.into_split();
        let req = serde_json::to_string(&crate::askpass::protocol::Request {
            token: env.token.clone(),
            prompt: prompt.to_string(),
            asker: Some(asker),
        })
        .unwrap();
        w.write_all(req.as_bytes()).await.unwrap();
        w.write_all(b"\n").await.unwrap();
        w.flush().await.unwrap();
        let mut line = String::new();
        BufReader::new(r).read_line(&mut line).await.unwrap();
        let resp: crate::askpass::protocol::Response =
            serde_json::from_str(line.trim_end()).unwrap();
        resp.password
    }

    #[tokio::test]
    async fn the_socket_lives_behind_a_0700_dir() {
        let _server = server_slot().lock().await;
        let cache = Arc::new(crate::askpass::cache::PasswordCache::new(
            Duration::from_secs(300),
        ));
        let (env, _rx, _guard) = start(cache, ".ours").unwrap();

        use std::os::unix::fs::PermissionsExt;
        // The directory decides who can reach the socket: `bind()` creates the
        // node with `0777 & ~umask`, and a 0700 parent is what keeps group/world
        // out *while* that node is still wide. This pins the replacement for the
        // old fix, which tightened the *process* umask around the bind instead —
        // umask is process-global, so every other thread's `create_dir_all`
        // inside that window got a directory without the owner search bit, and
        // every write into it failed with EACCES.
        let dir = env
            .sock_path
            .parent()
            .expect("the socket has a parent")
            .to_path_buf();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o700,
            "the askpass dir must be 0700, got {mode:o}: {}",
            dir.display()
        );
        let node = std::fs::metadata(&env.sock_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(node, 0o600, "the askpass socket must be 0600, got {node:o}");
    }

    #[tokio::test]
    async fn starting_the_server_disturbs_no_other_threads_dirs() {
        let _server = server_slot().lock().await;
        let base = std::env::temp_dir().join(format!(
            "askpass-umask-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();

        // Hammer directory creation from another thread *while* the server
        // starts: under the old process-umask window some of these came out
        // without the owner search bit, and the write into them failed with
        // EACCES — which is how an e2e suite lost ~35 tests to a bind.
        let worker = std::thread::spawn(move || {
            use std::os::unix::fs::PermissionsExt;
            let deadline = Instant::now() + Duration::from_millis(150);
            let mut i = 0u32;
            while Instant::now() < deadline {
                let dir = base.join(format!("{i}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("probe"), b"x").unwrap();
                let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
                assert!(
                    mode & 0o100 == 0o100,
                    "a directory created beside a server start lost its search bit: \
                     {dir:?} is {mode:o}"
                );
                let _ = std::fs::remove_dir_all(&dir);
                i += 1;
            }
            let _ = std::fs::remove_dir_all(&base);
        });

        let cache = Arc::new(crate::askpass::cache::PasswordCache::new(
            Duration::from_secs(300),
        ));
        let (_env, _rx, _guard) = start(cache, ".ours").unwrap();
        worker.join().unwrap();
    }
}
