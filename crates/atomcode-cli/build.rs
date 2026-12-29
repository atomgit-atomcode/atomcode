include!("assets/huaweicloud/files.rs");

fn main() {
    watch_git_state();
    bundled_cloud_revision();

    // Inject git short hash as ATOMCODE_BUILD_ID at compile time.
    let hash = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    // Detect dirty working tree. --untracked-files=no matches the
    // 'git describe --dirty' convention: only tracked-file changes count.
    let dirty = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);

    println!("cargo:rustc-env=ATOMCODE_BUILD_ID={}", hash);
    println!(
        "cargo:rustc-env=ATOMCODE_BUILD_DIRTY={}",
        if dirty { "+dirty" } else { "" }
    );

    // Embed icon when targeting Windows. Gated on CARGO_CFG_TARGET_OS
    // (the *build target*, not the host) so cross-compile from macOS
    // fires this while native mac/linux builds skip it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = "assets/atomcode.ico";
        println!("cargo:rerun-if-changed={}", icon);
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon);

        // Embed the UTF-8 activeCodePage manifest so the process runs with
        // UTF-8 as its ANSI code page from the moment the loader creates it.
        // This is more reliable than SetConsoleCP(CP_UTF8) alone, which is a
        // best-effort console-level setting that some IMEs ignore. Supported
        // on Windows 10 1903+; silently ignored on older builds.
        //
        // The manifest also includes standard DPI awareness and supportedOS
        // declarations so we don't lose the defaults that the MSVC CRT would
        // otherwise embed. For mingw targets (which this project uses), these
        // are not provided by the toolchain, so we supply them ourselves.
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application>
    <windowsSettings>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
    </application>
  </compatibility>
</assembly>"#,
        );
        // FILETYPE must be set for winresource to write the manifest block
        // into the .rc file (it gates on this key at line 578 of lib.rs).
        res.set_version_info(winresource::VersionInfo::FILETYPE, 1);

        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile failed: {}", e);
        }
    }
}

// The launcher and the installer must use the same content-addressed directory.
// The files are part of the binary, so their digest is known before launch.
fn bundled_cloud_revision() {
    use sha2::{Digest, Sha256};
    println!("cargo:rerun-if-changed=assets/huaweicloud/files.rs");
    let mut hash = Sha256::new();
    for (path, bytes) in FILES {
        println!("cargo:rerun-if-changed=assets/huaweicloud/{path}");
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update(bytes);
    }
    let digest = format!("{:x}", hash.finalize());
    println!("cargo:rustc-env=ATOMCODE_CLOUD_REVISION={}", &digest[..16]);
}

/// Watch the commit stamped into `-V`:
/// every re-run rebuilds this crate and links the binary again.
///
/// - Paths come from git, because in a worktree `.git` is a file and HEAD, the
///   index and the refs live elsewhere.
/// - Only existing paths are named. Cargo treats a missing one as always changed,
///   which made every build in a worktree a rebuild.
/// - The branch ref is what a plain commit moves; `HEAD` only names the branch.
/// - The index changes on `git add` and even `git status`, and serves the dirty flag
///   alone, so only release builds follow it. In a dev build that flag is as of the
///   last re-run.
fn watch_git_state() {
    // With no git at all this keeps cargo from watching the whole package instead.
    println!("cargo:rerun-if-changed=build.rs");

    let watch = |path: &std::path::Path| {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    };
    for name in ["HEAD", "packed-refs"] {
        if let Some(path) = git_path(name) {
            watch(&path);
        }
    }
    // A packed branch has no file of its own until the next commit creates one:
    // watch the nearest directory that exists, which that commit will change.
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]).and_then(|name| git_path(&name)) {
        if let Some(existing) = branch.ancestors().find(|path| path.exists()) {
            watch(existing);
        }
    }
    // `PROFILE` is "release" for every profile that inherits from it.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        if let Some(index) = git_path("index") {
            watch(&index);
        }
    }
}

/// Where git keeps `name` for this checkout; relative answers are to this package,
/// which is also what cargo resolves them against.
fn git_path(name: &str) -> Option<std::path::PathBuf> {
    git(&["rev-parse", "--git-path", name]).map(Into::into)
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_owned())
}
