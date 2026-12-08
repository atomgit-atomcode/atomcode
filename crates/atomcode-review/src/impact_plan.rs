//! Deterministic review planning from the diff itself.
//!
//! The reviewer still reasons with the model, but the first exploration target should be
//! stable: changed symbols and high-risk lifecycle/API seams from the diff, not whatever
//! file the model happens to grep first.

use std::collections::{BTreeMap, BTreeSet};

/// Render a compact impact-oriented review plan for the provided unified diff.
pub fn render_review_impact_plan(diff: &str) -> String {
    let files = changed_files(diff);
    let targets = extract_targets(diff);
    let contract_checks = lifecycle_contract_checks(diff);

    let mut out = String::from(
        "## Review impact plan (deterministic, code-graph guided)\n\n\
         Use this plan to keep exploration bounded. Prefer code-intelligence tools over \
         broad grep/read loops. Batch independent tool calls and reuse evidence already supplied. The DIFF remains authoritative.\n\n",
    );

    if files.is_empty() {
        out.push_str("- Changed files: none parsed from the diff.\n");
    } else {
        out.push_str("- Changed files:\n");
        for f in &files {
            out.push_str(&format!("  - {f}\n"));
        }
    }

    render_shared_blob_evidence(&mut out, diff);

    if targets.is_empty() {
        render_contract_checks(&mut out, &contract_checks);
        out.push_str("\nNo high-risk symbol targets were inferred. Review the changed hunks and only use deeper code-graph tools if a hunk changes runtime behavior, dependency resolution, or public contracts.\n");
        return out;
    }

    render_contract_checks(&mut out, &contract_checks);

    out.push_str(
        "\nHigh-risk review targets. For each target, first inspect the changed hunk, then use \
         `list_symbols`/`read_symbol` for local context and `find_references` + \
         `trace_callers`/`trace_callees` or `file_dependencies`/`blast_radius` for the \
         affected path. Do not conclude clean until these target contracts are checked:\n",
    );
    for t in targets {
        out.push_str(&format!(
            "\n- `{}` in `{}` [{}]\n  - why: {}\n  - code-graph recipe: `list_symbols`/`read_symbol` in this file; `find_references` for `{}`; `trace_callers`/`trace_callees` if the graph has this symbol; `file_dependencies` or `blast_radius` for the file when symbol graph is unavailable.\n",
            t.symbol, t.file, t.kind, t.reason, t.symbol
        ));
    }
    out
}

/// Compare Git's full post-image object IDs once for all reviewers. Equal IDs
/// establish equal Git blob content, independent of path or file mode.
fn render_shared_blob_evidence(out: &mut String, diff: &str) {
    let mut groups: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for section in diff.split("\ndiff --git ") {
        let header = section
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with("@@"));
        let mut mode = None;
        let mut blob = None;
        let mut path = None;
        for line in header {
            if let Some(index) = line.strip_prefix("index ") {
                let mut fields = index.split_whitespace();
                blob = fields
                    .next()
                    .and_then(|range| range.split_once(".."))
                    .map(|(_, oid)| oid);
                mode = fields.next().or(mode);
            } else if let Some(new_mode) = line
                .strip_prefix("new file mode ")
                .or_else(|| line.strip_prefix("new mode "))
            {
                mode = Some(new_mode);
            } else if let Some(post_image) = line.strip_prefix("+++ b/") {
                path = Some(post_image);
                break;
            }
        }
        if !matches!(mode, Some("100644" | "100755")) {
            continue;
        }
        let blob = blob.filter(|oid| {
            matches!(oid.len(), 40 | 64)
                && oid.bytes().all(|c| c.is_ascii_hexdigit())
                && oid.bytes().any(|c| c != b'0')
        });
        if let (Some(blob), Some(path)) = (blob, path) {
            groups
                .entry(blob)
                .or_default()
                .insert(path.trim_end_matches('\t'));
        }
    }

    let mut identical = groups.values().filter(|paths| paths.len() > 1).peekable();
    if identical.peek().is_none() {
        return;
    }
    out.push_str("\nGit evidence already checked for this diff. The following groups share a post-change Git blob. Reuse this evidence for content-equality checks. Still check path-specific behavior, file modes, and comparisons to external sources where relevant.\n");
    for group in identical.take(8) {
        out.push_str("- Same post-change Git content:");
        for path in group.iter().take(8) {
            out.push_str(&format!(" {path:?}"));
        }
        out.push('\n');
    }
}

