//! Counts reported passing tests when a recognized runner prints a complete summary.
//!
//! A test command can still exit successfully after skipping tests. Compare
//! recognized summary counts in addition to the exit status. This cannot tell
//! whether the same individual tests ran or guarantee equivalent coverage.
//!
//! The two output streams are parsed separately. Ambiguous summaries and
//! partial multi-suite output yield no count. Only the format and the number
//! of passing tests leave this module.

use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::LazyLock;

/// Most bytes of one stream that are read. Summaries are printed last, so the end is what counts.
pub(crate) const SCAN_BYTES: usize = 256 * 1024;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("invalid test summary pattern {e}"))
}

/// Colour and cursor sequences (CSI) and terminal links (OSC).
static ANSI: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))"));
static NODE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?m)^[ℹ#] tests ([0-9]+)\n(?:[ℹ#] suites [0-9]+\n)?[ℹ#] pass ([0-9]+)\n[ℹ#] fail ([0-9]+)\n[ℹ#] cancelled ([0-9]+)\n[ℹ#] skipped ([0-9]+)\n[ℹ#] todo ([0-9]+)\n[ℹ#] duration_ms [0-9]+(?:\.[0-9]+)?$",
    )
});
static TAP: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(?:1\.\.([0-9]+)(?: #.*)?|(not )?ok( .*)?)$"));
static TAP_DIRECTIVE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|\s)#\s*(?:skip|todo)\b"));
static CARGO: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?m)^(?:running ([0-9]+) tests?|test result: (?:ok|FAILED)\. ([0-9]+) passed; ([0-9]+) failed; ([0-9]+) ignored; ([0-9]+) measured; [0-9]+ filtered out(?:; finished in \S+)?)$",
    )
});
static PYTEST: LazyLock<Regex> = LazyLock::new(|| {
    let item = r"[0-9]+ (?:passed|failed|skipped|deselected|xfailed|xpassed|warnings?|errors?|reruns?|retried)";
    re(&format!(
        r"(?m)^(=+ )?((?:{item}|no tests ran)(?:, {item})*) in [0-9]+(?:\.[0-9]+)?(?:s| seconds)(?: \([0-9:]+\))?(?: =+)?$"
    ))
});
static UNITTEST: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^-{70}\nRan ([0-9]+) (tests?) in [0-9]+\.[0-9]+s$"));
static JEST: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?m)^Test Suites: .* total\nTests: +((?:[0-9]+ (?:failed|skipped|todo|passed), )*)([0-9]+) total\nSnapshots: ")
});

/// What one runner's summary says in one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// No summary of this runner.
    Nothing,
    /// A summary of this runner that cannot be trusted.
    Unsure,
    /// This many tests ran and passed.
    Count(u64),
}

/// How many tests ran and passed, from the ends of a check's standard output and standard error
/// (each with whether its start was dropped). `None` unless exactly one trusted summary is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestCount {
    /// Recognized summary format.
    pub runner: &'static str,
    /// Number of reported passing tests.
    pub passed: u64,
}

pub(crate) fn read(streams: [(&str, bool); 2]) -> Option<TestCount> {
    let mut found = None;
    for (text, truncated) in streams {
        let (text, whole) = window(text, truncated);
        if text.is_empty() {
            continue;
        }
        let markers = scan_markers(&text);
        let node = if markers.node_tests && markers.node_dur { node(&text) } else { Seen::Nothing };
        // node's TAP reporter also prints a plan; its own block counts nested tests, so it wins.
        let tap = if node == Seen::Nothing && markers.tap { tap(&text, whole) } else { Seen::Nothing };
        let cargo = if markers.cargo_res { cargo(&text, whole, markers.cargo_run) } else { Seen::Nothing };
        let pytest = if markers.pytest { pytest(&text) } else { Seen::Nothing };
        let unittest = if markers.unittest { unittest(&text) } else { Seen::Nothing };
        let jest = if markers.jest_suites && markers.jest_snap { jest(&text) } else { Seen::Nothing };
        for (runner, seen) in [
            ("node:test", node),
            ("TAP", tap),
            ("cargo test", cargo),
            ("pytest", pytest),
            ("unittest", unittest),
            ("Jest", jest),
        ] {
            match seen {
                Seen::Nothing => {}
                Seen::Count(n) if found.is_none() && n <= 9_007_199_254_740_991 => {
                    found = Some(TestCount { runner, passed: n })
                }
                _ => return None,
            }
        }
    }
    found
}

