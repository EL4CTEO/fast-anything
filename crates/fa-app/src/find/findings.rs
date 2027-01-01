//! The list `find` prints: one row for each thing that costs time, the most expensive first.

use serde::Serialize;

use crate::find::cause::{self, HotLine, by_cost, cause, hot_lines, mostly_in, share_of, takes};
use crate::find::kinds::{self, Type};
use crate::find::scan::{Hot, Issue, Level, Scan, Symbol};
use crate::words::percent;

/// Below this part of the run a problem is counted, not listed.
const SMALL: f64 = 0.02;
const MOST: usize = 12;
/// The best possible gain is not told beyond this: there a few milliseconds of noise change it a lot.
pub const MOST_GAIN: f64 = 10.0;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Place {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl Place {
    fn of(symbol: &Symbol) -> Place {
        Place { file: symbol.file.clone(), function: Some(symbol.name.clone()), line: Some(symbol.line) }
    }

    pub fn is(&self, symbol: &Symbol) -> bool {
        self.file == symbol.file && self.function.as_deref() == Some(&symbol.name)
    }
}

/// How sure the cause is. The cost is always measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Certainty {
    /// Counted during the run.
    Measured,
    /// Read from the code.
    Likely,
    /// Only the place is known.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Note {
    pub file: String,
    pub line: u32,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Its place in the list, 1 for the most expensive.
    pub number: usize,
    pub kind: String,
    #[serde(rename = "type")]
    pub family: Type,
    /// The kind in words.
    pub label: String,
    pub title: String,
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    pub share: f64,
    pub seconds: f64,
    /// The most the whole run could speed up if this cost nothing. 10 means 10 or more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_to: Option<f64>,
    pub certainty: Certainty,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<HotLine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<Note>,
    pub evidence: Vec<String>,
    #[serde(rename = "try")]
    pub attempt: String,
    /// What must stay the same.
    pub keep: String,
}

