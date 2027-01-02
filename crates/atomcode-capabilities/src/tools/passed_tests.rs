//! A test run prints a row for every test that passed, and those rows say nothing
//! the totals do not. They are read again on every later request, and in a result
//! too long to keep whole they push the failure out: a head and a tail of a run of
//! 500 tests show some 270 of the passes and may hide the one that failed.
//! This takes the passes out, so what is left is what the run was for.

/// Fewer rows than this are left as they are.
const FEWEST: usize = 10;

/// `output` without the rows of the tests that passed, and how many there were.
///
/// `None` unless a runner's own totals are in the output: a run that was cut
/// short, or text that only looks like a row, keeps every line it has. Failed,
/// skipped and todo tests stay, and so does whatever a test printed.
pub(super) fn without(output: &str) -> Option<(String, usize)> {
    let lines: Vec<&str> = output.split_inclusive('\n').collect();
    let mut keep = vec![true; lines.len()];
    let totals = |start: &str| {
        lines
            .iter()
            .any(|line| line.trim_start().starts_with(start))
    };
    let mut passed = 0;
    if lines.iter().any(|line| is_plan(line)) {
        passed += tap(&lines, &mut keep);
    }
    // cargo test, cargo nextest, and node's own reporter: one line a test.
    for (total, start, end) in [
        ("test result: ", "test ", " ... ok"),
        ("Summary [", "PASS [", ""),
        ("ℹ tests ", "✔ ", "ms)"),
    ] {
        if !totals(total) {
            continue;
        }
        for (line, keep) in lines.iter().zip(&mut keep) {
            let row = line.trim();
            if row.starts_with(start) && row.ends_with(end) {
                *keep = false;
                passed += 1;
            }
        }
    }
    (passed >= FEWEST).then(|| {
        let rest = lines.iter().zip(&keep).filter(|(_, keep)| **keep);
        (rest.map(|(line, _)| *line).collect(), passed)
    })
}

/// TAP: a passed test is its `# Subtest:` title, the plan of the tests inside
/// it, its `ok` line, and the block of details under that.
fn tap(lines: &[&str], keep: &mut [bool]) -> usize {
    let mut passed = 0;
    let mut open: Vec<(usize, &str, usize)> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let row = line.trim();
        let depth = indent(line);
        if let Some(name) = row.strip_prefix("# Subtest: ") {
            open.push((depth, name, at));
            continue;
        }
        let Some((ok, name)) = result(row) else {
            continue;
        };
        while open.last().is_some_and(|(inner, ..)| *inner > depth) {
            open.pop();
        }
        let title = open.pop_if(|(same, title, _)| *same == depth && *title == name);
        if !ok {
            continue;
        }
        passed += 1;
        keep[at] = false;
        if let Some((_, _, title)) = title {
            keep[title] = false;
            for inner in title + 1..at {
                if indent(lines[inner]) > depth && is_plan(lines[inner].trim_start()) {
                    keep[inner] = false;
                }
            }
        }
        if lines.get(at + 1).is_some_and(|next| next.trim() == "---") {
            let inside = indent(lines[at + 1]);
            let ends = |line: &&str| line.trim() == "..." && indent(line) == inside;
            if let Some(length) = lines[at + 1..].iter().position(ends) {
                keep[at + 1..=at + 1 + length].fill(false);
            }
        }
    }
    passed
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// `1..501`, at the start of the line.
fn is_plan(line: &str) -> bool {
    line.trim_end()
        .strip_prefix("1..")
        .is_some_and(|last| !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a TAP result line is a plain pass, and the test it names. A skipped
/// or todo test says `ok` too, with the reason after an unescaped `#`.
fn result(row: &str) -> Option<(bool, &str)> {
    let (ok, rest) = match row.strip_prefix("not ok ") {
        Some(rest) => (false, rest),
        None => (true, row.strip_prefix("ok ")?),
    };
    let name = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    if name.len() == rest.len() {
        return None;
    }
    let name = name.strip_prefix(" - ").unwrap_or(name.trim_start());
    match name.split_once(" # ") {
        Some((name, _)) => Some((false, name)),
        None => Some((ok, name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passes(range: std::ops::Range<usize>) -> String {
        range
            .map(|n| {
                format!(
                    "# Subtest: case {n}\nok {n} - case {n}\n  ---\n  duration_ms: 0.2\n  type: 'test'\n  ...\n"
                )
            })
            .collect()
    }

    #[test]
    fn a_failure_among_the_passes_is_what_is_left() {
        let failure =
            "# Subtest: broken\nnot ok 30 - broken\n  ---\n  error: 'expected 1'\n  ...\n";
        let skipped =
            "# Subtest: later\nok 31 - later # SKIP not here\n  ---\n  duration_ms: 0.1\n  ...\n";
        let printed = "# a line the test printed\n";
        let totals = "1..60\n# tests 60\n# pass 58\n# fail 1\n";
        let output = format!(
            "> npm test\nTAP version 13\n{}{failure}{skipped}{printed}{}{totals}[exit code 1]",
            passes(1..30),
            passes(32..61)
        );
        let (rest, passed) = without(&output).unwrap();
        assert_eq!(passed, 58);
        assert_eq!(
            rest,
            format!("> npm test\nTAP version 13\n{failure}{skipped}{printed}{totals}[exit code 1]")
        );
    }

    #[test]
    fn a_suite_goes_with_its_tests_and_stays_with_a_failed_one() {
        let suite = |n: usize, inner: &str, ok: &str| {
            format!("# Subtest: suite {n}\n{inner}    1..1\n{ok} {n} - suite {n}\n")
        };
        let good = "    # Subtest: in\n    ok 1 - in\n      ---\n      type: 'test'\n      ...\n";
        let bad = "    # Subtest: in\n    not ok 1 - in\n      ---\n      error: 'x'\n      ...\n";
        let mut output: String = (1..20).map(|n| suite(n, good, "ok")).collect();
        output += &suite(20, bad, "not ok");
        output += "1..20\n";
        let (rest, passed) = without(&output).unwrap();
        assert_eq!(passed, 38);
        assert_eq!(rest, format!("{}1..20\n", suite(20, bad, "not ok")));
    }

    #[test]
    fn cargo_and_node_rows_are_known_too() {
        for (row, other, totals) in [
            (
                "test a::b ... ok\n",
                "test a::c ... FAILED\ntest a::d ... ignored\n",
                "test result: FAILED. 40 passed; 1 failed; 1 ignored\n",
            ),
            (
                "        PASS [   0.004s] ( 1/41) crate a::b\n",
                "        FAIL [   0.004s] (41/41) crate a::c\n",
                "     Summary [   0.1s] 41 tests run: 40 passed, 1 failed\n",
            ),
            (
                "✔ does a thing (0.3ms)\n",
                "✖ does another (0.3ms)\n",
                "ℹ tests 41\nℹ pass 40\n",
            ),
        ] {
            let output = format!("{}{other}{}{totals}", row.repeat(20), row.repeat(20));
            assert_eq!(without(&output), Some((format!("{other}{totals}"), 40)));
        }
    }

    #[test]
    fn without_a_runners_totals_every_line_stays() {
        // Killed half way, and a file that only mentions such rows.
        assert_eq!(without(&format!("TAP version 13\n{}", passes(1..60))), None);
        assert_eq!(without(&"test a::b ... ok\n".repeat(60)), None);
        // Too few to be what made it long.
        assert_eq!(without(&format!("{}1..9\n", passes(1..10))), None);
    }
}
