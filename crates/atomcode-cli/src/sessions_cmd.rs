use atomcode_config::i18n::{t, Msg};
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use atomcode_capabilities::pathnorm;
use atomcode_capabilities::session::{CatalogEntry, CatalogPresence, SessionManager};
use atomcode_capabilities::ProductDirs;
use clap::Subcommand;
use serde::Serialize;

#[derive(Subcommand)]
pub(crate) enum SessionsCli {
    /// List saved conversations, newest first.
    List {
        /// Include only sessions recorded for this working directory.
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// Print a single versioned JSON document.
        #[arg(long)]
        json: bool,
        /// Return at most this many sessions (default: all).
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Serialize)]
struct SessionList {
    schema_version: u32,
    sessions: Vec<SessionRow>,
}

#[derive(Serialize)]
struct SessionRow {
    id: String,
    name: String,
    working_dir: PathBuf,
    message_count: usize,
    updated_at: i64,
    fork_root_id: Option<String>,
    legacy: bool,
    needs_newer_version: bool,
    working_directory_available: bool,
}

impl From<CatalogEntry> for SessionRow {
    fn from(entry: CatalogEntry) -> Self {
        let working_directory_available = entry.working_directory_available();
        Self {
            id: entry.id,
            name: entry.name,
            working_dir: entry.working_dir,
            message_count: entry.message_count,
            updated_at: entry.updated_at_ms,
            fork_root_id: entry.fork_root_id,
            legacy: entry.presence == CatalogPresence::LegacyOnly,
            needs_newer_version: entry.needs_newer_version,
            working_directory_available,
        }
    }
}

pub(crate) fn handle(command: SessionsCli, dirs: &ProductDirs) -> Result<()> {
    let SessionsCli::List { cwd, json, limit } = command;
    let cwd = cwd
        .map(std::path::absolute)
        .transpose()
        .context(t(Msg::CliResolveSessionWorkingDirectoryFilter))?
        .map(|path| pathnorm::canonicalize(&path).unwrap_or(path));
    let root = SessionManager::sessions_root(dirs);
    let scan = SessionManager::scan_catalog(&root);
    if let Some(error) = scan.diagnostics.iter().find(|d| d.path == root) {
        bail!(t(Msg::CliReadSessionCatalog {
            root: &root.display().to_string(),
            message: &error.message.to_string()
        }));
    }
    if !scan.diagnostics.is_empty() {
        eprintln!(
            "{}",
            t(Msg::CliSessionCatalogReportedIssueSWhile {
                diagnostics: &scan.diagnostics.len().to_string()
            })
        );
    }
    let sessions: Vec<SessionRow> = scan
        .entries
        .into_iter()
        .filter(|entry| !entry.delegated() && entry.has_conversation())
        .filter(|entry| {
            cwd.as_ref().is_none_or(|cwd| {
                entry.working_dir == *cwd
                    || pathnorm::canonicalize(&entry.working_dir).is_ok_and(|path| path == *cwd)
            })
        })
        .take(limit.unwrap_or(usize::MAX))
        .map(SessionRow::from)
        .collect();
    let mut stdout = io::stdout().lock();
    if json {
        let report = SessionList {
            schema_version: 1,
            sessions,
        };
        writeln!(stdout, "{}", serde_json::to_string(&report)?)?;
    } else if sessions.is_empty() {
        writeln!(stdout, "{}", t(Msg::CliSavedSessions))?;
    } else {
        for row in sessions {
            let availability = match (row.needs_newer_version, row.working_directory_available) {
                (true, _) => t(Msg::CliRequiresNewerAtomcode),
                (false, false) => t(Msg::CliWorkingDirectoryUnavailable2),
                (false, true) => "".into(),
            };
            writeln!(
                stdout,
                "{}\t{}\t{}{}",
                row.id,
                row.name.escape_debug(),
                row.working_dir.to_string_lossy().escape_debug(),
                availability
            )?;
        }
    }
    Ok(())
}

/// Count recorded consumption, including work later undone. Never resume or migrate a session.
pub(crate) fn usage(dirs: &ProductDirs, id: &str, json: bool) -> Result<()> {
    use atomcode_kernel::session::SessionEvent;
    let root = SessionManager::sessions_root(dirs);
    let scan = SessionManager::scan_catalog(&root);
    if scan.diagnostics.iter().any(|d| d.path == root) {
        bail!(t(Msg::CliReadSessionCatalog2));
    }
    let mut matches = scan.entries.iter().filter(|e| !e.delegated() && e.id == id);
    let entry = matches.next().context(t(Msg::CliSavedSessionNotFound))?;
    if matches.next().is_some() {
        bail!(t(Msg::CliAmbiguousSessionIdAcrossProjects));
    }
    if entry.needs_newer_version {
        bail!(t(Msg::CliSessionRequiresNewerVersionAtomcode));
    }
    let manager = SessionManager::with_root(root.join(&entry.project_bucket));
    if entry.presence == CatalogPresence::LegacyOnly || !manager.is_event_session(id) {
        bail!(t(Msg::CliSessionNoNativeEventLog));
    }
    // A fork copies the parent's log. Only facts after that prefix belong to this session.
    let header = manager
        .read_event_header(id)
        .map_err(|_| anyhow::anyhow!(t(Msg::CliReadSessionEventHeader)))?;
    if header.id != id || header.member.is_some() {
        bail!(t(Msg::CliSessionHeaderIdentifyRequestedStandaloneSession));
    }
    let events = manager
        .load_events(id)
        .map_err(|_| anyhow::anyhow!(t(Msg::CliReadSessionEventLog)))?;
    if header.inherited > events.len() {
        bail!(t(Msg::CliSessionEventLogMissingInheritedRecords));
    }
    let mut prompt = 0u64;
    let mut completion = 0u64;
    let mut cached = 0u64;
    let mut records = 0u64;
    for item in events.into_iter().skip(header.inherited) {
        if let SessionEvent::Usage { usage, .. } = item.event {
            records += 1;
            prompt += u64::from(usage.prompt);
            completion += u64::from(usage.completion);
            cached += u64::from(usage.cached);
        }
    }
    let mut out = io::stdout().lock();
    if json {
        let report = serde_json::json!({
            "schema_version": 1, "session_id": id, "usage_records": records,
            "prompt_tokens": prompt, "completion_tokens": completion,
            "cached_tokens": cached, "total_tokens": prompt + completion
        });
        writeln!(out, "{report}")?;
    } else {
        writeln!(
            out,
            "{}",
            t(Msg::CliSessionUsageRecordsPromptCompletionCached {
                reason: &id.escape_debug().to_string(),
                records: &records.to_string(),
                prompt: &prompt.to_string(),
                completion: &completion.to_string(),
                cached: &cached.to_string(),
                completion2: &(prompt + completion).to_string()
            })
        )?;
    }
    Ok(())
}