/// A known baseline must have a comparable candidate summary, even if the
/// command returned success. Unknown baseline formats retain exit-code checks.
pub fn shortfall(baseline: Option<TestCount>, trial: Option<TestCount>) -> Option<String> {
    let before = baseline?;
    let count = before.passed;
    let format = before.runner;
    match trial {
        Some(after) if after.runner != format => Some(format!(
            "Test summary format changed from {format} to {}. Compare the same test runner.",
            after.runner
        )),
        Some(after) if after.passed >= count => None,
        Some(after) => Some(format!(
            "Fewer passing tests in {format}. The original passed {count} and the candidate passed {}.",
            after.passed
        )),
        None => Some(format!(
            "The original passed {count} tests in {format}. The candidate test summary is missing or unclear."
        )),
    }
}

/// Fast path for trimming trailing whitespace and taking the segment after any last `\r`.
#[inline]
fn clean_line(line: &str) -> &str {
    let trimmed = match line.as_bytes().last() {
        Some(&b) if (0x21..0x80).contains(&b) => line,
        _ => line.trim_end(),
    };
    match trimmed.as_bytes().iter().rposition(|&b| b == b'\r') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// The last [`SCAN_BYTES`] of `text` as clean lines (no escape sequences, no trailing blanks, only
/// what follows the last carriage return), and whether that is the whole stream. A first line
/// that may be cut is dropped.
fn window(text: &str, truncated: bool) -> (String, bool) {
    let mut start = text.len().saturating_sub(SCAN_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let whole = start == 0 && !truncated;
    let tail = if whole { text } else { text[start..].split_once('\n').map_or("", |(_, rest)| rest) };
    let clean = if tail.as_bytes().contains(&0x1b) { ANSI.replace_all(tail, "") } else { Cow::Borrowed(tail) };
    let mut lines = String::with_capacity(clean.len() + 1);
    for line in clean.lines() {
        lines.push_str(clean_line(line));
        lines.push('\n');
    }
    (lines, whole)
}

#[derive(Default)]
struct Markers {
    node_tests: bool,
    node_dur: bool,
    tap: bool,
    cargo_run: bool,
    cargo_res: bool,
    pytest: bool,
    unittest: bool,
    jest_suites: bool,
    jest_snap: bool,
}

/// Single line-start scan checking exact necessary prefixes for all 6 runner formats.
/// Non-summary lines (usually >99% of output) are rejected on byte 0.
fn scan_markers(text: &str) -> Markers {
    let mut m = Markers::default();
    for line in text.lines() {
        let Some(&first) = line.as_bytes().first() else { continue };
        match first {
            b'#' => {
                if !m.node_tests && line.starts_with("# tests ") {
                    m.node_tests = true;
                } else if !m.node_dur && line.starts_with("# duration_ms ") {
                    m.node_dur = true;
                }
            }
            0xe2 if !m.node_tests || !m.node_dur => {
                if line.starts_with("ℹ tests ") {
                    m.node_tests = true;
                } else if line.starts_with("ℹ duration_ms ") {
                    m.node_dur = true;
                }
            }
            b'1' if !m.tap && line.starts_with("1..") => m.tap = true,
            b'r' if !m.cargo_run && line.starts_with("running ") => m.cargo_run = true,
            b't' if !m.cargo_res && line.starts_with("test result: ") => m.cargo_res = true,
            b'R' if !m.unittest && line.starts_with("Ran ") => m.unittest = true,
            b'T' if !m.jest_suites && line.starts_with("Test Suites: ") => m.jest_suites = true,
            b'S' if !m.jest_snap && line.starts_with("Snapshots: ") => m.jest_snap = true,
            b'=' | b'0'..=b'9' | b'n' if !m.pytest => {
                if line.starts_with("no tests ran in ") || (line.contains(" in ") && has_pytest_item_line(line)) {
                    m.pytest = true;
                }
            }
            _ => {}
        }
    }
    m
}

fn has_pytest_item_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    for (pos, _) in line.match_indices(" in ") {
        let mut end = pos;
        while end > 0 && bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            start -= 1;
        }
        if matches!(
            &bytes[start..end],
            b"passed"
                | b"failed"
                | b"skipped"
                | b"deselected"
                | b"xfailed"
                | b"xpassed"
                | b"warning"
                | b"warnings"
                | b"error"
                | b"errors"
                | b"rerun"
                | b"reruns"
                | b"retried"
                | b"ran"
        ) {
            return true;
        }
    }
    false
}