fn render_contract_checks(out: &mut String, checks: &[String]) {
    if checks.is_empty() {
        return;
    }

    out.push_str("\nLifecycle contract checks:\n");
    for check in checks {
        out.push_str(&format!("- {check}\n"));
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Target {
    file: String,
    symbol: String,
    kind: &'static str,
    reason: &'static str,
}

fn changed_files(diff: &str) -> Vec<String> {
    crate::rules::changed_files_from_diff(diff)
}

fn extract_targets(diff: &str) -> Vec<Target> {
    let mut current_file = String::new();
    let mut set = BTreeSet::new();
    // File headers only exist OUTSIDE a hunk: inside one, `--- x` / `+++ y` are deleted /
    // added CONTENT. Without this gate the affected-file attribution shifted to a content
    // line and every following symbol was credited to a file that does not exist.
    let mut in_hunk = false;

    for line in diff.lines() {
        // `diff --git` can never be hunk content (content lines start with '+', '-', ' ' or
        // '\\'), so it ALWAYS ends the current hunk — exactly like the annotator and the line
        // counter already treat it. Without this unconditional reset the gate below latches
        // `in_hunk` forever after the first hunk, every later file's `+++` header is read as
        // content, and that file's targets are credited to the first changed file.
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            if let Some(rest) = line.strip_prefix("+++ ") {
                let path = rest.trim().strip_prefix("b/").unwrap_or(rest.trim());
                current_file = if path == "/dev/null" {
                    String::new()
                } else {
                    path.to_string()
                };
                continue;
            }
            if !crate::diff::is_hunk_header(line) {
                continue;
            }
            in_hunk = true;
        }
        if current_file.is_empty() || crate::rules::is_low_signal_file(&current_file) {
            continue;
        }

        if line.starts_with("@@") {
            for sym in symbols_from_hunk_header(line) {
                set.insert(Target {
                    file: current_file.clone(),
                    symbol: sym,
                    kind: "changed symbol",
                    reason: "the hunk changes a named code region; check callers, callees, and contract consumers",
                });
            }
            continue;
        }

        if let Some(code) = hunk_code_line(line) {
            for sym in state_machine_tokens(code) {
                set.insert(Target {
                    file: current_file.clone(),
                    symbol: sym.clone(),
                    kind: "state/lifecycle",
                    reason: "event, phase, status, or turn lifecycle changes require checking producers and consumers in order",
                });
                for related in related_lifecycle_symbols(&sym) {
                    set.insert(Target {
                        file: current_file.clone(),
                        symbol: related.to_string(),
                        kind: "state/lifecycle",
                        reason: "paired lifecycle events and terminal notifications must be checked together for ordering regressions",
                    });
                }
            }
        }
        if let Some(code) = changed_code_line(line) {
            for sym in symbols_from_code(code) {
                let (kind, reason) = classify_symbol(&sym, code);
                set.insert(Target {
                    file: current_file.clone(),
                    symbol: sym,
                    kind,
                    reason,
                });
            }
        }
    }

    set.into_iter().take(24).collect()
}

fn lifecycle_contract_checks(diff: &str) -> Vec<String> {
    let mut checks = BTreeSet::new();
    let mut current_file = String::new();
    let mut hunk_lines: Vec<&str> = Vec::new();
    // Same grammar rule as `extract_targets`: a `+++ ` inside a hunk is content, and only
    // `diff --git` / a real file header can start a new file section.
    let mut in_hunk = false;

    for line in diff.lines() {
        // Same boundary as `extract_targets`: `diff --git` always ends the current file
        // section. Flush the previous file's pending hunk and reset the state, or every
        // later file's checks are credited to the first changed file.
        if line.starts_with("diff --git ") {
            flush_lifecycle_hunk(&current_file, &hunk_lines, &mut checks);
            hunk_lines.clear();
            in_hunk = false;
            continue;
        }
        if !in_hunk {
            if let Some(rest) = line.strip_prefix("+++ ") {
                flush_lifecycle_hunk(&current_file, &hunk_lines, &mut checks);
                let path = rest.trim().strip_prefix("b/").unwrap_or(rest.trim());
                current_file = if path == "/dev/null" {
                    String::new()
                } else {
                    path.to_string()
                };
                hunk_lines.clear();
                continue;
            }
            if !crate::diff::is_hunk_header(line) {
                continue;
            }
            in_hunk = true;
        }
        // Every `@@` header closes the previous hunk. The predicates in
        // `flush_lifecycle_hunk` say "in the SAME hunk", so letting two hunks accumulate
        // would merge unrelated terminal/follow-up changes into a false contract check.
        if line.starts_with("@@") {
            flush_lifecycle_hunk(&current_file, &hunk_lines, &mut checks);
            hunk_lines.clear();
            continue;
        }
        if !current_file.is_empty() && !crate::rules::is_low_signal_file(&current_file) {
            hunk_lines.push(line);
        }
    }
    flush_lifecycle_hunk(&current_file, &hunk_lines, &mut checks);

    checks.into_iter().collect()
}

fn flush_lifecycle_hunk(file: &str, hunk_lines: &[&str], checks: &mut BTreeSet<String>) {
    if file.is_empty() || hunk_lines.is_empty() {
        return;
    }

    let added_terminal = hunk_lines
        .iter()
        .any(|line| changed_code_line(line).is_some_and(terminal_event_line));
    let removed_terminal = hunk_lines.iter().any(|line| {
        line.strip_prefix('-')
            .filter(|_| !line.starts_with("---"))
            .map(str::trim)
            .is_some_and(terminal_event_line)
    });
    let mentions_follow_up_update = hunk_lines.iter().any(|line| {
        hunk_code_line(line).is_some_and(|code| {
            let lower = code.to_ascii_lowercase();
            lower.contains("goal_update")
                || lower.contains("goalupdate")
                || lower.contains("phasechange")
                || lower.contains("tokenusage")
                || lower.contains("emit(")
        })
    });

    if added_terminal && removed_terminal && mentions_follow_up_update {
        checks.insert(format!(
            "`{file}` reorders a terminal event around a follow-up update. Verify consumers still receive and process the follow-up update after the terminal event, especially non-goal turns and UIs that stop reading on `TurnComplete`/idle phase."
        ));
    } else if added_terminal && mentions_follow_up_update {
        checks.insert(format!(
            "`{file}` emits a terminal event in the same hunk as follow-up update/event emission. Verify terminal handling does not close the turn before later updates are delivered, especially non-goal paths."
        ));
    }
}

fn terminal_event_line(code: &str) -> bool {
    let lower = code.to_ascii_lowercase();
    lower.contains("finish_turn")
        || lower.contains("turncomplete")
        || lower.contains("phasechange(agentphase::idle")
}

fn changed_code_line(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('+')?;
    if line.starts_with("+++") {
        return None;
    }
    Some(rest.trim())
}

fn hunk_code_line(line: &str) -> Option<&str> {
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
        return None;
    }
    line.strip_prefix('+')
        .or_else(|| line.strip_prefix(' '))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn symbols_from_hunk_header(header: &str) -> Vec<String> {
    let Some(after) = header.rsplit("@@").next() else {
        return Vec::new();
    };
    symbol_words(after)
        .into_iter()
        .filter(|s| looks_like_symbol(s))
        .take(3)
        .collect()
}

fn symbols_from_code(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let patterns = [
        "fn ",
        "struct ",
        "enum ",
        "trait ",
        "impl ",
        "pub fn ",
        "pub struct ",
        "pub enum ",
    ];
    for pat in patterns {
        if let Some(idx) = code.find(pat) {
            let rest = &code[idx + pat.len()..];
            if let Some(sym) = symbol_words(rest)
                .into_iter()
                .find(|s| looks_like_symbol(s))
            {
                out.push(sym);
            }
        }
    }
    out
}

fn state_machine_tokens(code: &str) -> Vec<String> {
    symbol_words(code)
        .into_iter()
        .filter(|s| {
            let lower = s.to_ascii_lowercase();
            s.ends_with("Event")
                || s.ends_with("Update")
                || s.ends_with("Phase")
                || s.ends_with("State")
                || lower.contains("finish")
                || lower.contains("turncomplete")
                || lower.contains("cancel")
                || lower.contains("goal")
                || lower.contains("status")
        })
        .filter(|s| looks_like_symbol(s))
        .take(8)
        .collect()
}

fn related_lifecycle_symbols(symbol: &str) -> &'static [&'static str] {
    let lower = symbol.to_ascii_lowercase();
    if lower.contains("finish_turn") || lower.contains("finish") {
        &["TurnComplete", "GoalUpdate", "PhaseChange", "Idle"]
    } else if lower.contains("goalupdate") || symbol == "GoalUpdate" {
        &["TurnComplete", "finish_turn", "PhaseChange"]
    } else if lower.contains("turncomplete") || symbol == "TurnComplete" {
        &["GoalUpdate", "finish_turn", "PhaseChange"]
    } else {
        &[]
    }
}

