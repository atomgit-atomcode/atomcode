//! A run that can only read: which tools it offers and what the model is told.
//!
//! [Plan mode](crate::plan_mode) refuses calls while a person decides, and lets
//! through whatever does not call itself risky. A read-only run has nobody
//! watching, so it is an allow list: anything not named here stays out of the
//! catalog, whoever offers it and whenever it arrives.

use atomcode_harness::seams::ToolPolicy;
use atomcode_plexus::{Layer, Op};
use serde::{Deserialize, Serialize};

/// The tools a read-only run offers.
///
/// Each only reads the project or this session; `todowrite` keeps the agent's
/// own list. Some tools that change no file themselves are left out on purpose:
/// `ast_grep` and `lsp` start programs that follow the project's configuration,
/// `use_skill` can run shell snippets, the web tools could send out what was
/// read, and an MCP server is only read-only by its own word. `list_symbols`,
/// `read_symbol` and `find_references` open any path they are given, where the
/// file tools stay inside the project.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_directory",
    "glob",
    "grep",
    "git_status",
    "trace_callers",
    "trace_callees",
    "trace_chain",
    "blast_radius",
    "file_dependencies",
    "repo_architecture",
    "fetch_output",
    "describe_self",
    "todowrite",
];

/// Said after the persona, which otherwise promises edits and test runs.
pub(crate) const READ_ONLY_NOTE: &str = "\
This is a read-only run. You can read the project, but you have no tool that changes files, runs \
commands or uses the network, and nobody can grant one during this run. Answer from what you \
read. When the task needs a change or a command, give it as text and say that it was not applied \
or run.";

/// `append` with [`READ_ONLY_NOTE`] after it.
pub(crate) fn with_note(append: Option<&str>) -> String {
    match append {
        Some(append) => format!("{append}\n\n{READ_ONLY_NOTE}"),
        None => READ_ONLY_NOTE.into(),
    }
}

/// The last word on the `tools` row: [`READ_ONLY_TOOLS`], minus what `earlier`
/// layers already kept out. A patch replaces a row's config whole, so their
/// answer has to be carried along or this layer would reopen it.
pub(crate) fn catalog_layer(earlier: &[Layer]) -> Result<Layer, String> {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Catalog {
        include: Vec<String>,
        exclude: Vec<String>,
    }
    let said = earlier
        .iter()
        .flat_map(|layer| &layer.ops)
        .rev()
        .find_map(|op| match op {
            Op::Patch {
                id,
                config: Some(config),
                ..
            } if id == "tools" => Some(config.clone()),
            _ => None,
        });
    let Catalog { include, exclude } = match said {
        Some(config) if !config.is_null() => {
            serde_json::from_value(config).map_err(|e| format!("tools: bad config: {e}"))?
        }
        _ => Catalog::default(),
    };
    let admitted = ToolPolicy::new(include, Vec::new());
    let mut catalog = Catalog {
        include: READ_ONLY_TOOLS
            .iter()
            .filter(|name| admitted.admits("", name))
            .map(|name| name.to_string())
            .collect(),
        exclude,
    };
    // An empty `include` admits everything; here it has to mean nothing.
    if catalog.include.is_empty() {
        catalog.exclude = vec!["*".into()];
    }
    Layer::new()
        .patch("tools", catalog)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn catalog(earlier: &[Value]) -> Value {
        let earlier: Vec<Layer> = earlier
            .iter()
            .map(|config| Layer::new().patch("tools", config).unwrap())
            .collect();
        match catalog_layer(&earlier).unwrap().ops.remove(0) {
            Op::Patch {
                config: Some(config),
                ..
            } => config,
            op => panic!("{op:?}"),
        }
    }

    #[test]
    fn what_a_host_kept_out_stays_out() {
        assert_eq!(
            catalog(&[]),
            json!({"include": READ_ONLY_TOOLS, "exclude": []})
        );
        assert_eq!(
            catalog(&[
                json!({"exclude": ["glob"]}),
                json!({"include": ["bash", "gr*"], "exclude": ["read_file"]}),
            ]),
            json!({"include": ["grep"], "exclude": ["read_file"]}),
            "the last patch is the row's whole config"
        );
    }

    #[test]
    fn a_host_that_shares_no_tool_gets_none_rather_than_all() {
        assert_eq!(
            catalog(&[json!({"include": ["bash"]})]),
            json!({"include": [], "exclude": ["*"]})
        );
    }

    #[test]
    fn a_config_that_does_not_parse_fails_the_start() {
        let layer = Layer::new()
            .patch("tools", json!({"exclude": "bash"}))
            .unwrap();
        assert!(catalog_layer(&[layer]).is_err());
    }
}
