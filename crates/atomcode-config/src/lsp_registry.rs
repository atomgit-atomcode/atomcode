//! The `LspServerConfig` config type (`[lsp.servers.<ext>]`). The LSP runtime is
//! owned by `atomcode-capabilities::codeintel::lsp`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
    #[serde(flatten)]
    pub options: LspOptions,
}

impl LspServerConfig {
    /// The keys of one written `[lsp.servers.<ext>]` table that mean nothing
    /// here, each with the option it was probably meant to be.
    ///
    /// `deny_unknown_fields` on [`LspOptions`] has no effect under `flatten`:
    /// serde drops what is left over without a word.
    pub(crate) fn unknown_keys(written: &toml::Table) -> Vec<(String, Option<String>)> {
        let every = LspServerConfig {
            command: String::new(),
            args: Vec::new(),
            root_markers: Vec::new(),
            options: LspOptions::default(),
        };
        let known: Vec<String> = match serde_json::to_value(every) {
            Ok(serde_json::Value::Object(fields)) => fields.into_iter().map(|(k, _)| k).collect(),
            _ => return Vec::new(),
        };
        written
            .keys()
            .filter(|key| !known.contains(key))
            .map(|key| {
                let nearest = known
                    .iter()
                    .map(|name| (edits_between(key, name), name))
                    .min_by_key(|(edits, _)| *edits)
                    // Further off than this it is another word, not a slip.
                    .filter(|(edits, name)| *edits <= (name.len() / 4).max(1))
                    .map(|(_, name)| name.clone());
                (key.clone(), nearest)
            })
            .collect()
    }
}

/// How many single-character changes turn `a` into `b`.
fn edits_between(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, from) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let change = diagonal + usize::from(from != *to);
            diagonal = row[j + 1];
            row[j + 1] = change.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LspMode {
    On,
    #[default]
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LspTrace {
    #[default]
    Off,
    Messages,
    Verbose,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LspFeatures {
    pub definition: Option<LspMode>,
    pub references: Option<LspMode>,
    pub hover: Option<LspMode>,
    pub diagnostics: Option<LspMode>,
    pub document_symbols: Option<LspMode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LspOptions {
    pub disabled: bool,
    /// Total semantic query attempts, including the first (1..=5; default 1).
    pub retry_attempts: Option<u32>,
    /// Delay between successful empty responses (0..=10000; default 5000 ms).
    pub retry_interval_ms: Option<u64>,
    pub init_options_mode: LspMode,
    pub init_options_file: Option<std::path::PathBuf>,
    pub init_options: Option<serde_json::Value>,
    pub settings_file: Option<std::path::PathBuf>,
    pub settings: Option<serde_json::Value>,
    pub features: LspFeatures,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_options_parse_without_changing_existing_config_shape() {
        let config: crate::config::LspConfig = toml::from_str(
            r#"
            enabled = true
            trace = "messages"
            [features]
            hover = "off"
            [servers.cj]
            command = "LSPServer.exe"
            retry_attempts = 3
            retry_interval_ms = 5000
            root_markers = ["cjpm.toml"]
            init_options_file = "LSP_config/cangjie.json"
            init_options_mode = "auto"
            [servers.cj.features]
            hover = "on"
        "#,
        )
        .unwrap();
        assert_eq!(config.trace, LspTrace::Messages);
        let server = &config.servers["cj"];
        assert_eq!(server.options.retry_attempts, Some(3));
        assert_eq!(server.options.retry_interval_ms, Some(5000));
        assert_eq!(
            server.options.init_options_file.as_deref(),
            Some(std::path::Path::new("LSP_config/cangjie.json"))
        );
        assert_eq!(server.options.features.hover, Some(LspMode::On));
        assert_eq!(config.features.hover, Some(LspMode::Off));
        assert!(
            toml::from_str::<LspServerConfig>("command = 'x'\ninit_options_mode = 'typo'").is_err()
        );
    }

    /// The names come from the types, so a new option is known by being there.
    #[test]
    fn unknown_server_options_are_named_with_the_nearest_known_one() {
        let table = |text: &str| toml::from_str::<toml::Table>(text).unwrap();
        let every_option = "command = 'x'\nargs = []\nroot_markers = []\ndisabled = false\n\
            retry_attempts = 1\nretry_interval_ms = 1\ninit_options_mode = 'auto'\n\
            init_options_file = 'x'\ninit_options = {}\nsettings_file = 'x'\nsettings = {}\n\
            features = {}";
        assert_eq!(LspServerConfig::unknown_keys(&table(every_option)), []);
        for (written, meant) in [
            ("retry_atempts", Some("retry_attempts")),
            ("retryAttempts", Some("retry_attempts")),
            ("retry-interval-ms", Some("retry_interval_ms")),
            ("root_marker", Some("root_markers")),
            ("arg", Some("args")),
            ("timeout", None),
            ("env", None),
        ] {
            assert_eq!(
                LspServerConfig::unknown_keys(&table(&format!("command = 'x'\n{written} = 1"))),
                [(written.to_string(), meant.map(String::from))]
            );
        }
    }
}