fn num(c: &Captures<'_>, group: usize) -> Option<u64> {
    c.get(group)?.as_str().parse().ok()
}

/// For runners that print one closing summary: exactly one, and a sound one, or it is unsure.
fn single(hits: impl Iterator<Item = Option<u64>>) -> Seen {
    let mut seen = Seen::Nothing;
    for hit in hits {
        seen = match (seen, hit) {
            (Seen::Nothing, Some(n)) => Seen::Count(n),
            _ => Seen::Unsure,
        };
    }
    seen
}

fn node(text: &str) -> Seen {
    single(NODE.captures_iter(text).map(|c| {
        let all = (3..=6).try_fold(num(&c, 2)?, |sum, i| sum.checked_add(num(&c, i)?))?;
        (num(&c, 1)? == all).then_some(num(&c, 2)?)
    }))
}

fn tap(text: &str, whole: bool) -> Seen {
    let (mut plans, mut planned, mut lines, mut passed) = (0_u32, None, 0_u64, 0_u64);
    for c in TAP.captures_iter(text) {
        if c.get(1).is_some() {
            plans += 1;
            planned = num(&c, 1);
        } else {
            lines += 1;
            let directive = c.get(3).is_some_and(|rest| TAP_DIRECTIVE.is_match(rest.as_str()));
            passed += u64::from(c.get(2).is_none() && !directive);
        }
    }
    match plans {
        0 => Seen::Nothing,
        1 if whole && planned == Some(lines) => Seen::Count(passed),
        _ => Seen::Unsure,
    }
}

fn cargo(text: &str, whole: bool, has_running: bool) -> Seen {
    // A sum over every suite is only right when no suite was cut off.
    let (mut running, mut suites, mut total, mut sound) = (None, 0_u32, 0_u64, whole);
    for line in text.lines() {
        let candidate = if has_running {
            line.starts_with("running ") || line.starts_with("test result: ")
        } else {
            line.starts_with("test result: ")
        };
        if !candidate {
            continue;
        }
        let Some(c) = CARGO.captures(line) else { continue };
        if c.get(1).is_some() {
            sound &= running.is_none();
            running = num(&c, 1);
        } else {
            // `running N tests` counts what was not filtered out: passed, failed, ignored, measured.
            let ran = (2..=5).try_fold(0_u64, |sum, i| sum.checked_add(num(&c, i)?));
            sound &= ran.is_some() && running.take() == ran;
            match total.checked_add(num(&c, 2).unwrap_or(0)) {
                Some(sum) => total = sum,
                None => return Seen::Unsure,
            }
            suites += 1;
        }
    }
    if suites == 0 {
        Seen::Nothing
    } else if sound && running.is_none() {
        Seen::Count(total)
    } else {
        Seen::Unsure
    }
}

fn pytest(text: &str) -> Seen {
    single(PYTEST.captures_iter(text).filter_map(|c| {
        let mut results = c[2].split(", ").filter_map(|item| item.strip_suffix(" passed"));
        let first = results.next();
        if results.next().is_some() || c[2].starts_with("no tests ran,") {
            return Some(None);
        }
        match (first, c.get(1)) {
            (Some(n), _) => Some(n.parse().ok()),
            // `=== 2 skipped in 0.1s ===` is pytest's line; a bare `2 warnings in 0.1s` could be anyone's.
            (None, Some(_)) => Some(Some(0)),
            (None, None) => None,
        }
    }))
}

fn unittest(text: &str) -> Seen {
    single(UNITTEST.captures_iter(text).map(|c| {
        let header = c.get(0)?;
        let ran = num(&c, 1)?;
        if (ran == 1) != (&c[2] == "test") {
            return None;
        }
        let status = text[header.end()..].strip_prefix("\n\n")?.lines().next()?;
        // A skip may refer to a class setup or subtest, outside 'Ran N tests'.
        // Only subtract skips when the progress line has one mark per test
        // and agrees with every counter in the closing summary.
        let progress = text[..header.start()].lines().next_back().unwrap_or_default();
        if progress.is_empty() || !progress.bytes().all(|b| matches!(b, b'.' | b's' | b'x')) {
            return (status == "OK" || (ran == 0 && status == "NO TESTS RAN")).then_some(ran);
        }
        if progress.len() as u64 != ran {
            return None;
        }
        let mut details = Vec::new();
        for (marker, kind) in [('s', "skipped"), ('x', "expected failures")] {
            let count = progress.matches(marker).count();
            if count > 0 {
                details.push(format!("{kind}={count}"));
            }
        }
        let expected = if details.is_empty() { "OK".to_string() } else { format!("OK ({})", details.join(", ")) };
        (status == expected).then(|| progress.matches('.').count() as u64)
    }))
}

