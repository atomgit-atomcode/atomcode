//! `atomcode skill check`: validate skills before the runtime starts.
//!
//! The runtime drops a skill that fails to load and reports it through a
//! warning. That is too late for an author or a CI job. This command runs the
//! same loader over the same directories and prints every finding with its
//! file and line.

use std::path::{Path, PathBuf};

use atomcode_capabilities::skills::{
    check_dirs, check_paths, CheckSeverity, SkillCheckFinding, SkillCheckReport,
};
use clap::Subcommand;

#[derive(Subcommand)]
pub enum SkillCli {
    /// Validate skill files and directories, then exit.
    ///
    /// With no paths, checks the directories this runtime loads: the standard
    /// user and project skill roots plus `[skills].extra_dirs` from the config.
    Check {
        /// Files or directories to check instead of the configured roots.
        paths: Vec<PathBuf>,
        /// Print findings as JSON.
        #[arg(long)]
        json: bool,
        /// Exit non-zero when warnings are present.
        #[arg(long)]
        strict: bool,
    },
}

/// Run the command. The return value is the process exit code: 0 when the
/// check passed, 1 when it found an error (or a warning under `--strict`).
pub fn run(command: SkillCli, config_path: Option<&Path>) -> i32 {
    match command {
        SkillCli::Check {
            paths,
            json,
            strict,
        } => {
            let report = if paths.is_empty() {
                let dirs = configured_dirs(config_path);
                check_dirs(&dirs)
            } else {
                check_paths(&paths)
            };
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(error) => {
                        eprintln!("skill check: cannot encode the report: {error}");
                        return 1;
                    }
                }
            } else {
                print_text(&report);
            }
            let failed = report.errors() > 0 || (strict && report.warnings() > 0);
            i32::from(failed)
        }
    }
}

/// The roots the runtime would load, in the same order the runtime loads them.
fn configured_dirs(config_path: Option<&Path>) -> Vec<PathBuf> {
    let product = atomcode_coding::config::product_dirs_from_env();
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = dirs::home_dir();
    let config_path = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(atomcode_config::config::Config::default_path);
    let extra = if config_path.is_file() {
        atomcode_config::config::Config::load(&config_path)
            .map(|config| config.skills.extra_dirs)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    atomcode_coding::parts::resolve_skill_dirs_from(
        &extra,
        &project,
        &product,
        home.as_deref(),
        None,
    )
    .0
}

fn print_text(report: &SkillCheckReport) {
    let errors = report.errors();
    let warnings = report.warnings();
    println!(
        "skill check: {} checked, {} loaded, {} error(s), {} warning(s)",
        report.checked, report.loaded, errors, warnings
    );
    for finding in &report.findings {
        println!("{}", format_finding(finding));
    }
}

fn format_finding(finding: &SkillCheckFinding) -> String {
    let severity = match finding.severity {
        CheckSeverity::Error => "error",
        CheckSeverity::Warning => "warning",
    };
    let location = match finding.line {
        Some(line) => format!("{}:{line}", finding.path.display()),
        None => finding.path.display().to_string(),
    };
    format!(
        "{severity:<7} {location}: [{}] {}",
        finding.code, finding.message
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(line: Option<usize>, severity: CheckSeverity) -> SkillCheckFinding {
        SkillCheckFinding {
            path: PathBuf::from("/skills/demo/SKILL.md"),
            line,
            severity,
            code: "parse",
            message: "bad declaration".into(),
        }
    }

    #[test]
    fn a_text_finding_names_the_path_and_line() {
        assert_eq!(
            format_finding(&finding(Some(4), CheckSeverity::Error)),
            "error   /skills/demo/SKILL.md:4: [parse] bad declaration"
        );
    }

    #[test]
    fn a_finding_without_a_line_still_names_the_path() {
        assert_eq!(
            format_finding(&finding(None, CheckSeverity::Warning)),
            "warning /skills/demo/SKILL.md: [parse] bad declaration"
        );
    }
}
