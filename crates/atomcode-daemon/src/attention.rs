//! Sessions that want a person: a turn that ended while nobody was looking, and
//! a turn the last run of AtomCode was cut off in.
//!
//! The facts live with the session (`atomcode_capabilities::session`); this is
//! where the daemon marks them and where the web page reads and answers them.
use std::path::Path;

use atomcode_capabilities::session::{CatalogEntry, SessionStoreError, INTERRUPTED_OFFERED_FOR_MS};
use atomcode_config::i18n::{t, Msg};
use atomcode_kernel::event::StopReason;
use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::{native_live, NativeSessionManager};

/// How many are offered at once, newest first.
const OFFERED_AT_ONCE: usize = 10;

/// A turn of `session` ended. Unless a person ended it, they may not know yet.
///
/// A session the terminal holds is left to the terminal: what ends on its
/// screen has been seen. A page looking at the session takes the mark off.
pub(crate) fn turn_ended(working_dir: &Path, session: &str, reason: StopReason) {
    if reason == StopReason::Cancelled {
        return;
    }
    let bucket = NativeSessionManager::for_project(
        working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let session = session.to_string();
    let mark = move || {
        if native_live::terminal_holds(&session) {
            return;
        }
        if let Err(error) = bucket.set_unread(&session, true) {
            tracing::debug!(%session, %error, "finished turn not marked unread");
        }
    };
    // Called where a hub's lock is held; asking the terminal takes its own.
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => drop(runtime.spawn_blocking(mark)),
        Err(_) => mark(),
    }
}

/// One cut-off turn, as the page offers it.
#[derive(Debug, Serialize)]
pub(crate) struct InterruptedSession {
    project_hash: String,
    id: String,
    name: String,
    working_dir: std::path::PathBuf,
    /// When it last did something, Unix milliseconds.
    at: u64,
    /// Nothing was done with the message yet: opening the session sends it.
    unanswered: bool,
}

/// The recent sessions whose last turn was cut off, newest first.
fn interrupted_in_root(
    root: &Path,
    entries: Vec<CatalogEntry>,
    now_ms: u64,
) -> Vec<InterruptedSession> {
    let (mut entries, _) = crate::visible_catalog_entries(root, entries, None);
    let since = now_ms.saturating_sub(INTERRUPTED_OFFERED_FOR_MS);
    entries.retain(|entry| {
        // An unattended run answers to its schedule, which runs it again.
        entry.origin != atomcode_capabilities::session::manager::SessionOrigin::Scheduled
            && !entry.needs_newer_version
            && u64::try_from(entry.updated_at_ms).unwrap_or(0) >= since
    });
    crate::legacy_convert::repair_catalog_names_for_display_in_root(root, &mut entries);
    let turns = atomcode_capabilities::session::side_by_side(&entries, |entry| {
        NativeSessionManager::with_root(root.join(&entry.project_bucket))
            .interrupted_turn(&entry.id)
            .unwrap_or_else(|error| {
                tracing::debug!(session = %entry.id, %error, "interrupted turn not read");
                None
            })
    });
    let mut found: Vec<_> = entries
        .into_iter()
        .zip(turns)
        .filter_map(|(entry, turn)| {
            let turn = turn?;
            Some(InterruptedSession {
                project_hash: entry.project_bucket,
                id: entry.id,
                name: entry.name,
                working_dir: entry.working_dir,
                at: turn.at,
                unanswered: turn.unanswered,
            })
        })
        .collect();
    found.sort_by_key(|session| std::cmp::Reverse(session.at));
    found.truncate(OFFERED_AT_ONCE);
    found
}