/// A question for the person, never a plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Port {
    pub function: String,
    pub file: String,
    pub share: f64,
    pub from: &'static str,
    pub question: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Part {
    pub kind: String,
    pub title: &'static str,
    pub share: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Findings {
    pub summary: String,
    pub findings: Vec<Finding>,
    /// Problems left out of the list because each costs too little.
    pub smaller: usize,
    /// Where all of the run went.
    pub account: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<Port>,
    pub notes: Vec<String>,
}

fn draft(kind: &str, title: String, share: f64, certainty: Certainty) -> Finding {
    let (attempt, keep) = kinds::advice(kind)
        .unwrap_or(("Reduce the work done here, or do it fewer times.", "Compare the results on the same inputs."));
    Finding {
        number: 0,
        kind: kind.into(),
        family: kinds::type_of(kind),
        label: kinds::name(kind),
        title,
        place: None,
        share,
        seconds: 0.0,
        up_to: None,
        certainty,
        lines: Vec::new(),
        places: Vec::new(),
        evidence: Vec::new(),
        attempt: attempt.into(),
        keep: keep.into(),
    }
}

fn from_issue(scan: &Scan, issue: &Issue) -> Finding {
    let target = issue.targets.first();
    let spot = issue.locations.first();
    let measured = match issue.certainty.as_deref() {
        Some(said) => said == "measured",
        None => kinds::is_counted(&issue.kind),
    };
    // Native profilers write the function, its share and the pattern in one line.
    let title = match target {
        Some(target) if issue.title.contains(" · ") => takes(target.subject(), issue.share),
        _ => issue.title.clone(),
    };
    let mut row =
        draft(&issue.kind, title, issue.share, if measured { Certainty::Measured } else { Certainty::Likely });
    row.place = match (target, spot) {
        (Some(target), spot) => {
            let line = spot.filter(|spot| spot.file == target.file).map_or(target.line, |spot| spot.line);
            Some(Place { line: Some(line), ..Place::of(target) })
        }
        (None, Some(spot)) => Some(Place { file: spot.file.clone(), function: None, line: Some(spot.line) }),
        (None, None) => None,
    };
    if let Some(hot) = target.and_then(|target| scan.hot.iter().find(|h| h.symbol.same(target))) {
        row.lines = hot_lines(scan, hot);
    }
    row.places = issue
        .locations
        .iter()
        .take(6)
        .map(|at| Note { file: at.file.clone(), line: at.line, note: at.note.clone() })
        .collect();
    // Causes that were merged repeat each other's rows, with their kind in front.
    let mut said: Vec<&str> = vec![
        "share of the run",
        "also explained by",
        "the same time also shows in",
        "time in this code",
        "time in its own lines",
        "of it computing",
    ];
    for seen in &issue.evidence {
        let label = match seen.label.split_once(": ") {
            Some((kind, rest)) if kind.chars().all(|c| c.is_ascii_lowercase() || c == '-') => rest,
            _ => &seen.label,
        };
        if !said.contains(&label) {
            said.push(label);
            row.evidence.push(format!("{label}: {}", seen.value));
        }
    }
    row
}

pub fn from_function(scan: &Scan, h: &Hot) -> Finding {
    let found = cause(scan, h);
    let counted = matches!(found.kind.as_str(), "disk" | "network" | "query" | "process")
        && scan.facts(h).is_some_and(|facts| !facts.io.is_empty());
    let certainty = match found.kind.as_str() {
        "hot-compute" => Certainty::Unknown,
        _ if counted => Certainty::Measured,
        _ => Certainty::Likely,
    };
    let mut row = draft(&found.kind, takes(h.symbol.subject(), found.share), found.share, certainty);
    let line = found.lines.first().map_or(h.symbol.line, |first| first.line);
    row.place = Some(Place { line: Some(line), ..Place::of(&h.symbol) });
    row.lines = found.lines;
    row.evidence = found.evidence;
    row.attempt = found.attempt;
    row.keep = found.keep;
    row
}

/// Whether the busiest line asks an installed or built-in module, whose work is often compiled already.
fn in_module(scan: &Scan, h: &Hot) -> bool {
    let Some(facts) = scan.facts(h) else { return false };
    let Some(&(line, share)) = h.lines.as_deref().and_then(<[_]>::first) else { return false };
    let module = |name: &str| {
        facts.imports.iter().any(|import| import.file.is_none() && import.module.split('.').next() == Some(name))
    };
    share >= h.share * 0.5
        && facts.sites.iter().any(|site| {
            site.line == line
                && site.target.is_none()
                && site.name.split_once('.').is_some_and(|(name, _)| module(name))
        })
}

/// Another language helps only where the time is computing in one function: it does not shorten a wait, and a
/// better algorithm comes first. Time inside a built-in or a library is compiled code already.
fn port(scan: &Scan, top: Option<&Finding>) -> Option<Port> {
    let top = top.filter(|top| scan.level != Level::Workload && top.kind == "hot-compute")?;
    let place = top.place.as_ref()?;
    let h = by_cost(scan).into_iter().find(|h| place.is(&h.symbol))?;
    let language = crate::find::languages::of(&h.symbol.file)?;
    let interpreted = matches!(language.id, "python" | "javascript" | "typescript" | "ruby" | "php" | "r" | "lua");
    let share = cause::charged_share(scan, h);
    let compute = interpreted
        && share >= 0.5
        && !h.waits.as_ref().is_some_and(|waits| !waits.is_empty())
        && !scan.facts(h).is_some_and(|facts| !facts.io.is_empty())
        && mostly_in(scan, h).is_none()
        && !in_module(scan, h);
    let (from, name) = (language.name, &h.symbol.name);
    compute.then(|| Port {
        function: name.clone(),
        file: h.symbol.file.clone(),
        share,
        from,
        question: format!("Keep it in {from}, or prepare a port to Rust? {}.", takes(name, share)),
    })
}

/// The parts of the run in words. Parts too small to act on are left out.
pub fn account(scan: &Scan) -> Vec<Part> {
    let row = |part: &crate::find::scan::Part| {
        let title = kinds::part(&part.kind).filter(|_| part.share >= SMALL)?;
        Some(Part { kind: part.kind.clone(), title, share: part.share })
    };
    scan.account.iter().filter_map(row).collect()
}

/// The repeated work or wait that this function does its part of, when nothing else calls it.
fn asked_by<'a>(scan: &Scan, h: &Hot, rows: &'a mut [Finding]) -> Option<&'a mut Finding> {
    let [caller] = scan.facts(h)?.callers.as_slice() else { return None };
    rows.iter_mut().find(|row| {
        matches!(row.family, Type::Repeat | Type::Wait | Type::Lock)
            && row.place.as_ref().is_some_and(|place| place.is(&caller.symbol))
    })
}