fn classify_symbol(symbol: &str, code: &str) -> (&'static str, &'static str) {
    let lower = format!(
        "{} {}",
        symbol.to_ascii_lowercase(),
        code.to_ascii_lowercase()
    );
    if lower.contains("event")
        || lower.contains("phase")
        || lower.contains("state")
        || lower.contains("finish")
        || lower.contains("turn")
        || lower.contains("goal")
    {
        (
            "state/lifecycle",
            "state-machine or event lifecycle changes can break producer/consumer ordering and cancellation paths",
        )
    } else {
        (
            "changed symbol",
            "the hunk changes a named code region; check callers, callees, and contract consumers",
        )
    }
}

fn symbol_words(s: &str) -> Vec<String> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_matches('_').to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

fn looks_like_symbol(s: &str) -> bool {
    if s.len() < 3 {
        return false;
    }
    if matches!(
        s,
        "pub"
            | "fn"
            | "let"
            | "mut"
            | "self"
            | "Self"
            | "Some"
            | "None"
            | "true"
            | "false"
            | "String"
            | "Option"
            | "Result"
            | "Vec"
            | "use"
            | "mod"
            | "impl"
    ) {
        return false;
    }
    s.chars().any(|c| c.is_ascii_alphabetic())
        && (s.contains('_') || s.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::{extract_targets, render_review_impact_plan};

    #[test]
    fn goal_lifecycle_diff_gets_state_machine_and_code_graph_plan() {
        let diff = r#"diff --git a/crates/atomcode-core/src/agent/mod.rs b/crates/atomcode-core/src/agent/mod.rs
--- a/crates/atomcode-core/src/agent/mod.rs
+++ b/crates/atomcode-core/src/agent/mod.rs
@@ -413,6 +413,7 @@ pub enum AgentEvent {
     GoalUpdate {
         active: bool,
         round: u32,
+        tokens_used: u64,
         condition: String,
     }
diff --git a/crates/atomcode-bridge/src/runtime.rs b/crates/atomcode-bridge/src/runtime.rs
--- a/crates/atomcode-bridge/src/runtime.rs
+++ b/crates/atomcode-bridge/src/runtime.rs
@@ -444,9 +444,9 @@ impl Bridge {
                 if let Some(g) = self.goal.as_mut() {
                     g.active = false;
                 }
+                self.finish_turn(reason, messages);
                 if let Some(g) = self.goal.take() {
                     self.emit(goal_update_ev(&g));
                 }
-                self.finish_turn(reason, messages);
             }
diff --git a/crates/atomcode-tuix/src/event_loop/mod.rs b/crates/atomcode-tuix/src/event_loop/mod.rs
--- a/crates/atomcode-tuix/src/event_loop/mod.rs
+++ b/crates/atomcode-tuix/src/event_loop/mod.rs
@@ -9001,6 +9001,7 @@ fn handle_agent_event(...) {
         AgentEvent::GoalUpdate { active, round, elapsed_secs, tokens_used, condition, last_reason } => {
             if active {
                 state.goal_condition = Some(condition);
             }
         }
"#;

        let plan = render_review_impact_plan(diff);

        assert!(plan.contains("Review impact plan"), "{plan}");
        assert!(plan.contains("state/lifecycle"), "{plan}");
        assert!(plan.contains("find_references"), "{plan}");
        assert!(plan.contains("trace_callers"), "{plan}");
        assert!(plan.contains("GoalUpdate"), "{plan}");
        assert!(plan.contains("finish_turn"), "{plan}");
        assert!(plan.contains("TurnComplete"), "{plan}");
        assert!(
            plan.contains("crates/atomcode-bridge/src/runtime.rs"),
            "{plan}"
        );
    }

    #[test]
    fn terminal_event_reordering_gets_contract_questions() {
        let diff = r#"diff --git a/crates/atomcode-bridge/src/runtime.rs b/crates/atomcode-bridge/src/runtime.rs
--- a/crates/atomcode-bridge/src/runtime.rs
+++ b/crates/atomcode-bridge/src/runtime.rs
@@ -445,11 +445,11 @@ impl Bridge {
                     g.active = false;
                     g.last_eval_reason = Some(verdict);
                 }
+                self.finish_turn(reason, messages);
                 if let Some(g) = self.goal.take() {
                     let ev = goal_update_ev(&g);
                     self.emit(ev);
                 }
-                self.finish_turn(reason, messages);
             }
"#;

        let plan = render_review_impact_plan(diff);

        assert!(plan.contains("Lifecycle contract checks"), "{plan}");
        assert!(
            plan.contains("terminal event") && plan.contains("follow-up update"),
            "{plan}"
        );
        assert!(plan.contains("non-goal"), "{plan}");
    }

    #[test]
    fn manifest_only_diff_does_not_create_high_risk_symbol_targets() {
        let diff = r#"diff --git a/Cargo.lock b/Cargo.lock
--- a/Cargo.lock
+++ b/Cargo.lock
@@ -1,5 +1,5 @@
 version = 3
-name = "a"
+name = "b"
"#;

        let plan = render_review_impact_plan(diff);

        assert!(plan.contains("Review impact plan"), "{plan}");
        assert!(plan.contains("No high-risk symbol targets"), "{plan}");
        assert!(!plan.contains("trace_callers"), "{plan}");
    }

    #[test]
    fn in_hunk_content_lines_do_not_shift_target_file_attribution() {
        // `+++ note` is an ADDED content line here, not a file header. Treating it as one
        // pointed `current_file` at "note" and every symbol after it at a non-existent file.
        let diff = r#"diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,3 @@ fn handle_goal_event() {
+++ note
 fn finish_turn() {}
"#;

        let targets = extract_targets(diff);
        assert!(!targets.is_empty(), "targets extracted");
        assert!(
            targets.iter().all(|t| t.file == "src/a.rs"),
            "every target belongs to the real changed file: {targets:?}"
        );
    }

    #[test]
    fn in_hunk_state_does_not_leak_across_the_next_file_section() {
        // `diff --git` always ends the hunk. If the state latched `in_hunk` forever, the
        // second file's `+++` header would be read as content and its symbols credited to
        // the FIRST changed file — multi-file diffs regress.
        let diff = r#"diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,2 @@ fn alpha_one() {
+let a = 1;
diff --git a/src/c.rs b/src/c.rs
--- a/src/c.rs
+++ b/src/c.rs
@@ -10,2 +10,3 @@ fn handle_goal_event() {
+let c = 2;
"#;

        let targets = extract_targets(diff);
        assert!(
            targets
                .iter()
                .any(|t| t.file == "src/a.rs" && t.symbol == "alpha_one"),
            "first file keeps its own target: {targets:?}"
        );
        assert!(
            targets
                .iter()
                .any(|t| t.file == "src/c.rs" && t.symbol == "handle_goal_event"),
            "second file's target must not be credited to the first: {targets:?}"
        );
        assert!(
            !targets
                .iter()
                .any(|t| t.file == "src/a.rs" && t.symbol == "handle_goal_event"),
            "second file's symbol leaking into the first file means the hunk state latched: {targets:?}"
        );
    }

    #[test]
    fn lifecycle_checks_are_attributed_to_the_file_they_belong_to_in_a_multi_file_diff() {
        // Same latched-state failure, observed through the lifecycle checks path.
        let diff = r#"diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,2 @@ fn alpha_one() {
+let a = 1;
diff --git a/src/c.rs b/src/c.rs
--- a/src/c.rs
+++ b/src/c.rs
@@ -10,2 +10,3 @@ fn handle_c() {
-                self.finish_turn(reason, messages);
+                self.finish_turn(reason, messages);
+                self.emit(goal_update_ev(&g));
"#;

        let plan = render_review_impact_plan(diff);
        assert!(
            plan.lines()
                .any(|l| l.contains("reorders a terminal event") && l.contains("src/c.rs")),
            "the reordering check belongs to src/c.rs: {plan}"
        );
        assert!(
            !plan
                .lines()
                .any(|l| l.contains("reorders a terminal event") && l.contains("src/a.rs")),
            "the reordering check must not be credited to src/a.rs: {plan}"
        );
    }

    #[test]
    fn lifecycle_checks_do_not_merge_two_unrelated_hunks() {
        // Every `@@` header closes its hunk. The check predicates say "in the SAME hunk",
        // so a terminal change in hunk 2 must not combine with a follow-up update in hunk 1
        // into a fabricated reordering check.
        let diff = r#"diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,2 @@ fn alpha_one() {
+                self.emit(goal_update_ev(&g));
@@ -20,1 +21,2 @@ fn beta_two() {
-                self.finish_turn(reason, messages);
+                self.finish_turn(reason, messages);
"#;

        let plan = render_review_impact_plan(diff);
        assert!(
            !plan
                .lines()
                .any(|l| l.contains("reorders a terminal event")),
            "two unrelated hunks must not merge into a contract check: {plan}"
        );
    }
}
