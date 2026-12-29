//! `atomcode skill check`: validate skills before the runtime starts.
//!
//! The runtime drops a skill that fails to load and reports it through a
//! warning. That is too late for an author or a CI job. This command runs the
//! same loader over the same directories and prints every finding with its
//! file and line.

use atomcode_config::i18n::{t, Msg};
use std::path::{Path, PathBuf};

use atomcode_capabilities::skills::{
    check_paths, check_sources_with_trust, CheckSeverity, SkillCheckFinding, SkillCheckReport,
    SkillRoots, SkillTrust,
};
use clap::Subcommand;

#[derive(Subcommand)]
pub enum SkillCli {
    /// Validate skill files and directories, then exit.
    ///
    /// With no paths, checks the directories this runtime loads: the standard
    /// user and project roots, configured extra roots, and installed plugins.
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
                check_configured(config_path)
            } else {
                check_paths(&paths)
            };
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(error) => {
                        eprintln!(
                            "{}",
                            t(Msg::CliSkillCheckCannotEncodeReport {
                                error: &error.to_string()
                            })
                        );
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

/// Resolve the same configured roots and installed plugins as runtime startup.
fn check_configured(config_path: Option<&Path>) -> SkillCheckReport {
    let product = atomcode_coding::config::product_dirs_from_env();
    let project = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => return config_failure(PathBuf::from("."), None, error.to_string()),
    };
    let home = atomcode_config::util::real_home_dir();
    let path = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(atomcode_config::config::Config::default_path);
    let skills = match read_skill_config(&path, config_path.is_some()) {
        Ok(skills) => skills,
        Err(report) => return report,
    };
    let (dirs, explicit, warnings) = atomcode_coding::parts::resolve_skill_dirs_from(
        &skills.extra_dirs,
        &project,
        &product,
        home.as_deref(),
        None,
    );
    let plugins =
        atomcode_capabilities::plugin::loader::installed_plugin_skill_dirs(&product, &project);
    let trust = SkillTrust::project(SkillRoots {
        home: home.as_deref().unwrap_or_else(|| product.user()),
        project: &project,
        dirs: &product,
    });
    let mut report = check_sources_with_trust(&dirs, &explicit, &plugins, Some(trust));
    report
        .findings
        .extend(warnings.into_iter().map(|message| SkillCheckFinding {
            path: path.clone(),
            line: None,
            severity: CheckSeverity::Error,
            code: "config",
            message,
        }));
    report.sort();
    report
}

fn read_skill_config(
    path: &Path,
    explicit: bool,
) -> Result<atomcode_config::config::SkillsConfig, SkillCheckReport> {
    // Validate only the section the checker uses, without running startup
    // migrations or interpreting unrelated settings such as provider tables.
    #[derive(serde::Deserialize)]
    struct ConfigSections {
        #[serde(default)]
        skills: atomcode_config::config::SkillsConfig,
    }

    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if !explicit && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Default::default());
        }
        Err(error) => {
            return Err(config_failure(
                path.to_owned(),
                None,
                t(Msg::CliCannotReadConfig {
                    error: &error.to_string(),
                })
                .into_owned(),
            ))
        }
    };
    toml::from_str::<ConfigSections>(&source)
        .map(|config| config.skills)
        .map_err(|error| {
            let line = error.span().map(|span| {
                1 + source.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
            });
            config_failure(
                path.to_owned(),
                line,
                t(Msg::CliCannotParseConfig {
                    message: &error.message().to_string(),
                })
                .into_owned(),
            )
        })
}

fn config_failure(path: PathBuf, line: Option<usize>, message: String) -> SkillCheckReport {
    SkillCheckReport {
        findings: vec![SkillCheckFinding {
            path,
            line,
            severity: CheckSeverity::Error,
            code: "config",
            message,
        }],
        ..Default::default()
    }
}

fn print_text(report: &SkillCheckReport) {
    let errors = report.errors();
    let warnings = report.warnings();
    println!(
        "{}",
        t(Msg::CliSkillCheckCheckedLoadedErrorS {
            checked: &report.checked.to_string(),
            loaded: &report.loaded.to_string(),
            errors: &errors.to_string(),
            warnings: &warnings.to_string()
        })
    );
    for finding in &report.findings {
        println!("{}", format_finding(finding));
    }
    for path in &report.withheld {
        println!(
            "{}",
            t(Msg::CliInfoTrustShellSnippetsToolGrants {
                path: &path.display().to_string()
            })
        );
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
