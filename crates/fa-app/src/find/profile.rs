//! Fits a function profile from another language's profiler, or from the person's own, into the scan: only
//! functions of the project, the costly ones first, each with the slow pattern it holds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::Path;

use anyhow::Result;

use crate::find::cause::costly;
use crate::find::scan::{Hot, Issue, Level, Location, Pattern, Scan, Symbol};
use crate::{
    find::{kinds, languages},
    git, paths, words,
};

/// The project's source files in a copy: what Git has, without tests, settings and installed code.
pub fn sources(base: &Path) -> Result<Vec<String>> {
    let files = git::run(base, &["ls-files", "-z"])?;
    Ok(files.split('\0').filter(|file| !file.is_empty() && !languages::is_protected(file)).map(String::from).collect())
}

fn is_text(base: &Path, file: &str) -> bool {
    let start = || -> Result<Vec<u8>> {
        let mut start = Vec::new();
        std::fs::File::open(paths::safe(base, file)?)?.take(8192).read_to_end(&mut start)?;
        Ok(start)
    };
    start().is_ok_and(|start| !start.contains(&0))
}

fn plain(file: &str) -> String {
    let file = file.replace('\\', "/");
    file.strip_prefix("./").map(String::from).unwrap_or(file)
}

/// Python lets go of a line only at the next call or jump, so a sample taken during `v not in seen` shows the
/// line after it, `seen.append(v)`. Gives that time back to the slow line, where the line after it only
/// touches a container.
///
/// V8 puts the time of a built-in it compiled into a loop, like `seen.includes(v)`, at the head of that loop.
fn settle(scan: &mut Scan) {
    for hot in &mut scan.hot {
        let script = languages::of(&hot.symbol.file).is_some_and(|l| matches!(l.id, "javascript" | "typescript"));
        let (Some(lines), Some(facts)) = (&mut hot.lines, scan.links.get(&hot.symbol.id())) else { continue };
        let all: f64 = lines.iter().map(|(_, share)| share).sum();
        for pattern in facts.patterns.iter().filter(|p| script && crate::find::kinds::on_its_line(&p.kind)) {
            let at = pattern.line;
            if lines.iter().all(|(line, _)| *line != at)
                && let Some(head) =
                    lines.iter_mut().find(|(line, share)| (*line + 1..=*line + 3).contains(&at) && *share >= all * 0.8)
            {
                head.0 = at;
            }
        }
    }
    const LIGHT: &[&str] =
        &["append", "add", "extend", "pop", "get", "setdefault", "discard", "remove", "insert", "len"];
    for hot in scan.hot.iter_mut().filter(|hot| hot.symbol.file.ends_with(".py")) {
        let (Some(lines), Some(facts)) = (&mut hot.lines, scan.links.get(&hot.symbol.id())) else { continue };
        let light = |line: u32| {
            let mut calls = facts.sites.iter().filter(|site| site.line == line).peekable();
            calls.peek().is_some()
                && calls.all(|site| LIGHT.contains(&site.name.rsplit('.').next().unwrap_or(&site.name)))
        };
        for pattern in facts.patterns.iter().filter(|p| p.kind == "linear-search-in-loop") {
            let mut spent = 0.0;
            // The next lines of the loop body, as long as they do nothing else.
            for next in (pattern.line + 1..=pattern.line + 3).take_while(|line| light(*line)) {
                lines.retain(|(line, share)| {
                    let theirs = *line == next;
                    spent += if theirs { *share } else { 0.0 };
                    !theirs
                });
            }
            match lines.iter_mut().find(|(line, _)| *line == pattern.line) {
                Some(row) => row.1 += spent,
                None if spent > 0.0 => lines.push((pattern.line, spent)),
                None => {}
            }
        }
        lines.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
}

/// `scenario` is a file of ours that describes the workload, so it is not a source of the project.
pub fn integrate(scan: &mut Scan, base: &Path, scenario: Option<&str>) -> Result<()> {
    if scan.level == Level::Replay {
        settle(scan);
        return Ok(());
    }
    for note in &mut scan.notes {
        if let Some(why) = note.strip_prefix("Using whole-workload evidence. ") {
            *note = format!("No function was timed: {why}");
        }
    }
    let files = sources(base)?;
    let named: HashSet<String> = scan.profile_argv.iter().map(|word| plain(word)).collect();
    let scenario = scenario.map(plain);
    let mut seen = BTreeSet::new();
    scan.files = 0;
    for file in &files {
        let known = languages::of(file);
        let is_source = if named.contains(file) { is_text(base, file) } else { known.is_some() };
        if is_source && scenario.as_deref() != Some(file) {
            scan.files += 1;
            seen.extend(known.map(|language| language.id.to_string()));
        }
    }

    let files: HashSet<&str> = files.iter().map(String::as_str).collect();
    let mut texts: HashMap<String, bool> = HashMap::new();
    let mut rows: Vec<(Hot, bool, Vec<Pattern>)> = Vec::new();
    for row in std::mem::take(&mut scan.functions) {
        let path = Path::new(&row.file);
        let file = plain(&path.strip_prefix(base).unwrap_or(path).to_string_lossy());
        let known = !row.name.is_empty() && files.contains(file.as_str());
        if !known || !*texts.entry(file.clone()).or_insert_with(|| is_text(base, &file)) {
            continue;
        }
        let share = row.share.unwrap_or(if scan.seconds > 0.0 { row.own / scan.seconds } else { 0.0 });
        seen.extend(languages::of(&file).map(|language| language.id.to_string()));
        let hot = Hot {
            symbol: Symbol { file, name: row.name, line: row.line.unwrap_or(1) },
            own: row.own,
            total: row.total.unwrap_or(row.own),
            share: share.clamp(0.0, 1.0),
            lines: row.lines.filter(|lines| !lines.is_empty()),
            calls: row.calls,
            pure: row.portable,
            known: true,
            ..Hot::default()
        };
        rows.push((hot, row.spans, row.smells));
    }
    scan.languages = seen.into_iter().collect();
    if rows.is_empty() {
        // Nothing was timed below the command, so no file is named: that would be a guess.
        scan.level = Level::Workload;
        scan.hot.clear();
        return Ok(());
    }
    rows.sort_by(|a, b| b.0.own.total_cmp(&a.0.own));
    scan.level = Level::Profile;
    scan.probes = 1;
    scan.symbols = rows.len() as u64;
    // Functions with little time of their own follow when the work below them is spread over many.
    let mut at = 0;
    rows.retain(|(_, spans, _)| {
        at += 1;
        at <= 40 || *spans
    });
    // The worker names waiting from its own timings: those functions are not costs of computing as well.
    let waits =
        |symbol: &Symbol| scan.issues.iter().any(|issue| issue.targets.iter().any(|target| target.same(symbol)));
    let busy = rows.iter().filter(|(h, ..)| h.share >= 0.02 && !waits(&h.symbol)).take(8);
    let issues: Vec<Issue> = busy.map(|(h, _, patterns)| issue(h, patterns)).collect();
    scan.issues.extend(issues);
    scan.issues.sort_by(|a, b| b.share.total_cmp(&a.share));
    scan.hot = rows.into_iter().map(|(hot, ..)| hot).collect();
    Ok(())
}

/// A slow pattern in a measured function names the cost and points at its line.
fn issue(h: &Hot, patterns: &[Pattern]) -> Issue {
    let structural: Vec<Pattern> = patterns.iter().filter(|p| kinds::is_structural(&p.kind)).cloned().collect();
    let found = costly(h, &structural);
    let kind = found.first().map_or("hot-compute", |pattern| pattern.kind.as_str());
    Issue {
        id: format!("cpu:{}", h.symbol.id()),
        kind: kind.into(),
        title: format!("{} · {} measured self time", h.symbol.name, words::percent_1(h.share)),
        targets: vec![h.symbol.clone()],
        share: h.share,
        locations: found
            .iter()
            .map(|pattern| Location {
                file: h.symbol.file.clone(),
                line: pattern.line,
                end_line: pattern.line,
                note: format!("{}: {}", words::plain(&pattern.kind), pattern.detail),
            })
            .collect(),
        ..Issue::default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::find::scan::Row;

    #[test]
    fn rows_of_a_profiler_become_functions_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::write(base.join("app.go"), "package main\n").unwrap();
        std::fs::write(base.join("blob.go"), "a\0b").unwrap();
        git::run(base, &["init", "-q"]).unwrap();
        git::run(base, &["add", "."]).unwrap();
        let row =
            |file: &str, name: &str, own: f64| Row { file: file.into(), name: name.into(), own, ..Row::default() };
        let mut slow = row(&base.join("app.go").to_string_lossy(), "slow", 0.6);
        slow.smells = vec![Pattern { kind: "nested-loop".into(), line: 7, detail: "two loops".into() }];
        let wait = Symbol { file: "app.go".into(), name: "wait".into(), line: 1 };
        let mut scan = Scan {
            level: Level::Workload,
            seconds: 1.0,
            notes: vec!["Using whole-workload evidence. no profiler".into()],
            functions: vec![
                row("./app.go", "wait", 0.3),
                slow,
                row("lib/x.go", "gone", 0.1),
                row("blob.go", "bin", 0.1),
            ],
            issues: vec![Issue { kind: "idle-wait".into(), share: 0.3, targets: vec![wait], ..Issue::default() }],
            ..Scan::default()
        };
        integrate(&mut scan, base, None).unwrap();
        assert_eq!(scan.level, Level::Profile);
        assert_eq!(scan.hot.iter().map(|h| h.symbol.id()).collect::<Vec<_>>(), ["app.go::slow", "app.go::wait"]);
        assert_eq!(scan.issues.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(), ["nested-loop", "idle-wait"]);
        assert_eq!(scan.issues[0].locations[0].line, 7);
        assert_eq!((scan.languages, scan.files), (vec!["go".to_string()], 2));
        assert_eq!(scan.notes, ["No function was timed: no profiler"]);
    }

    #[test]
    fn a_built_in_gets_back_the_time_at_the_head_of_its_loop() {
        let lines = |file: &str, seen: Vec<(u32, f64)>| {
            let pattern = Pattern { kind: "linear-search-in-loop".into(), line: 7, ..Pattern::default() };
            let facts = crate::find::scan::Facts { patterns: vec![pattern], ..Default::default() };
            let symbol = Symbol { file: file.into(), name: "unique".into(), line: 4 };
            let hot = Hot { symbol: symbol.clone(), lines: Some(seen), ..Hot::default() };
            let mut scan = Scan { hot: vec![hot], links: HashMap::from([(symbol.id(), facts)]), ..Scan::default() };
            settle(&mut scan);
            scan.hot[0].lines.clone().unwrap()
        };
        assert_eq!(lines("a.mjs", vec![(6, 0.4)]), [(7, 0.4)]);
        // other work, a line too far up, another language
        assert_eq!(lines("a.ts", vec![(6, 0.4), (9, 0.3)]), [(6, 0.4), (9, 0.3)]);
        assert_eq!(lines("a.ts", vec![(3, 0.4)]), [(3, 0.4)]);
        assert_eq!(lines("a.go", vec![(6, 0.4)]), [(6, 0.4)]);
    }

    #[test]
    fn a_slow_search_gets_back_the_time_of_the_line_after_it() {
        let scan = |call: &str| {
            let site = crate::find::scan::Site { name: call.into(), line: 7, ..Default::default() };
            let pattern = Pattern { kind: "linear-search-in-loop".into(), line: 6, ..Pattern::default() };
            let facts = crate::find::scan::Facts { patterns: vec![pattern], sites: vec![site], ..Default::default() };
            let symbol = Symbol { file: "a.py".into(), name: "dedupe".into(), line: 2 };
            let hot = Hot { symbol: symbol.clone(), lines: Some(vec![(7, 0.4), (5, 0.1)]), ..Hot::default() };
            let mut scan = Scan { hot: vec![hot], links: HashMap::from([(symbol.id(), facts)]), ..Scan::default() };
            settle(&mut scan);
            scan.hot[0].lines.clone()
        };
        assert_eq!(scan("seen.append"), Some(vec![(6, 0.4), (5, 0.1)]));
        assert_eq!(scan("hashlib.sha256"), Some(vec![(7, 0.4), (5, 0.1)]));
    }
}
