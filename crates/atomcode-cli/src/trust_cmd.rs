//! `atomcode trust`: look at the commands and MCP servers a project brought, and
//! the approvals it waives, and decide. The startup screen (`trust_picker`) asks
//! about the same [`Review`].
//!
//! What is authorized is exactly what was shown: the hash recorded is of the
//! bytes that were parsed for display, so a file that changes while the person
//! reads is simply not authorized.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use atomcode_capabilities::cc_hooks::{load_project_hooks, project_hooks_path};
use atomcode_capabilities::mcp::trust::{self as mcp_trust, ProjectServer};
use atomcode_capabilities::project_trust::{self, directory};
use atomcode_capabilities::skills::{SkillRegistry, SkillRoots, SkillTrust};
use atomcode_capabilities::ProductDirs;
use atomcode_coding::told_once;
use atomcode_i18n::product::{t, Msg};

/// What an authorization is of: the bytes of a file, or single servers of the
/// project's `.mcp.json`.
enum What {
    File(String),
    Servers(Vec<ProjectServer>),
}

struct Item {
    file: PathBuf,
    what: What,
    lines: Vec<String>,
    trusted: bool,
}

/// Everything a project brings that runs, or waives a question, only with the
/// person's word.
pub(crate) struct Review {
    project: PathBuf,
    items: Vec<Item>,
}

impl Review {
    pub(crate) fn of(
        project: &Path,
        dirs: &ProductDirs,
        home: Option<&Path>,
        extra: &[String],
    ) -> Result<Self> {
        Ok(Self {
            project: project.to_owned(),
            items: collect(project, dirs, home, extra)?,
        })
    }

    /// What is not authorized, as text: each file, then what it does. Empty when
    /// there is nothing to ask.
    pub(crate) fn waiting(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for item in self.items.iter().filter(|item| !item.trusted) {
            let file = item.file.strip_prefix(&self.project).unwrap_or(&item.file);
            lines.push(directory::shown(file));
            lines.extend(item.lines.iter().map(|line| format!("  {line}")));
        }
        lines
    }

    fn key(&self) -> String {
        format!("project-review:{}", self.project.display())
    }

    /// Whether the person has put off exactly what is waiting.
    pub(crate) fn declined(&self, dirs: &ProductDirs) -> bool {
        told_once::is_told(dirs.user(), &self.key(), &self.waiting_digest())
    }

    pub(crate) fn decline(&self, dirs: &ProductDirs) {
        told_once::is_news(dirs.user(), &self.key(), Some(&self.waiting_digest()));
    }

    /// The same for the same content.
    fn waiting_digest(&self) -> String {
        let mut seen = String::new();
        for item in self.items.iter().filter(|item| !item.trusted) {
            seen.push_str(&format!("{}\n", item.file.display()));
            match &item.what {
                What::File(hash) => seen.push_str(&format!("{hash}\n")),
                What::Servers(servers) => servers
                    .iter()
                    .for_each(|s| seen.push_str(&format!("{:?} {}\n", s.name, s.digest))),
            }
        }
        project_trust::digest(seen.as_bytes())
    }

    /// Authorize exactly what was collected. An answer put off before is settled:
    /// once this is taken back, the same content is asked about again.
    pub(crate) fn grant(self, dirs: &ProductDirs) -> Result<()> {
        let key = self.key();
        let (mut files, mut servers) = (Vec::new(), Vec::new());
        for item in self.items {
            match item.what {
                What::File(hash) => files.push((item.file, hash)),
                What::Servers(found) => servers.extend(found),
            }
        }
        if !files.is_empty() {
            project_trust::grant(dirs.user(), &self.project, &files)?;
        }
        if !servers.is_empty() {
            mcp_trust::trust_servers(&self.project, dirs.user(), &servers)?;
        }
        told_once::is_news(dirs.user(), &key, None);
        Ok(())
    }
}

/// Repository text on its way to a terminal: escapes must not be able to erase
/// or redraw the command the person is deciding about.
fn visible(text: &str) -> String {
    text.escape_debug().to_string()
}