pub fn findings(scan: &Scan) -> Findings {
    let mut rows: Vec<Finding> = Vec::new();
    // A specific cause says more than "this function is slow", so it takes that function's place.
    let mut covered: Vec<(Symbol, f64)> = Vec::new();
    let is_covered = |covered: &[(Symbol, f64)], symbol: &Symbol, share: f64| {
        covered.iter().any(|(known, part)| known.same(symbol) && *part >= share * 0.5)
    };
    for issue in &scan.issues {
        // Counts taken while the output changed are not evidence.
        let void = issue.kind == "repeated-call" && scan.output_changed();
        if issue.kind == "hot-compute" || issue.share <= 0.0 || void {
            continue;
        }
        rows.push(from_issue(scan, issue));
        covered.extend(issue.targets.iter().map(|target| (target.clone(), issue.share)));
    }
    for child in &scan.child_processes {
        let share = if scan.seconds > 0.0 { (child.seconds / scan.seconds).min(1.0) } else { 0.0 };
        if child.site.as_ref().is_some_and(|site| is_covered(&covered, site, share)) {
            continue;
        }
        let mut row = draft("process", format!("Waits for the program {}", child.command), share, Certainty::Measured);
        let runs = if child.count == 1 { "run" } else { "runs" };
        row.evidence.push(format!("{} {runs}, {:.2} s in all", child.count, child.seconds));
        row.place = child.site.as_ref().map(|site| Place { line: child.line.or(Some(site.line)), ..Place::of(site) });
        row.lines = row
            .place
            .as_ref()
            .and_then(|at| at.line)
            .map(|line| HotLine { line, share, ..HotLine::default() })
            .into_iter()
            .collect();
        covered.extend(child.site.iter().map(|site| (site.clone(), share)));
        rows.push(row);
    }
    let functions = if scan.level == Level::Workload { Vec::new() } else { by_cost(scan) };
    for h in functions {
        let share = share_of(scan, h);
        if share <= 0.0 || is_covered(&covered, &h.symbol, share) {
            continue;
        }
        covered.push((h.symbol.clone(), share));
        let row = from_function(scan, h);
        // The same cause in the same function is one problem, with the larger cost.
        let twin =
            |old: &&mut Finding| old.kind == row.kind && old.place.as_ref().is_some_and(|place| place.is(&h.symbol));
        if let Some(old) = rows.iter_mut().find(twin) {
            *old = Finding { certainty: old.certainty, ..row };
            continue;
        }
        // A loop that asks one thing at a time was found where it calls this function.
        if row.certainty == Certainty::Unknown
            && let Some(caller) = asked_by(scan, h, &mut rows)
        {
            caller.share = caller.share.max(share.min(1.0));
            continue;
        }
        rows.push(row);
    }
    for library in scan.libraries.iter().filter(|row| row.share >= 0.05).take(3) {
        if library.callers.is_empty() {
            let title = takes(&format!("The library {}", library.name), library.share);
            rows.push(draft("library", title, library.share, Certainty::Measured));
        }
    }
    // Code outside any function, where a script does much of its work.
    for (file, share) in scan.account.iter().flat_map(|part| &part.files).filter(|(_, share)| *share >= 0.1) {
        // A cause that was found there says more than where it is.
        let top = |known: &Symbol| known.file == *file && matches!(known.name.as_str(), "(module)" | "<module>");
        if covered.iter().any(|(known, part)| top(known) && *part >= share * 0.5) {
            continue;
        }
        let mut row =
            draft("top-level", takes(&format!("The top level of {file}"), *share), *share, Certainty::Unknown);
        let code = scan.hot.iter().find(|h| h.symbol.file == *file && h.symbol.subject() == file);
        row.lines = code.map(|h| hot_lines(scan, h)).unwrap_or_default();
        row.place = Some(Place { file: file.clone(), function: None, line: row.lines.first().map(|line| line.line) });
        if let Some(first) = row.lines.first().filter(|first| first.share >= share * 0.4) {
            row.attempt = format!(
                "Start at line {}, {} of the run. Check how often it runs and whether each pass is needed.",
                first.line,
                percent(first.share)
            );
        }
        rows.push(row);
    }

    let account = account(scan);
    for part in &account {
        let by: &[Type] = match part.kind.as_str() {
            "loading" | "top-level" | "outside" => &[Type::Startup],
            "idle" => &[Type::Wait, Type::Lock, Type::Repeat, Type::Disk, Type::Process],
            "collector" => &[Type::Memory],
            _ => continue,
        };
        let explains = |row: &&Finding| by.contains(&row.family) || row.kind == part.kind;
        let explained: f64 = rows.iter().filter(explains).map(|row| row.share).sum();
        // Starting the runtime matters only when it is much of the run.
        let least = if part.kind == "outside" { 0.4 } else { 0.1 };
        if part.share >= least && explained < part.share * 0.5 {
            let title = format!("{}: {} of the run", part.title, percent(part.share));
            rows.push(draft(&part.kind, title, part.share, Certainty::Measured));
        }
    }

    rows.sort_by(|a, b| b.share.total_cmp(&a.share));
    let all = rows.len();
    rows.retain(|row| row.share >= SMALL);
    rows.truncate(MOST);
    for (at, row) in rows.iter_mut().enumerate() {
        row.number = at + 1;
        row.seconds = row.share * scan.seconds;
        row.up_to = Some((1.0 / (1.0 - row.share).max(0.01)).min(MOST_GAIN));
    }
    Findings {
        summary: summary(scan, &rows),
        port: port(scan, rows.first()),
        smaller: all - rows.len(),
        findings: rows,
        account,
        notes: scan.notes.clone(),
    }
}

