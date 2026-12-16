//! `atomcode telemetry ...` subcommands.

use anyhow::Result;
use atomcode_config::config::TelemetryConfig;
use atomcode_i18n::product::{t, t_verbatim, Msg};
use atomcode_telemetry::{
    config::{resolve, ProcessEnv},
    queue::Queue,
    CliOverride, Event, Telemetry, TelemetryState,
};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::sync::Arc;
use std::time::Duration;

pub fn status(atomcode_dir: &std::path::Path, cfg: &TelemetryConfig) -> Result<()> {
    let resolved = resolve(
        cfg.enabled,
        cfg.endpoint.as_deref(),
        &CliOverride::default(),
        atomcode_dir.to_path_buf(),
        &ProcessEnv,
        atomcode_config::config::offline::is_offline_active(),
    );
    match &resolved.state {
        TelemetryState::Enabled => println!("{}", t(Msg::TelemetryStatusEnabled)),
        TelemetryState::Disabled(r) => {
            println!(
                "{}",
                t(Msg::TelemetryStatusDisabled {
                    reason: &r.to_string()
                })
            )
        }
    }
    let cfg_enabled = match cfg.enabled {
        Some(v) => v.to_string(),
        None => t(Msg::TelemetryStatusDefaultTrue).into_owned(),
    };
    println!(
        "{}",
        t_verbatim(Msg::TelemetryStatusConfig {
            enabled: &cfg_enabled,
            path: &atomcode_dir.display().to_string(),
        })
    );
    let qdir = atomcode_dir.join("telemetry/queue");
    if qdir.exists() {
        let q = Queue::open(qdir)?;
        let s = q.stats()?;
        let kb = format!("{:.1}", s.total_bytes as f64 / 1024.0);
        println!(
            "{}",
            t(Msg::TelemetryStatusQueue {
                events: s.total_events,
                segments: s.segment_count,
                kb: &kb,
            })
        );
        if s.stranded_partial_count > 0 {
            let pkb = format!("{:.1}", s.stranded_partial_bytes as f64 / 1024.0);
            println!(
                "{}",
                t(Msg::TelemetryStatusPartial {
                    segments: s.stranded_partial_count,
                    kb: &pkb,
                })
            );
        }
    } else {
        println!("{}", t(Msg::TelemetryStatusQueueEmpty));
    }
    println!(
        "{}",
        t_verbatim(Msg::TelemetryStatusEndpoint {
            endpoint: &resolved.endpoint,
        })
    );
    println!(
        "{}",
        t(Msg::TelemetryStatusSchema {
            version: atomcode_telemetry::SCHEMA_VERSION,
        })
    );

    // Enrich with persistent health counters if available.
    let health_path = atomcode_dir.join("telemetry/health.json");
    if let Ok(json) = std::fs::read_to_string(&health_path) {
        if let Ok(h) = serde_json::from_str::<atomcode_telemetry::CountersSnapshot>(&json) {
            let last_post = if h.last_post_unix_ms == 0 {
                t(Msg::TelemetryLastNever).into_owned()
            } else {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let secs_ago = ((now_ms - h.last_post_unix_ms) / 1000).max(0);
                if secs_ago < 60 {
                    t(Msg::TelemetryLastSeconds {
                        secs: secs_ago as u64,
                    })
                    .into_owned()
                } else if secs_ago < 3600 {
                    t(Msg::TelemetryLastMinutes {
                        mins: (secs_ago / 60) as u64,
                    })
                    .into_owned()
                } else {
                    t(Msg::TelemetryLastHours {
                        hours: (secs_ago / 3600) as u64,
                    })
                    .into_owned()
                }
            };
            let skb = format!("{:.1}", h.bytes_sent as f64 / 1024.0);
            println!(
                "{}",
                t(Msg::TelemetryStatusSent {
                    segments: h.segments_posted,
                    kb: &skb,
                    last: &last_post,
                })
            );
            println!(
                "{}",
                t(Msg::TelemetryTracked {
                    events: h.events_tracked
                })
            );
            if h.events_dropped_mpsc + h.events_dropped_disk > 0 {
                println!(
                    "{}",
                    t(Msg::TelemetryDropped {
                        mpsc: h.events_dropped_mpsc,
                        disk: h.events_dropped_disk,
                    })
                );
            }
        }
    }

    Ok(())
}

pub fn enable(cfg_path: &std::path::Path) -> Result<()> {
    write_flag(cfg_path, true)?;
    println!("{}", t(Msg::TelemetryEnabled));
    Ok(())
}

pub async fn disable(cfg_path: &std::path::Path, tel: &Arc<Telemetry>) -> Result<()> {
    // Goodbye event: fire only if currently enabled (not flapping disable→disable).
    if tel.is_enabled() {
        tel.track(Event::TelemetryDisabled);
        // Give the background sender a moment to write the event to disk.
        // Shutdown just blocks on the in-memory drain + force-rolls the segment;
        // the actual POST may happen on this run or the next (queued).
        tel.shutdown(Duration::from_millis(500)).await;
    }
    write_flag(cfg_path, false)?;
    println!("{}", t(Msg::TelemetryDisabled));
    Ok(())
}