fn collect(
    project: &Path,
    dirs: &ProductDirs,
    home: Option<&Path>,
    extra: &[String],
) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let found = load_project_hooks(project, dirs.user());
    let trusted = found.withheld.is_empty();
    let hooks: Vec<_> = found.hooks.iter().chain(&found.withheld).collect();
    if let (Some(hash), false) = (found.hash, hooks.is_empty()) {
        items.push(Item {
            file: project_hooks_path(project),
            what: What::File(hash),
            lines: hooks
                .iter()
                .map(|hook| format!("{:?}: {}", hook.event, visible(&hook.command)))
                .collect(),
            trusted,
        });
    }
    let (roots, _, _) =
        atomcode_coding::parts::resolve_skill_dirs_from(extra, project, dirs, home, None);
    let trust = SkillTrust::project(SkillRoots {
        home: home.unwrap_or_else(|| dirs.user()),
        project,
        dirs,
    });
    // One root at a time: a skill another one overrides today is a file of its
    // own, and could be the one in effect tomorrow.
    for root in roots {
        if !trust.is_project_root(&root) {
            continue;
        }
        let registry =
            SkillRegistry::load_trusting(std::slice::from_ref(&root), &[], trust.clone());
        for skill in registry.all().into_iter().chain(registry.slash_commands()) {
            if !skill.wants_authority() || items.iter().any(|i| i.file == skill.source_path) {
                continue;
            }
            let mut lines: Vec<String> = skill
                .shell_snippets()
                .into_iter()
                .map(|command| format!("{} {}", t(Msg::TrustRuns), visible(command)))
                .collect();
            if !skill.allowed_tools.is_empty() {
                lines.push(format!(
                    "{} {}",
                    t(Msg::TrustPreauthorizes),
                    visible(&skill.allowed_tools.join(", "))
                ));
            }
            items.push(Item {
                file: skill.source_path.clone(),
                what: What::File(skill.content_hash.clone()),
                lines,
                trusted: skill.authority.is_granted(),
            });
        }
    }
    let allows = atomcode_coding::permission_settings::project_allow_rules(dirs, project)
        .map_err(anyhow::Error::msg)?;
    for found in allows {
        items.push(Item {
            file: found.file,
            what: What::File(found.hash),
            lines: found
                .rules
                .iter()
                .map(|rule| format!("{} {}", t(Msg::TrustAllows), visible(rule)))
                .collect(),
            trusted: found.trusted,
        });
    }
    let (known, new): (Vec<_>, Vec<_>) = mcp_trust::project_servers(project)
        .into_iter()
        .partition(|s| mcp_trust::is_server_trusted(project, dirs.user(), &s.name));
    for (servers, trusted) in [(known, true), (new, false)] {
        if servers.is_empty() {
            continue;
        }
        items.push(Item {
            file: project.join(".mcp.json"),
            lines: servers.iter().flat_map(server_lines).collect(),
            what: What::Servers(servers),
            trusted,
        });
    }
    Ok(items)
}

fn server_lines(server: &ProjectServer) -> Vec<String> {
    let mut lines = vec![t(Msg::TrustServer {
        name: &visible(&server.name),
        runs: &visible(&server.runs),
    })
    .into_owned()];
    if !server.env.is_empty() {
        let names = visible(&server.env.join(", "));
        lines.push(format!("  {}", t(Msg::TrustServerEnv { names: &names })));
    }
    if server.unasked.iter().any(|tool| tool == "*") {
        lines.push(format!("  {}", t(Msg::TrustServerUnaskedAll)));
    } else if !server.unasked.is_empty() {
        let tools = visible(&server.unasked.join(", "));
        lines.push(format!(
            "  {}",
            t(Msg::TrustServerUnasked { tools: &tools })
        ));
    }
    lines
}

pub fn run(
    project: &Path,
    dirs: &ProductDirs,
    home: Option<&Path>,
    extra: &[String],
    yes: bool,
    revoke: bool,
) -> Result<()> {
    let path = directory::shown(project);
    if revoke {
        let files = project_trust::revoke(dirs.user(), project)?;
        let servers = mcp_trust::untrust_project(project, dirs.user())?;
        let state = if files || servers {
            Msg::TrustRemoved
        } else {
            Msg::TrustNothing
        };
        println!("{} {path}", t(state));
        return Ok(());
    }
    let review = Review::of(project, dirs, home, extra)?;
    let items = &review.items;
    if items.is_empty() {
        println!("{}", t(Msg::TrustNone));
        return Ok(());
    }
    println!("{} {path}\n", t(Msg::TrustFiles));
    for item in items {
        let state = t(if item.trusted {
            Msg::TrustAuthorized
        } else {
            Msg::TrustNotAuthorized
        });
        println!("{}  [{state}]", directory::shown(&item.file));
        for line in &item.lines {
            println!("    {line}");
        }
    }
    if items.iter().all(|item| item.trusted) {
        println!("\n{}", t(Msg::TrustAll));
        return Ok(());
    }
    println!("\n{}", t(Msg::TrustExplain));
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("{}", t(Msg::TrustNeedsTerminal));
        }
        print!("{} ", t(Msg::TrustConfirm));
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            bail!("{}", t(Msg::TrustCancelled));
        }
    }
    review.grant(dirs)?;
    println!("{}", t(Msg::TrustGranted));
    Ok(())
}