fn summary(scan: &Scan, rows: &[Finding]) -> String {
    if scan.level == Level::Workload {
        return "Only the whole command was timed. No function was measured.".into();
    }
    match rows {
        [] => "No part of the project takes enough time to be worth changing.".into(),
        [top] => format!("{}.", top.title),
        [top, rest @ ..] => format!("{}. {} more below.", top.title, rest.len()),
    }
}

/// A number in the list: `2` or `#2`.
fn number(focus: &str) -> Option<usize> {
    focus.strip_prefix('#').unwrap_or(focus).parse().ok()
}

/// `path::name`, or a name alone, with or without its class.
pub fn is_named(file: &str, function: &str, focus: &str) -> bool {
    let focus = focus.replace('\\', "/");
    let (path, name) = focus.split_once("::").map_or((None, focus.as_str()), |(path, name)| (Some(path), name));
    let same = function == name || function.strip_suffix(name).is_some_and(|class| class.ends_with('.'));
    same && path.is_none_or(|path| path == file)
}

impl Findings {
    /// The problem a person means: its number, or its function. The first one when they name none.
    pub fn pick(&self, focus: Option<&str>) -> Option<&Finding> {
        let Some(focus) = focus else { return self.findings.first() };
        if let Some(number) = number(focus) {
            return self.findings.iter().find(|row| row.number == number);
        }
        self.findings.iter().find(|row| {
            row.place
                .as_ref()
                .is_some_and(|at| at.function.as_ref().is_some_and(|name| is_named(&at.file, name, focus)))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Near {
    pub id: String,
    pub line: u32,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Function {
    pub id: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(rename = "self")]
    pub own: f64,
    pub total: f64,
    pub calls: Option<u64>,
    pub distinct: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Other {
    pub number: usize,
    pub title: String,
    pub share: f64,
}

/// Everything that is known about one problem, or about a function that is not in the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Explanation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<Finding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<Function>,
    pub callers: Vec<Near>,
    pub callees: Vec<Near>,
    pub io: Vec<crate::find::scan::Io>,
    /// What must stay the same, and what limits the measurement.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watch: Vec<String>,
    /// Other slow patterns in the same function.
    pub checks: Vec<String>,
    pub others: Vec<Other>,
}

/// A profiled run is slower than a clean one. Its seconds are told as the clean run has them, like the costs.
pub fn clean(scan: &Scan, h: &Hot) -> f64 {
    let usual = h.share * scan.seconds;
    if h.total > usual && usual > 0.0 { usual / h.total } else { 1.0 }
}

fn near(rows: &[crate::find::scan::Link], scale: f64) -> Vec<Near> {
    let mut rows: Vec<_> = rows.iter().collect();
    rows.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    rows.iter()
        .take(6)
        .map(|row| Near { id: row.symbol.id(), line: row.symbol.line, seconds: row.seconds * scale })
        .collect()
}

pub fn explain(scan: &Scan, found: &Findings, focus: Option<&str>) -> anyhow::Result<Explanation> {
    let finding = found.pick(focus);
    let hot = match (finding, focus) {
        (Some(finding), _) => {
            let place = finding.place.as_ref();
            scan.hot.iter().find(|h| place.is_some_and(|place| place.is(&h.symbol)))
        }
        (None, Some(focus)) if number(focus).is_none() => {
            scan.hot.iter().find(|h| is_named(&h.symbol.file, &h.symbol.name, focus))
        }
        _ => None,
    };
    if finding.is_none() && hot.is_none() {
        let Some(focus) = focus else {
            anyhow::bail!("No problem was found in this session. Nothing takes enough time to explain.")
        };
        let known = match found.findings.len() {
            0 => "The list is empty.".into(),
            1 => "It has only problem 1, and functions as path::name.".into(),
            n => format!("It has 1 to {n}, and functions as path::name."),
        };
        anyhow::bail!("No problem {focus} in this session. {known}");
    }
    let facts = hot.and_then(|h| scan.facts(h));
    let scale = hot.map_or(1.0, |h| clean(scan, h));
    let mut watch = Vec::new();
    let mut checks = Vec::new();
    if let Some(facts) = facts {
        if !facts.effects.is_empty() {
            let does = |effect: &String| {
                match effect.as_str() {
                    "io" => "reads or writes files, a network or the screen",
                    "nondeterministic" => "asks for the time, random values or the environment",
                    "writes-global" => "changes values shared with other code",
                    "reads-global" => "reads values shared with other code",
                    "mutates-input" => "changes what it is given",
                    "writes-instance" => "changes its object",
                    "reads-instance" => "reads its object",
                    other => return other.replace('-', " "),
                }
                .to_string()
            };
            let does: Vec<String> = facts.effects.iter().map(does).collect();
            let does: Vec<&str> = does.iter().map(String::as_str).collect();
            watch.push(format!("It also {}.", crate::words::list(&does)));
        }
        if facts.is_async {
            watch.push("It is asynchronous: keep the order that others rely on.".into());
        }
        let others = facts.patterns.iter().filter(|p| finding.is_none_or(|finding| finding.kind != p.kind));
        checks.extend(
            others
                .filter_map(|p| Some((p, kinds::advice(&p.kind)?.0)))
                .take(3)
                .map(|(p, attempt)| format!("Line {}: {}. {attempt}", p.line, crate::words::plain(&p.kind))),
        );
    }
    if let Some(runtime) = hot.and_then(|h| h.runtime.as_ref()) {
        watch.push(format!("It runs as {}, built from this source.", runtime.id()));
    }
    watch.extend(cause::output_warnings(scan));
    Ok(Explanation {
        function: hot.map(|h| Function {
            id: h.symbol.id(),
            line: h.symbol.line,
            end_line: facts.map(|facts| facts.end_line).filter(|line| *line > 0),
            own: h.own * scale,
            total: h.total * scale,
            calls: h.calls,
            distinct: h.distinct,
            runtime: h.runtime.as_ref().map(Symbol::id),
        }),
        callers: facts.map(|facts| near(&facts.callers, scale)).unwrap_or_default(),
        callees: facts.map(|facts| near(&facts.callees, scale)).unwrap_or_default(),
        io: facts.map(|facts| facts.io.iter().take(8).cloned().collect()).unwrap_or_default(),
        watch,
        checks,
        others: found
            .findings
            .iter()
            .filter(|other| finding.is_none_or(|finding| finding.number != other.number))
            .take(5)
            .map(|other| Other { number: other.number, title: other.title.clone(), share: other.share })
            .collect(),
        finding: finding.cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::scan;

    #[test]
    fn code_outside_functions_is_named_by_its_file_and_line() {
        let symbol = Symbol { file: "app.py".into(), name: "<module>".into(), line: 1 };
        let part = scan::Part { kind: "top-level".into(), share: 0.8, files: vec![("app.py".into(), 0.8)] };
        let scan = Scan {
            seconds: 1.0,
            hot: vec![Hot { symbol, own: 0.8, lines: Some(vec![(3, 0.7)]), ..Hot::default() }],
            account: vec![part],
            ..Scan::default()
        };
        let found = findings(&scan).findings;
        let [row] = found.as_slice() else { panic!("one problem, told once: {found:?}") };
        assert_eq!(row.title, "The top level of app.py takes 80% of the run");
        assert_eq!(row.place, Some(Place { file: "app.py".into(), function: None, line: Some(3) }));
        assert!(row.attempt.starts_with("Start at line 3, 70% of the run."), "{}", row.attempt);
    }
}
