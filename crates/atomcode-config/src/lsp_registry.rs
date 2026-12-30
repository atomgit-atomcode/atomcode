//! The `LspServerConfig` config type (`[lsp.servers.<ext>]`). The LSP runtime is
//! owned by `atomcode-capabilities::codeintel::lsp`.

use std::collections::HashMap;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

const SERVER_OPTION_FIELDS: &[&str] = &[
    "command",
    "args",
    "root_markers",
    "disabled",
    "retry_attempts",
    "retry_interval_ms",
    "init_options_mode",
    "init_options_file",
    "init_options",
    "settings_file",
    "settings",
    "features",
];

#[derive(Debug, Clone, Serialize)]
pub struct LspServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
    #[serde(flatten)]
    pub options: LspOptions,
}

impl<'de> Deserialize<'de> for LspServerConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ServerVisitor;

        impl<'de> Visitor<'de> for ServerVisitor {
            type Value = LspServerConfig;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an LSP server configuration table")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut command = None;
                let mut args = Vec::new();
                let mut root_markers = Vec::new();
                let mut options = LspOptions::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "command" => command = Some(map.next_value()?),
                        "args" => args = map.next_value()?,
                        "root_markers" => root_markers = map.next_value()?,
                        "disabled" => options.disabled = map.next_value()?,
                        "retry_attempts" => options.retry_attempts = map.next_value()?,
                        "retry_interval_ms" => options.retry_interval_ms = map.next_value()?,
                        "init_options_mode" => options.init_options_mode = map.next_value()?,
                        "init_options_file" => options.init_options_file = map.next_value()?,
                        "init_options" => options.init_options = map.next_value()?,
                        "settings_file" => options.settings_file = map.next_value()?,
                        "settings" => options.settings = map.next_value()?,
                        "features" => options.features = map.next_value()?,
                        unknown => {
                            return Err(de::Error::custom(unknown_server_option_message(unknown)));
                        }
                    }
                }
                let command = command.ok_or_else(|| de::Error::missing_field("command"))?;
                Ok(LspServerConfig {
                    command,
                    args,
                    root_markers,
                    options,
                })
            }
        }

        deserializer.deserialize_map(ServerVisitor)
    }
}

pub(crate) fn deserialize_servers<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, LspServerConfig>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ServersVisitor;

    impl<'de> Visitor<'de> for ServersVisitor {
        type Value = HashMap<String, LspServerConfig>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a map of LSP server configurations")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut servers = HashMap::new();
            while let Some(extension) = map.next_key::<String>()? {
                let server = map.next_value::<LspServerConfig>().map_err(|error| {
                    de::Error::custom(format!("lsp.servers.{extension}: {error}"))
                })?;
                servers.insert(extension, server);
            }
            Ok(servers)
        }
    }

    deserializer.deserialize_map(ServersVisitor)
}

fn unknown_server_option_message(unknown: &str) -> String {
    let suggestion = SERVER_OPTION_FIELDS
        .iter()
        .map(|field| (*field, edit_distance(unknown, field)))
        .min_by_key(|(_, distance)| *distance)
        .filter(|(_, distance)| *distance <= 2)
        .map(|(field, _)| field);
    match suggestion {
        Some(field) => {
            format!("unknown LSP server option `{unknown}`; did you mean `{field}`?")
        }
        None => format!(
            "unknown LSP server option `{unknown}`; expected one of: {}",
            SERVER_OPTION_FIELDS.join(", ")
        ),
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + cost);
        }
        previous = current;
    }
    previous[b.len()]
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

    #[test]
    fn misspelled_server_option_reports_key_path_and_suggestion() {
        let raw = r#"
            [lsp.servers.rs]
            command = "rust-analyzer"
            retry_atempts = 3
        "#;
        let error = toml::from_str::<crate::config::Config>(raw)
            .unwrap_err()
            .to_string();
        assert!(error.contains("retry_atempts"), "{error}");
        assert!(error.contains("lsp.servers.rs"), "{error}");
        assert!(error.contains("retry_attempts"), "{error}");

        let disk_error =
            crate::config::Config::parse_disk_content(raw, std::path::Path::new("config.toml"))
                .unwrap_err();
        let disk_error = format!("{disk_error:#}");
        assert!(disk_error.contains("retry_atempts"), "{disk_error}");
        assert!(disk_error.contains("lsp.servers.rs"), "{disk_error}");
        assert!(disk_error.contains("retry_attempts"), "{disk_error}");

        let direct = toml::from_str::<LspServerConfig>(
            r#"
            command = "rust-analyzer"
            retry_atempts = 3
        "#,
        )
        .unwrap_err()
        .to_string();
        assert!(direct.contains("retry_atempts"), "{direct}");
        assert!(direct.contains("retry_attempts"), "{direct}");
    }

    #[test]
    fn server_options_keep_init_options_and_settings_custom_fields() {
        let config: crate::config::Config = toml::from_str(
            r#"
            [lsp.servers.rs]
            command = "rust-analyzer"
            retry_attempts = 3
            retry_interval_ms = 10000
            [lsp.servers.rs.init_options]
            custom_flag = true
            [lsp.servers.rs.settings]
            "rust-analyzer.cargo.allTargets" = false
            custom = "value"
        "#,
        )
        .unwrap();
        let server = &config.lsp.servers["rs"];
        assert_eq!(server.options.retry_attempts, Some(3));
        assert_eq!(server.options.retry_interval_ms, Some(10000));
        assert_eq!(
            server.options.init_options.as_ref().unwrap()["custom_flag"],
            serde_json::json!(true)
        );
        assert_eq!(
            server.options.settings.as_ref().unwrap()["rust-analyzer.cargo.allTargets"],
            serde_json::json!(false)
        );
        assert_eq!(
            server.options.settings.as_ref().unwrap()["custom"],
            serde_json::json!("value")
        );
    }
}
