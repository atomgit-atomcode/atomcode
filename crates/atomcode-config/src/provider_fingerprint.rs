//! A stable fingerprint of the configuration one provider name means.
//!
//! A binding records which provider configuration it was prepared with; when
//! the configuration changes underneath, the binding is reloaded. The hash has
//! to be the same value in every process, so it is taken over a canonical
//! serialization rather than over the in-memory maps, whose iteration order
//! differs across processes.
//!
//! It lives in this leaf because both the daemon's bindings and a host's own
//! control need it, and neither should have to depend on the other to ask.

use crate::config::Config;
use crate::i18n::{t, Msg};
use sha2::{Digest, Sha256};

/// The fingerprint of the configuration `provider_name` names, as configured
/// now. An unknown provider name is an error: a fingerprint of nothing would
/// compare equal to another fingerprint of nothing.
pub fn provider_fingerprint(config: &Config, provider_name: &str) -> Result<String, String> {
    if !config.selection_exists(provider_name) {
        return Err(t(Msg::ConfigProviderNotFound {
            provider_name: &format!("{:?}", provider_name),
        })
        .into_owned());
    }
    let mut normalized = config.clone();
    normalized.default_provider = provider_name.to_string();
    // Startup defaults are not part of what a provider means: choosing a
    // different default model or execution mode must not make a running
    // binding look stale and reload it over the same provider configuration.
    normalized.default_model = None;
    normalized.permissions.default_mode = None;
    // Config contains HashMaps whose iteration order differs from one load to
    // the next. A Value alone does not settle it: a dependency can turn on
    // `serde_json/preserve_order`, and then it keeps that order.
    let mut canonical = serde_json::to_value(&normalized).map_err(|error| {
        t(Msg::ConfigSerializeProviderConfigurationFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    canonical.sort_all_objects();
    let bytes = serde_json::to_vec(&canonical).map_err(|error| {
        t(Msg::ConfigSerializeProviderConfigurationFailed {
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration with one provider and one model, built from JSON so the
    /// test does not depend on every field of every config struct.
    fn configured() -> Config {
        serde_json::from_value(serde_json::json!({
            "providers": {
                "p": { "type": "openai", "model": "m", "api_key": "k" },
            },
            "models": {
                "m": { "account": "p", "model": "m" },
            },
        }))
        .expect("the fixture is a valid configuration")
    }

    #[test]
    fn an_unknown_provider_has_no_fingerprint() {
        let config = Config::default();
        assert!(provider_fingerprint(&config, "no-such-provider").is_err());
    }

    /// The same configuration, hashed the same way in every process.
    ///
    /// The hash is taken over a canonical serialization, because `Config` holds
    /// `HashMap`s whose iteration order differs between processes — two
    /// processes that built the same configuration must agree on its
    /// fingerprint, or the daemon's bindings would reload their provider on
    /// every join.
    #[test]
    fn the_same_configuration_has_the_same_fingerprint() {
        let config = configured();
        let before = provider_fingerprint(&config, "p").unwrap();

        // The same content, parsed again: a fresh map with a fresh iteration
        // order.
        let again = configured();
        assert_eq!(
            before,
            provider_fingerprint(&again, "p").unwrap(),
            "the order the entries were built in must not change the hash"
        );
    }

    /// A configuration that changed has a different fingerprint.
    ///
    /// This is the other half of the contract: a hash that never changed would
    /// make the daemon's "has the provider configuration changed?" question
    /// always answer no, and a binding would keep serving a stale provider.
    #[test]
    fn startup_defaults_do_not_change_a_provider_fingerprint() {
        let config = configured();
        let before = provider_fingerprint(&config, "p").unwrap();

        let mut changed = config.clone();
        changed.default_model = Some("m".into());
        changed.permissions.default_mode = Some(crate::config::DefaultExecutionMode::Plan);
        assert_eq!(
            before,
            provider_fingerprint(&changed, "p").unwrap(),
            "saving a startup default must not make the running provider stale"
        );
    }

    #[test]
    fn a_changed_configuration_has_a_different_fingerprint() {
        let config = configured();
        let before = provider_fingerprint(&config, "p").unwrap();

        let mut changed = config.clone();
        changed
            .providers
            .get_mut("p")
            .expect("the fixture has it")
            .model = "other".into();
        assert_ne!(
            before,
            provider_fingerprint(&changed, "p").unwrap(),
            "a changed configuration must not keep the old hash"
        );
    }
}
