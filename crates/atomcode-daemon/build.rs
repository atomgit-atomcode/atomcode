use std::{fs, path::Path, time::SystemTime};

/// Rebuild this crate when the web page it embeds changes.
///
/// rust-embed only makes cargo follow the files it found, so a `webui/dist/`
/// first built after this crate was compiled stayed out of the binary, with
/// nothing to say so.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // Cargo counts a missing path as always changed, and `webui/` itself holds
    // `node_modules`. So make the (gitignored) directory, empty, and watch that.
    // The old date keeps cargo from taking its creation here for a change.
    let dist = Path::new("../../webui/dist");
    if !dist.exists() && fs::create_dir(dist).is_ok() {
        if let Ok(dir) = fs::File::open(dist) {
            let _ = dir.set_modified(SystemTime::UNIX_EPOCH);
        }
    }
    // Still missing: no `webui/` next to the crate, or a read-only checkout.
    if dist.exists() {
        println!("cargo:rerun-if-changed={}", dist.display());
    }
}