pub fn dump(atomcode_dir: &std::path::Path, last: usize, pretty: bool) -> Result<()> {
    let qdir = atomcode_dir.join("telemetry/queue");
    if !qdir.exists() {
        println!("{}", t(Msg::TelemetryQueueEmpty));
        return Ok(());
    }
    for line in collect_tail_lines(&qdir, last)? {
        if pretty {
            let v: serde_json::Value = serde_json::from_str(&line)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else {
            println!("{}", line);
        }
    }
    Ok(())
}

fn collect_tail_lines(qdir: &std::path::Path, last: usize) -> Result<Vec<String>> {
    if last == 0 {
        return Ok(Vec::new());
    }

    let q = Queue::open(qdir.to_path_buf())?;
    let mut tail = VecDeque::with_capacity(last);
    for p in q.ready_segments_sorted()? {
        let file = std::fs::File::open(&p)?;
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let line = line?;
            if line.is_empty() {
                continue;
            }
            if tail.len() == last {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    }
    Ok(tail.into_iter().collect())
}

pub fn clear(atomcode_dir: &std::path::Path) -> Result<()> {
    let qdir = atomcode_dir.join("telemetry/queue");
    if !qdir.exists() {
        println!("{}", t(Msg::TelemetryQueueAlreadyEmpty));
        return Ok(());
    }
    let queue = Queue::open(qdir)?;
    let stats = queue.clear_inactive()?;
    if stats.skipped > 0 {
        println!(
            "{}",
            t(Msg::TelemetryClearedSkipped {
                removed: stats.removed,
                skipped: stats.skipped,
            })
        );
    } else {
        println!(
            "{}",
            t(Msg::TelemetryCleared {
                removed: stats.removed
            })
        );
    }
    Ok(())
}

pub fn recover(atomcode_dir: &std::path::Path) -> Result<()> {
    let qdir = atomcode_dir.join("telemetry/queue");
    if !qdir.exists() {
        println!("{}", t(Msg::TelemetryNoLegacy));
        return Ok(());
    }
    let queue = Queue::open(qdir)?;
    let recovered = queue.recover_legacy_partials()?;
    println!("{}", t(Msg::TelemetryRecovered { recovered }));
    Ok(())
}

fn write_flag(cfg_path: &std::path::Path, enabled: bool) -> Result<()> {
    let mut doc = if cfg_path.exists() {
        let s = std::fs::read_to_string(cfg_path)?;
        // REFUSE to overwrite a corrupt config. `unwrap_or_default()` here silently
        // discarded the parse error and started from an EMPTY document, so a single
        // TOML syntax error anywhere in `~/.atomcode/config.toml` (providers, keys,
        // …) meant `telemetry enable/disable` would replace the whole file with just
        // `[telemetry] enabled = …` — nuking every other setting without a word.
        s.parse::<toml_edit::DocumentMut>().map_err(|e| {
            anyhow::anyhow!(t(Msg::TelemetryTomlInvalid {
                path: &cfg_path.display().to_string(),
                error: &e.to_string(),
            }))
        })?
    } else {
        toml_edit::DocumentMut::new()
    };
    doc["telemetry"]["enabled"] = toml_edit::value(enabled);
    if let Some(parent) = cfg_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(cfg_path, doc.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_tail_lines_keeps_only_last_non_empty_lines() {
        let dir = tempfile::tempdir().unwrap();
        let qdir = dir.path().join("queue");
        std::fs::create_dir_all(&qdir).unwrap();
        std::fs::write(qdir.join("001.ndjson"), b"one\n\ntwo\n").unwrap();
        std::fs::write(qdir.join("002.ndjson"), b"three\nfour\n").unwrap();

        let lines = collect_tail_lines(&qdir, 2).unwrap();

        assert_eq!(lines, vec!["three".to_string(), "four".to_string()]);
    }

    #[test]
    fn write_flag_refuses_to_overwrite_a_corrupt_config() {
        // The refusal message is localized, so pin the table it is asserted
        // against instead of depending on the machine's locale.
        let _locale = atomcode_i18n::test_lock();
        atomcode_i18n::set_locale(atomcode_i18n::Locale::En);
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        let corrupt = "this is = not [valid toml";
        std::fs::write(&cfg, corrupt).unwrap();

        let err = write_flag(&cfg, true).expect_err("must refuse a corrupt config");
        assert!(
            err.to_string().contains("not valid TOML"),
            "error must name the cause; got: {err}"
        );
        // The corrupt file is left UNTOUCHED — no silent nuke.
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), corrupt);
    }

    #[test]
    fn write_flag_preserves_other_settings_on_a_valid_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, "[providers.foo]\nmodel = \"m\"\n").unwrap();

        write_flag(&cfg, true).unwrap();

        let after = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            after.contains("[providers.foo]"),
            "other settings kept: {after}"
        );
        assert!(
            after.contains("model = \"m\""),
            "other values kept: {after}"
        );
        assert!(
            after.contains("enabled = true"),
            "telemetry flag written: {after}"
        );
    }
}
