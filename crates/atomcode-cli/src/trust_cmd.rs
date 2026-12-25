//! `atomcode trust`: look at the commands a project brought, and the approvals
//! it waives, and decide.
//!
//! What is authorized is exactly what was shown: the hash recorded is of the
//! bytes that were parsed for display, so a file that changes while the person
//! reads is simply not authorized.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use atomcode_capabilities::cc_hooks::{load_project_hooks, project_hooks_path};
use atomcode_capabilities::project_trust;
use atomcode_capabilities::skills::{SkillRegistry, SkillRoots, SkillTrust};
use atomcode_capabilities::ProductDirs;

struct Item {
    file: PathBuf,
    hash: String,
    lines: Vec<String>,
    trusted: bool,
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
            hash,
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
                .map(|command| format!("runs: {}", visible(command)))
                .collect();
            if !skill.allowed_tools.is_empty() {
                lines.push(format!(
                    "preauthorizes tools: {}",
                    visible(&skill.allowed_tools.join(", "))
                ));
            }
            items.push(Item {
                file: skill.source_path.clone(),
                hash: skill.content_hash.clone(),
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
            hash: found.hash,
            lines: found
                .rules
                .iter()
                .map(|rule| format!("allows without asking: {}", visible(rule)))
                .collect(),
            trusted: found.trusted,
        });
    }
    Ok(items)
}

pub fn run(
    project: &Path,
    dirs: &ProductDirs,
    home: Option<&Path>,
    extra: &[String],
    yes: bool,
    revoke: bool,
) -> Result<()> {
    if revoke {
        if project_trust::revoke(dirs.user(), project)? {
            println!("Authorization removed for {}", project.display());
        } else {
            println!("Nothing was authorized for {}", project.display());
        }
        return Ok(());
    }
    let items = collect(project, dirs, home, extra)?;
    if items.is_empty() {
        println!("No project hooks, skills or permission rules here ask to run commands.");
        return Ok(());
    }
    println!(
        "Commands and permissions brought by {}:\n",
        project.display()
    );
    for item in &items {
        let state = if item.trusted {
            "authorized"
        } else {
            "NOT authorized"
        };
        println!("{}  [{state}]", visible(&item.file.display().to_string()));
        for line in &item.lines {
            println!("    {line}");
        }
    }
    if items.iter().all(|item| item.trusted) {
        println!("\nEverything here is already authorized.");
        return Ok(());
    }
    println!(
        "\nAuthorizing lets these run as you, without asking, and puts the allow rules into \
         effect. It covers the exact content \
         of the files above, not the scripts they call."
    );
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("not authorized: run this in a terminal, or pass --yes");
        }
        print!("Authorize? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            bail!("not authorized");
        }
    }
    let files: Vec<_> = items.into_iter().map(|i| (i.file, i.hash)).collect();
    project_trust::grant(dirs.user(), project, &files)?;
    println!("Authorized. Start a new session for it to take effect.");
    Ok(())
}
