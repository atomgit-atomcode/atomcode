use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Session-scoped password cache, keyed by the question a password answered.
/// Entries expire after `ttl`; expired entries are evicted on read. The whole
/// map is zeroized on `clear` and on drop (Zeroizing values).
pub struct PasswordCache {
    ttl: Duration,
    inner: Mutex<HashMap<String, Entry>>,
}

struct Entry {
    password: Zeroizing<String>,
    at: Instant,
    /// The processes it was given to.
    given: HashSet<u32>,
}

impl PasswordCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// `asker` is the process that wants it. One that asks again was given a wrong
    /// one: it is forgotten, for the person to type another. Repeating it used up
    /// every attempt, and those of every command of the next minutes.
    pub fn get(&self, key: &str, asker: Option<u32>, now: Instant) -> Option<Zeroizing<String>> {
        let mut m = self.inner.lock().unwrap();
        let entry = m.get_mut(key)?;
        let expired = now.duration_since(entry.at) > self.ttl;
        let refused = asker.is_some_and(|asker| !entry.given.insert(asker));
        if expired || refused {
            m.remove(key); // evict (drops Zeroizing → memory wiped)
            return None;
        }
        Some(entry.password.clone())
    }

    pub fn put(&self, key: &str, asker: Option<u32>, password: Zeroizing<String>, now: Instant) {
        let entry = Entry {
            password,
            at: now,
            given: asker.into_iter().collect(),
        };
        self.inner.lock().unwrap().insert(key.to_string(), entry);
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    #[test]
    fn hit_within_ttl_then_expires() {
        let c = PasswordCache::new(Duration::from_secs(300));
        let t0 = Instant::now();
        c.put("sudo", None, Zeroizing::new("pw".to_string()), t0);
        assert_eq!(
            c.get("sudo", None, t0 + Duration::from_secs(10))
                .as_deref()
                .map(|s| s.as_str()),
            Some("pw")
        );
        // Past TTL → miss (and entry dropped).
        assert!(c.get("sudo", None, t0 + Duration::from_secs(301)).is_none());
        assert!(
            c.get("sudo", None, t0 + Duration::from_secs(10)).is_none(),
            "expired entry must be evicted"
        );
    }

    #[test]
    fn clear_zeroizes_all() {
        let c = PasswordCache::new(Duration::from_secs(300));
        let t0 = Instant::now();
        c.put("ssh:host", None, Zeroizing::new("p".to_string()), t0);
        c.clear();
        assert!(c.get("ssh:host", None, t0).is_none());
    }

    #[test]
    fn the_process_that_asks_again_was_given_a_wrong_one() {
        let c = PasswordCache::new(Duration::from_secs(300));
        let now = Instant::now();
        let given = |asker| c.get("sudo", Some(asker), now).map(|p| p.to_string());
        c.put("sudo", Some(1), Zeroizing::new("typo".to_string()), now);
        assert_eq!(given(1), None);
        c.put("sudo", Some(1), Zeroizing::new("right".to_string()), now);
        assert_eq!(given(2).as_deref(), Some("right"));
        assert_eq!(given(3).as_deref(), Some("right"));
        assert_eq!(given(2), None);
        assert_eq!(given(4), None, "forgotten for everybody");
    }
}