fn jest(text: &str) -> Seen {
    single(JEST.captures_iter(text).map(|c| {
        let mut sum = 0_u64;
        let mut passed = None;
        for item in c[1].split(", ").filter(|item| !item.is_empty()) {
            let (n, kind) = item.split_once(' ')?;
            let n: u64 = n.parse().ok()?;
            sum = sum.checked_add(n)?;
            if kind == "passed" && passed.replace(n).is_some() {
                return None;
            }
        }
        (Some(sum) == num(&c, 2)).then_some(passed.unwrap_or(0))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passed(streams: [(&str, bool); 2]) -> Option<u64> {
        read(streams).map(|result| result.passed)
    }
    fn out(stdout: &str) -> Option<u64> {
        passed([(stdout, false), ("", false)])
    }

    fn both(stdout: &str, stderr: &str) -> Option<u64> {
        passed([(stdout, false), (stderr, false)])
    }

    fn node_summary(mark: &str, [tests, pass, fail, cancelled, skipped, todo]: [u64; 6]) -> String {
        format!(
            "{mark} tests {tests}\n{mark} suites 1\n{mark} pass {pass}\n{mark} fail {fail}\n\
             {mark} cancelled {cancelled}\n{mark} skipped {skipped}\n{mark} todo {todo}\n{mark} duration_ms 12.5\n"
        )
    }

    const CARGO_OUT: &str = "\
running 3 tests
test a ... ok
test b ... ignored
test c ... ok

test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 4 filtered out; finished in 0.01s

running 1 test
test d ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

    const TAPE_OUT: &str = "\
TAP version 13
# math
ok 1 adds
ok 2 subtracts # SKIP not yet
not ok 3 divides # TODO flaky
ok 4 multiplies
    ok 9 nested is not top level

1..4
# tests 4
# pass  3

# ok
";

    const JEST_ERR: &str = "\
PASS src/a.test.js
Test Suites: 1 skipped, 2 passed, 2 of 3 total
Tests:       2 skipped, 1 todo, 9 passed, 12 total
Snapshots:   0 total
Time:        1.2 s
";

    #[test]
    fn node_spec_counts_only_tests_that_ran_and_passed() {
        let spec = node_summary("ℹ", [10, 7, 0, 0, 2, 1]);
        assert_eq!(out(&format!("✔ adds (0.4ms)\n{spec}")), Some(7));
        // Node 18 prints no `suites` line
        assert_eq!(out(&spec.replace("ℹ suites 1\n", "")), Some(7));
        // colours and Windows line endings
        let coloured: String = spec.lines().map(|l| format!("\x1b[34m{l}\x1b[39m\r\n")).collect();
        assert_eq!(out(&coloured), Some(7));
    }

    #[test]
    fn node_tap_uses_its_own_block_not_the_top_level_plan() {
        let body = "TAP version 13\n# Subtest: math\n    # Subtest: adds\n    ok 1 - adds\n    \
                    # Subtest: subtracts\n    ok 2 - subtracts\n    # Subtest: divides\n    \
                    ok 3 - divides # SKIP\n    1..3\nok 1 - math\n1..1\n";
        assert_eq!(out(&format!("{body}{}", node_summary("#", [3, 2, 0, 0, 1, 0]))), Some(2));
    }

    #[test]
    fn node_blocks_that_do_not_add_up_repeat_or_are_quoted_are_not_trusted() {
        assert_eq!(out(&node_summary("ℹ", [10, 9, 0, 0, 2, 1])), None);
        let twice = node_summary("ℹ", [3, 3, 0, 0, 0, 0]).repeat(2);
        assert_eq!(out(&twice), None);
        let quoted: String = node_summary("ℹ", [3, 3, 0, 0, 0, 0]).lines().map(|l| format!("  {l}\n")).collect();
        assert_eq!(out(&quoted), None);
        let cut = node_summary("ℹ", [3, 3, 0, 0, 0, 0]).replace("ℹ todo 0\n", "");
        assert_eq!(out(&cut), None);
    }

    #[test]
    fn plain_tap_counts_top_level_ok_lines_without_directives_when_the_plan_matches() {
        assert_eq!(out(TAPE_OUT), Some(2));
        // one result line missing: the plan no longer matches
        assert_eq!(out(&TAPE_OUT.replace("ok 4 multiplies\n", "")), None);
        // two plans
        assert_eq!(out(&format!("{TAPE_OUT}1..4\n")), None);
        // the start was dropped: lines may be missing
        assert_eq!(passed([(TAPE_OUT, true), ("", false)]), None);
        // everything skipped by the plan itself
        assert_eq!(out("1..0 # SKIP no database\n"), Some(0));
    }

    #[test]
    fn cargo_sums_every_suite_and_leaves_out_ignored_and_filtered() {
        assert_eq!(out(CARGO_OUT), Some(3));
        // cargo's own progress on standard error does not disturb it
        assert_eq!(both(CARGO_OUT, "   Compiling demo v0.1.0\n     Running unittests src/lib.rs\n"), Some(3));
    }

    #[test]
    fn cargo_is_not_trusted_when_cut_unpaired_or_inconsistent() {
        assert_eq!(passed([(CARGO_OUT, true), ("", false)]), None);
        assert_eq!(out(&format!("{}\n{CARGO_OUT}", "x".repeat(SCAN_BYTES))), None);
        let result = "test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(out(result), None);
        assert_eq!(out(&format!("running 9 tests\n{result}")), Some(9));
        assert_eq!(out(&format!("running 8 tests\n{result}")), None);
        assert_eq!(out(&format!("running 9 tests\nrunning 9 tests\n{result}")), None);
        assert_eq!(out(&format!("running 9 tests\n{result}running 2 tests\n")), None);
        // a summary split over the two streams is never stitched together
        assert_eq!(both(result, "running 9 tests\n"), None);
    }

    #[test]
    fn pytest_reads_the_closing_line_in_every_shape() {
        let full = "\x1b[32m======== \x1b[1m12 passed\x1b[0m\x1b[32m, 3 skipped, 2 deselected, 1 xfailed, \
                    1 xpassed, 4 warnings in 61.50s (0:01:01) ========\x1b[0m\n";
        assert_eq!(out(full), Some(12));
        assert_eq!(out("..s.\n3 passed, 1 skipped in 0.12s\n"), Some(3));
        assert_eq!(out("=== 2 passed in 0.12 seconds ===\n"), Some(2));
        assert_eq!(out("\x1b]8;;file:///r\x07=== 5 passed in 0.10s ===\x1b]8;;\x07\n"), Some(5));
        assert_eq!(out("collecting ...\r3 passed in 0.10s\n"), Some(3));
        assert_eq!(out("======== no tests ran in 0.01s ========\n"), Some(0));
        assert_eq!(out("=== 2 xpassed, 1 skipped in 0.10s ===\n"), Some(0));
    }

    #[test]
    fn pytest_is_not_trusted_when_repeated_and_not_seen_in_look_alikes() {
        assert_eq!(out("=== 3 passed in 0.10s ===\n=== 3 passed in 0.10s ===\n"), None);
        assert_eq!(out("=== 99999999999999999999999 passed in 0.10s ===\n"), None);
        for line in ["5 requests in 0.3s", "2 warnings in 0.50s", "> 3 passed in 0.10s", "All 3 passed in 0.10s"] {
            assert_eq!(out(&format!("{line}\n")), None, "{line}");
            // and such a line does not spoil a real summary of another runner
            assert_eq!(both(&format!("{line}\n"), JEST_ERR), Some(9), "{line}");
        }
    }

    #[test]
    fn pytest_plugin_outcomes_do_not_hide_the_passed_count() {
        // Retry counters can accompany successful tests. Only count reported passes.
        assert_eq!(out("========== 5 passed, 1 retried in 0.42s ==========\n"), Some(5));
        assert_eq!(out("5 passed, 1 retried, 2 warnings in 0.42s\n"), Some(5));
        // A retry is never a separate pass.
        assert_eq!(out("=== 4 retried, 1 skipped in 0.42s ===\n"), Some(0));
        assert_eq!(out("=== 4 requests in 0.3s ===\n"), None);
        assert_eq!(out("5 passed, 2 reruns in 0.42s\n"), Some(5));
        assert_eq!(out("5 requests, 2 retried in 0.3s\n"), None);
        assert_eq!(both("5 requests, 2 retried in 0.3s\n", JEST_ERR), Some(9));
        // two-word categories stay unsupported, so the baseline stays unknown
        assert_eq!(out("=== 1 passed, 3 subtests passed in 0.01s ===\n"), None);
        let before = read([("=== 5 passed in 0.31s ===\n", false), ("", false)]);
        let after = read([("=== 5 passed, 1 retried in 0.42s ===\n", false), ("", false)]);
        assert_eq!(shortfall(before, after), None);
    }

    #[test]
    fn jest_needs_its_three_lines_and_numbers_that_add_up() {
        assert_eq!(both("", JEST_ERR), Some(9));
        assert_eq!(both("", &JEST_ERR.replace("12 total", "13 total")), None);
        assert_eq!(both("", &JEST_ERR.replace("Snapshots:   0 total\n", "")), None);
        assert_eq!(both("", "Tests:       9 passed, 9 total\n"), None);
        assert_eq!(both("", &JEST_ERR.repeat(2)), None);
    }

    fn unittest_run(progress: &str, count: &str, status: &str) -> String {
        format!("{progress}\n{}\nRan {count} in 0.012s\n\n{status}\n", "-".repeat(70))
    }

    #[test]
    fn unittest_skips_are_not_passes_even_if_the_command_exits_successfully() {
        // Pygments 2.19.1, python -m unittest test_graphql, before and after skipping test_float.
        let all = unittest_run("....................", "20 tests", "OK");
        let fewer = unittest_run("...............s....", "20 tests", "OK (skipped=1)");
        let stderr = |s: &str| read([("", false), (s, false)]);
        assert_eq!(stderr(&all), Some(TestCount { runner: "unittest", passed: 20 }));
        assert_eq!(stderr(&fewer), Some(TestCount { runner: "unittest", passed: 19 }));
        assert!(shortfall(stderr(&all), stderr(&fewer)).is_some());
        let mixed = unittest_run("xs.", "3 tests", "OK (skipped=1, expected failures=1)");
        assert_eq!(out(&mixed.replace('\n', "\r\n")), Some(1));
        assert_eq!(out(&unittest_run("x", "1 test", "OK (expected failures=1)")), Some(0));
        assert_eq!(out(&unittest_run(".", "1 test", "\x1b[32mOK\x1b[0m")), Some(1));
        assert_eq!(out(&unittest_run("", "0 tests", "NO TESTS RAN")), Some(0));
        assert_eq!(out(&unittest_run("", "3 tests", "OK")), Some(3));
    }

    #[test]
    fn unittest_rejects_mixed_incomplete_or_inconsistent_summaries() {
        let all = unittest_run("..", "2 tests", "OK");
        assert_eq!(out(&all.repeat(2)), None);
        assert_eq!(both(&all, JEST_ERR), None);
        assert_eq!(out("Ran 2 tests in 0.012s\n\nOK\n"), None);
        assert_eq!(out(&all.replace("OK", "")), None);
        assert_eq!(out(&all.replace("OK", "FAILED (failures=1)")), None);
        assert_eq!(out(&all.replace("OK", "OK (skipped=1)")), None);
        assert_eq!(out(&unittest_run(".s", "2 tests", "OK")), None);
        assert_eq!(out(&unittest_run("s.", "2 tests", "OK (skipped=2)")), None);
        // A skip may belong to a whole class or a subtest, outside the count of tests run.
        assert_eq!(out(&unittest_run("s..", "2 tests", "OK (skipped=1)")), None);
        assert_eq!(out(&unittest_run("", "2 tests", "OK (skipped=1)")), None);
        assert_eq!(out(&unittest_run("", "999999999999999999999 tests", "OK")), None);
        assert_eq!(out(&unittest_run("", "2 tests", "NO TESTS RAN")), None);
    }

    #[test]
    fn logged_lines_that_only_look_like_results_give_no_count() {
        let noise = "pass 5\n12 passed\n# pass 3\nℹ pass 9\ntests 3\ntest result: ok\nok\nok 1 fine\n\
                     not ok\n5 passed, 5 total\nTests: 5 passed, 5 total\nrunning 4 tests\n    ℹ tests 1\n\
                     test result: ok. 5 passed\nokay then\n";
        assert_eq!(both(noise, noise), None);
        // the same noise does not hide or spoil one real summary
        assert_eq!(out(&format!("{noise}=== 3 passed in 0.10s ===\n")), Some(3));
        assert_eq!(both(noise, JEST_ERR), Some(9));
        assert_eq!(both("", ""), None);
    }

    #[test]
    fn two_runners_or_two_streams_with_a_summary_are_never_trusted() {
        let pytest = "=== 3 passed in 0.10s ===\n";
        assert_eq!(both(pytest, JEST_ERR), None);
        assert_eq!(both(pytest, pytest), None);
        assert_eq!(out(&format!("{CARGO_OUT}{pytest}")), None);
        assert_eq!(out(&format!("{TAPE_OUT}{pytest}")), None);
        // an untrusted summary of one runner spoils a clean one of another
        assert_eq!(out(&format!("{pytest}1..7\n")), None);
        assert_eq!(out(&format!("{pytest}{}", node_summary("#", [9, 1, 0, 0, 0, 0]))), None);
    }

    #[test]
    fn only_the_end_of_a_long_stream_is_read() {
        // two-byte characters: the cut lands inside one and must move to a boundary
        let long = format!("{}\n=== 4 passed in 0.10s ===\n", "é".repeat(SCAN_BYTES));
        assert_eq!(out(&long), Some(4));
        // a summary before the window is not seen at all
        let early = format!("=== 4 passed in 0.10s ===\n{}\n", "x".repeat(SCAN_BYTES));
        assert_eq!(out(&early), None);
        // a first line that may be cut is not read as a summary
        assert_eq!(passed([("=== 4 passed in 0.10s ===\n", true), ("", false)]), None);
        assert_eq!(passed([("cut\n=== 4 passed in 0.10s ===\n", true), ("", false)]), Some(4));
    }

    #[test]
    fn malformed_counts_are_unusable() {
        assert_eq!(out("=== 1 passed, 1 passed in 1.0s ===\n"), None);
        assert_eq!(out("2 passed in ..s\n"), None);
        assert_eq!(out("9007199254740992 passed in 0.1s\n"), None);
        assert_eq!(out(&JEST_ERR.replace("2 skipped", "2 passed")), None);
        assert_eq!(
            out(
                "running 18446744073709551615 tests\ntest result: ok. 18446744073709551615 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\nrunning 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
            ),
            None
        );
    }

    #[test]
    fn a_different_reporter_cannot_substitute_for_the_original() {
        let baseline = read([("3 passed in 0.1s", false), ("", false)]);
        let other = read([(CARGO_OUT, false), ("", false)]);
        assert!(shortfall(baseline, other).is_some());
        assert_eq!(shortfall(other, other), None);
    }

    #[test]
    fn the_gate_fails_closed_only_when_the_baseline_count_is_known() {
        let shortfall = |a: Option<u64>, b: Option<u64>| {
            let count = |passed| TestCount { runner: "node:test", passed };
            super::shortfall(a.map(count), b.map(count))
        };
        assert_eq!(shortfall(None, None), None);
        assert_eq!(shortfall(None, Some(0)), None);
        assert_eq!(shortfall(Some(12), Some(12)), None);
        assert_eq!(shortfall(Some(12), Some(40)), None);
        assert_eq!(shortfall(Some(0), Some(0)), None);
        let dropped = shortfall(Some(12), Some(9)).unwrap_or_default();
        assert!(dropped.contains("12") && dropped.contains('9'), "{dropped}");
        assert!(shortfall(Some(12), None).is_some_and(|s| s.contains("missing or unclear")));
        assert!(shortfall(Some(0), None).is_some());
    }

    #[test]
    fn window_skips_ansi_on_plain_text_and_strips_csi_osc_and_cr() {
        let raw = "\x1b[32mhello\x1b[0m \x1b]8;;https://example.com\x07link\x1b]0;é\x1b\\  \r\n\
                   progress 10%\rprogress 50%\rprogress 100%   \n\
                   trailing\u{00a0}\n";
        let (clean, whole) = window(raw, false);
        assert!(whole);
        assert_eq!(clean, "hello link\nprogress 100%\ntrailing\n");
        let (plain_clean, plain_whole) = window("line one\r\nline two   \n", false);
        assert!(plain_whole);
        assert_eq!(plain_clean, "line one\nline two\n");
    }
}
