//! Notices about a state that lasts until the person changes it.
//!
//! A project whose hooks are not authorized is in that state at every start.
//! Said every time, the line is read past; so it is said once, and again only
//! when what it is about has changed. The state itself is always there to be
//! asked for (`atomcode trust`, `/plugin`).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

const FILE: &str = "told-notices.json";

/// Whether to say the notice `key` now, given the `state` it is about; `None`
/// when there is nothing to say, so that the same state is told again if it
/// comes back. A record that cannot be read or written says it again.
pub fn is_news(user_dir: &Path, key: &str, state: Option<&str>) -> bool {
    let path = user_dir.join(FILE);
    let mut told: BTreeMap<String, String> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let changed = match state {
        Some(state) => told.insert(key.into(), state.into()).as_deref() != Some(state),
        None => told.remove(key).is_some(),
    };
    if changed {
        if let Err(error) = save(&path, &told) {
            tracing::debug!(%error, "could not remember a notice as told");
        }
    }
    changed && state.is_some()
}

/// Whether `state` is what was last said under `key`. Records nothing: for a
/// question the person can also leave without answering.
pub fn is_told(user_dir: &Path, key: &str, state: &str) -> bool {
    std::fs::read(user_dir.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
        .is_some_and(|told| told.get(key).map(String::as_str) == Some(state))
}

fn save(path: &Path, told: &BTreeMap<String, String>) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(told)?)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lasting_state_is_told_once_and_again_when_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let news = |key, state| is_news(dir.path(), key, state);
        assert!(!news("a", None), "nothing to say");
        assert!(news("a", Some("1")));
        assert!(!news("a", Some("1")));
        assert!(news("b", Some("1")), "each notice on its own");
        assert!(!is_told(dir.path(), "a", "2") && is_told(dir.path(), "a", "1"));
        assert!(news("a", Some("2")), "it changed");
        assert!(is_told(dir.path(), "a", "2"));
        assert!(!news("a", None));
        assert!(news("a", Some("2")), "it came back");
        std::fs::write(dir.path().join(FILE), "broken").unwrap();
        assert!(news("a", Some("2")), "an unreadable record says it again");
        assert!(!news("a", Some("2")));
    }
}