/// GET /sessions/interrupted
pub(crate) async fn interrupted() -> impl IntoResponse {
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    match crate::run_session_catalog_io(move || {
        let entries = crate::catalog_scan_in_root(&root)?.entries;
        let now = u64::try_from(atomcode_capabilities::session::now_ms()).unwrap_or(0);
        Ok(interrupted_in_root(&root, entries, now))
    })
    .await
    {
        Ok(sessions) => Json(sessions).into_response(),
        Err(error) => {
            tracing::warn!(%error, "interrupted sessions not listed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn bucket_of(hash: &str) -> Option<NativeSessionManager> {
    crate::valid_project_bucket(hash).then(|| {
        NativeSessionManager::with_root(
            NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
                .join(hash),
        )
    })
}

fn answer(outcome: Result<Result<(), SessionStoreError>, tokio::task::JoinError>) -> StatusCode {
    match outcome {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        // Somebody opened it in the meantime: theirs to go on with now.
        Ok(Err(SessionStoreError::SessionInUse { .. })) => StatusCode::CONFLICT,
        Ok(Err(SessionStoreError::NotFound { .. })) => StatusCode::NOT_FOUND,
        Ok(Err(error)) => {
            tracing::warn!(%error, "session not updated");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        Err(error) => {
            tracing::warn!(%error, "session not updated");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

fn invalid_project() -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(t(Msg::WebInvalidProject))).into_response()
}

/// POST /projects/:hash/sessions/:id/interrupted/close — not to be gone on with.
pub(crate) async fn close_interrupted(
    UrlPath((hash, id)): UrlPath<(String, String)>,
) -> axum::response::Response {
    let Some(bucket) = bucket_of(&hash) else {
        return invalid_project();
    };
    answer(
        tokio::task::spawn_blocking(move || {
            // Taking a lease creates its file; a name nobody has is refused first.
            bucket.read_event_header(&id)?;
            let lease = bucket.acquire_lease(&id)?;
            bucket.close_interrupted_turn(&lease)
        })
        .await,
    )
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct UnreadRequest {
    unread: bool,
}

/// POST /projects/:hash/sessions/:id/unread
pub(crate) async fn set_unread(
    UrlPath((hash, id)): UrlPath<(String, String)>,
    Json(request): Json<UnreadRequest>,
) -> axum::response::Response {
    let Some(bucket) = bucket_of(&hash) else {
        return invalid_project();
    };
    answer(tokio::task::spawn_blocking(move || bucket.set_unread(&id, request.unread)).await)
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_capabilities::session::{SessionMeta, StorageOwner};
    use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

    const NOW: u64 = 1_800_000_000_000;

    fn cut_off(root: &Path, dir: &Path, id: &str, at: u64, scheduled: bool) {
        let bucket = NativeSessionManager::with_root(root.join("0123456789abcdef"));
        let lease = bucket.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, dir.to_string_lossy(), at as i64);
        meta.owner = StorageOwner::Native;
        meta.name = format!("work {id}");
        meta.message_count = 1;
        if scheduled {
            meta.origin = atomcode_capabilities::session::manager::SessionOrigin::Scheduled;
        }
        bucket
            .create_event_session(&lease, &SessionHeader::new(id), &meta)
            .unwrap();
        let events = [
            SessionEvent::TurnStart { turn: 1 },
            SessionEvent::UserMessage {
                turn: 1,
                text: "fix the build".into(),
                images: vec![],
            },
        ];
        let events: Vec<_> = events
            .into_iter()
            .enumerate()
            .map(|(i, event)| LoggedEvent {
                seq: i as u64 + 1,
                at,
                event,
            })
            .collect();
        bucket.append_events(&lease, &events).unwrap();
    }

    #[test]
    fn recent_cut_off_turns_are_offered_newest_first() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let day = 24 * 60 * 60 * 1_000;
        cut_off(root.path(), work.path(), "older", NOW - 2 * day, false);
        cut_off(root.path(), work.path(), "newer", NOW - day, false);
        cut_off(root.path(), work.path(), "long-ago", NOW - 30 * day, false);
        cut_off(root.path(), work.path(), "scheduled", NOW - day, true);
        cut_off(root.path(), work.path(), "open", NOW - day, false);
        let bucket = NativeSessionManager::with_root(root.path().join("0123456789abcdef"));
        let _held = bucket.acquire_lease("open").unwrap();

        let entries = crate::catalog_scan_in_root(root.path()).unwrap().entries;
        assert_eq!(entries.len(), 5);
        let offered = interrupted_in_root(root.path(), entries, NOW);
        assert_eq!(
            offered
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            ["newer", "older"]
        );
        assert_eq!(offered[0].name, "work newer");
        assert!(offered[0].unanswered);
    }
}
