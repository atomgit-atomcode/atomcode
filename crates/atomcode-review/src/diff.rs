//! Diff line-number annotation: prefix every hunk content line with its REAL file line
//! number (parsed from `@@ -old,len +new,len @@` headers), so the model reports accurate
//! `line_start`/`line_end` without counting lines itself — a large accuracy win for
//! `report_finding` anchoring.
//!
//! Output format (metadata lines are kept verbatim — they carry the file names):
//!
//! ```text
//! diff --git a/src/a.rs b/src/a.rs
//! @@ -10,7 +10,10 @@ fn main() {
//! 10:  fn handle(r: &Request) -> Result<()> {
//! 11: -    let old = 1;
//! 11: +    let new = 2;
//! ```
//!
//! Added/context lines use the NEW file line number (what reviewers anchor to);
//! deleted lines use the OLD file line number.

/// Annotate a unified diff with real line numbers. Unparseable input degrades gracefully:
/// lines outside a known hunk are passed through unchanged.
pub fn annotate_diff_line_numbers(diff: &str) -> String {
    let mut out = String::with_capacity(diff.len() + diff.len() / 8);
    let mut old_line: u64 = 0;
    let mut new_line: u64 = 0;
    let mut in_hunk = false;

    for line in diff.split('\n') {
        // File/metadata lines: keep verbatim (they carry the file names) and end any hunk.
        //
        // `diff --git` (and the other non-path headers) can only ever be a section boundary:
        // no hunk CONTENT line starts that way (content starts with '+', '-', ' ' or '\\'),
        // so these stay unconditional — `diff --git` in particular MUST end the hunk, or the
        // next file's own headers get numbered as if they were content.
        //
        // The two PATH headers are the real ambiguity: a deleted `-- x` line renders as
        // `--- x`, and an added `++ y` as `+++ y`. Inside a hunk those are content, and
        // treating them as metadata dropped `in_hunk` mid-hunk and stripped the anchor from
        // every following line.
        let boundary = line.starts_with("diff --git")
            || line.starts_with("index ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
            || line.starts_with("similarity index")
            || line.starts_with("rename from")
            || line.starts_with("rename to")
            || line.starts_with("Binary files")
            || (!in_hunk && (line.starts_with("--- ") || line.starts_with("+++ ")));
        if boundary {
            in_hunk = false;
            out.push_str(line);
            out.push('\n');
            continue;
        }

        if line.starts_with("@@") {
            if let Some((o, n)) = parse_hunk_header(line) {
                old_line = o;
                new_line = n;
                in_hunk = true;
            } else {
                in_hunk = false;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }

        if !in_hunk || line.is_empty() {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        match line.as_bytes()[0] {
            b'+' => {
                out.push_str(&format!("{new_line}: {line}\n"));
                new_line += 1;
            }
            b'-' => {
                out.push_str(&format!("{old_line}: {line}\n"));
                old_line += 1;
            }
            b'\\' => {
                // "\ No newline at end of file" — keep verbatim, advances nothing.
                out.push_str(line);
                out.push('\n');
            }
            _ => {
                // Context line: anchor to the NEW file line number.
                out.push_str(&format!("{new_line}: {line}\n"));
                old_line += 1;
                new_line += 1;
            }
        }
    }

    // split('\n') yields a trailing empty segment for a trailing newline — drop the
    // extra newline we appended for it so the output matches the input's ending.
    if (!diff.ends_with('\n') && out.ends_with('\n'))
        || (diff.ends_with('\n') && out.ends_with("\n\n"))
    {
        out.pop();
    }
    out
}

/// True when `line` opens a hunk (`@@ -old,len +new,len @@ …`) — the point where a file
/// section's metadata ends and its CONTENT begins. Callers that must not mistake in-hunk
/// content (`--- x`, `+++ y`) for a file header use this instead of guessing at prefixes.
pub(crate) fn is_hunk_header(line: &str) -> bool {
    parse_hunk_header(line).is_some()
}

/// Parse `@@ -old_start[,len] +new_start[,len] @@ …` → (old_start, new_start).
fn parse_hunk_header(header: &str) -> Option<(u64, u64)> {
    let rest = header.strip_prefix("@@")?;
    let end = rest.find("@@")?;
    let spec = rest[..end].trim();
    let mut old_start = None;
    let mut new_start = None;
    for part in spec.split_whitespace() {
        if let Some(nums) = part.strip_prefix('-') {
            old_start = nums.split(',').next()?.parse::<u64>().ok();
        } else if let Some(nums) = part.strip_prefix('+') {
            new_start = nums.split(',').next()?.parse::<u64>().ok();
        }
    }
    match (old_start, new_start) {
        (Some(o), Some(n)) => Some((o, n)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotates_add_del_context_with_real_numbers() {
        let diff = "diff --git a/a.go b/a.go\n--- a/a.go\n+++ b/a.go\n@@ -10,3 +10,4 @@ func main() {\n ctx\n-old\n+new1\n+new2\n";
        let got = annotate_diff_line_numbers(diff);
        assert!(
            got.contains("diff --git a/a.go b/a.go\n"),
            "metadata kept verbatim"
        );
        assert!(
            got.contains("10:  ctx"),
            "context uses NEW number, got:\n{got}"
        );
        assert!(
            got.contains("11: -old"),
            "deletion uses OLD number, got:\n{got}"
        );
        assert!(
            got.contains("11: +new1"),
            "addition uses NEW number, got:\n{got}"
        );
        assert!(
            got.contains("12: +new2"),
            "second addition increments, got:\n{got}"
        );
    }

    #[test]
    fn multiple_hunks_reset_counters() {
        let diff = "+++ b/a.go\n@@ -1,1 +1,1 @@\n+x\n@@ -50,1 +60,1 @@\n+y\n";
        let got = annotate_diff_line_numbers(diff);
        assert!(got.contains("1: +x"));
        assert!(
            got.contains("60: +y"),
            "second hunk restarts at its own start:\n{got}"
        );
    }

    #[test]
    fn passthrough_outside_hunks_and_no_newline_marker() {
        let diff = "+++ b/a.go\n@@ -1,1 +1,1 @@\n+x\n\\ No newline at end of file\n";
        let got = annotate_diff_line_numbers(diff);
        assert!(
            got.contains("\\ No newline at end of file\n"),
            "marker kept verbatim"
        );
        // Garbage input degrades to passthrough.
        assert_eq!(annotate_diff_line_numbers("hello\nworld"), "hello\nworld");
    }

    #[test]
    fn in_hunk_content_that_looks_like_metadata_keeps_its_anchor() {
        // Deleting the SQL/lua comment `-- fixme` renders as `--- fixme`; adding `++ x`
        // renders as `+++ x`. Inside a hunk both are CONTENT: the buggy prefix match treated
        // them as file headers, dropped `in_hunk`, and unauthored the rest of the hunk (no
        // line numbers at all → wrong/absent finding anchors).
        let diff = "diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n\
                    @@ -1,3 +1,3 @@\n SELECT 1;\n--- fixme\n+++ x\n SELECT 2;\n";
        let got = annotate_diff_line_numbers(diff);
        assert!(
            got.contains("2: --- fixme"),
            "deleted `-- fixme` keeps the OLD-file anchor:\n{got}"
        );
        assert!(
            got.contains("2: +++ x"),
            "added `++ x` keeps the NEW-file anchor:\n{got}"
        );
        assert!(
            got.contains("3:  SELECT 2;"),
            "the rest of the hunk still advances instead of being passthrough:\n{got}"
        );
        // Metadata headers are still kept verbatim, not annotated as content.
        assert!(
            got.contains("\n--- a/q.sql\n"),
            "file header verbatim:\n{got}"
        );
        assert!(
            got.contains("\n+++ b/q.sql\n"),
            "file header verbatim:\n{got}"
        );
    }

    #[test]
    fn a_new_file_section_still_ends_the_previous_hunk() {
        // `diff --git` can never be hunk content; if the boundary check were gated on
        // `!in_hunk` too, the next file's own headers would be numbered as content and the
        // whole file section would lose its anchors.
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b\n\
                    diff --git a/c.rs b/c.rs\nnew file mode 100644\n--- /dev/null\n+++ b/c.rs\n\
                    @@ -0,0 +1 @@\n+c\n";
        let got = annotate_diff_line_numbers(diff);
        assert!(
            got.contains("\ndiff --git a/c.rs b/c.rs\n"),
            "second file header is metadata:\n{got}"
        );
        assert!(
            got.contains("\n+++ b/c.rs\n"),
            "second file's `+++` header stays verbatim:\n{got}"
        );
        assert!(
            got.contains("1: +c"),
            "second file's content is still anchored:\n{got}"
        );
    }

    #[test]
    fn hunk_header_detection_is_the_grammar_for_content_boundaries() {
        assert!(is_hunk_header("@@ -1,3 +1,2 @@ fn main() {"));
        assert!(is_hunk_header("@@ -10 +10 @@"));
        assert!(!is_hunk_header("+++ b/a.rs"));
        assert!(!is_hunk_header("@@not a hunk@@"));
    }
}
