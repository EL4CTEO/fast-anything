//! Writes the answer of each command as a page. Nothing here knows whether a terminal, a report or a
//! comment shows it.

use crate::answer::Answer;
use crate::check::limits;
use crate::check::{Attempt, Same, Speed, Timing};
use crate::cli::command::{argument, shown};
use crate::find::cause::output_warnings;
use crate::find::findings::{Certainty, Explanation, Finding, MOST_GAIN};
use crate::find::scan::Scan;
use crate::show::page::{Block, Page, Problem, Row, Tone};
use crate::words::{self, count, percent_1, plural, seconds};

/// `details` shows everything that was measured. `next` ends with what to do now, for a person who has no
/// menu in front.
/// The verdict of a run without a check.
pub const NOT_CHECKED: &str = "Not checked yet.";

pub fn page(answer: &Answer, project: &str, details: bool, next: bool) -> Page {
    let title =
        if project.is_empty() { answer.command.to_string() } else { format!("{}  /  {project}", answer.command) };
    let mut page = Page::new(title);
    let p = &mut page;
    if let Some(explanation) = &answer.explanation {
        explain(p, answer, explanation, details);
    } else if let Some(attempt) = &answer.check {
        check(p, attempt, details);
    } else if answer.found.is_some() {
        find(p, answer, details);
    } else if answer.pages.is_empty() && !answer.summary.is_empty() {
        let quiet = matches!(answer.outcome, crate::answer::Outcome::NeedsInput | crate::answer::Outcome::Unclear);
        p.say(if quiet { Tone::Warn } else { Tone::Plain }, &answer.summary);
    }
    for part in &answer.pages {
        p.blocks.extend(part.blocks.iter().cloned());
    }
    if let Some(found) = &answer.project {
        project_page(p, found, details);
    }
    if let Some(tools) = &answer.tools {
        p.head("Programs on this computer");
        let version = |tool: &crate::answer::Tool| Some(Row::new(["✓", tool.name, tool.version.as_deref()?]));
        p.rows(tools.iter().filter_map(version));
        let missing: Vec<&str> = tools.iter().filter(|tool| tool.version.is_none()).map(|tool| tool.name).collect();
        if !missing.is_empty() {
            p.fact_in(Tone::Quiet, "Not found", missing.join(", "));
            p.say(Tone::Quiet, "You need only those that your own project uses.");
        }
    }
    if let Some(languages) = &answer.languages {
        languages_page(p, languages);
    }
    if let Some(history) = &answer.history {
        p.head("Saved runs");
        for past in history {
            p.say(Tone::Plain, shown(&past.command));
            p.say(Tone::Quiet, format!("{} · {} · {}", past.id, seconds(past.seconds), words::age(&past.created)));
            // Most runs are never checked: only those that were say how it went.
            if past.verdict != NOT_CHECKED {
                let good = past.verdict.starts_with("Faster") || past.verdict.starts_with("Better");
                p.say(if good { Tone::Good } else { Tone::Quiet }, &past.verdict);
            }
        }
    }
    for (what, path) in &answer.files {
        p.fact(&words::sentence(what), crate::paths::short(path));
    }
    if next && !answer.next.is_empty() {
        let shown = if details || answer.found.is_some() { answer.next.len() } else { 1 };
        p.head("Next");
        for action in &answer.next[..shown] {
            p.say(Tone::Good, &action.title);
            p.command(action.line());
        }
    }
    page
}

pub fn sure(certainty: Certainty) -> &'static str {
    match certainty {
        Certainty::Measured => "Counted during the run",
        Certainty::Likely => "Time measured, cause read from the code",
        Certainty::Unknown => "Time measured, cause not known",
    }
}

pub fn spot(finding: &Finding) -> String {
    let Some(place) = &finding.place else { return String::new() };
    let line = place.line.map(|line| format!(":{line}")).unwrap_or_default();
    let function = place.function.as_ref().map(|name| format!("  {name}")).unwrap_or_default();
    format!("{}{line}{function}", place.file)
}

pub fn problem(finding: &Finding, full: bool) -> Block {
    Block::Problem(Problem {
        number: finding.number,
        share: finding.share,
        cost: format!("{} · {}", seconds(finding.seconds), finding.label),
        title: finding.title.clone(),
        place: spot(finding),
        code: if full { finding.lines.iter().take(3).cloned().collect() } else { Vec::new() },
        attempt: if full { finding.attempt.clone() } else { String::new() },
    })
}

/// `1.20 s · 34.0 MiB of memory · 1.10 s of CPU`
pub fn cost(scan: &Scan) -> String {
    let usage = scan.usage.unwrap_or_default();
    let mut parts = vec![seconds(scan.seconds)];
    parts.extend(usage.peak_bytes.map(|bytes| format!("{} of memory", limits::Unit::Bytes.show(bytes as f64))));
    parts.extend(usage.cpu_seconds.map(|cpu| format!("{} of CPU", seconds(cpu))));
    parts.extend(scan.build_seconds.map(|build| format!("{} of build, not counted", seconds(build))));
    parts.join(" · ")
}

fn find(p: &mut Page, answer: &Answer, details: bool) {
    let (Some(found), Some(scan)) = (&answer.found, &answer.scan) else { return };
    p.say(Tone::Plain, shown(&scan.command));
    p.say(Tone::Quiet, cost(scan));
    let warnings = output_warnings(scan);
    for warning in &warnings {
        p.say(Tone::Warn, warning);
    }
    let many = found.findings.len();
    if many == 0 {
        p.say(Tone::Good, &found.summary);
        let why = |note: &&String| {
            note.starts_with("No function was timed") || note.starts_with("The time goes to functions")
        };
        if let Some(why) = scan.notes.iter().find(why) {
            p.say(Tone::Quiet, why);
        }
    } else {
        p.head(&plural(many, "problem"));
        let shown = if details { many } else { many.min(6) };
        for finding in &found.findings[..shown] {
            p.blocks.push(problem(finding, details || finding.number <= 3));
        }
        let (more, tiny) = (many - shown, found.smaller);
        if more > 0 {
            p.say(Tone::Quiet, format!("{} with --details.", plural(more, "smaller one")));
        }
        if tiny > 0 {
            p.say(Tone::Quiet, format!("{} too small to matter.", plural(tiny, "other")));
        }
    }
    if found.account.len() > 1 && (details || many == 0) {
        p.head("The whole run");
        p.rows(found.account.iter().map(|part| Row::part(part.share, [part.title])));
    }
    if details {
        if !scan.libraries.is_empty() {
            p.head("Time inside libraries");
            p.rows(scan.libraries.iter().map(|library| {
                let caller = library.callers.first().map(|caller| format!("called by {}", caller.symbol.id()));
                Row::part(library.share, [library.name.clone(), caller.unwrap_or_default()])
            }));
        }
        let own: Vec<Row> =
            scan.hot.iter().filter(|h| h.own > 0.0).take(18).map(|h| Row::part(h.share, [h.symbol.id()])).collect();
        if !own.is_empty() {
            p.head_of("Functions", "own time");
            p.rows(own);
        }
    }
    port(p, answer);
    let notes: Vec<&String> = found.notes.iter().filter(|note| !warnings.contains(note)).collect();
    if details {
        for note in notes {
            p.say(Tone::Warn, note);
        }
    } else if !notes.is_empty() && many > 0 {
        p.say(Tone::Quiet, format!("{} about the measurement: add --details.", plural(notes.len(), "note")));
    }
    if let Some(phases) = scan.phases.as_ref().filter(|_| details) {
        let time = |ms: u64| seconds(ms as f64 / 1000.0);
        p.fact("Took", format!("copy {}, measuring {}", time(phases.snapshot_ms), time(phases.worker_ms)));
    }
}

fn port(p: &mut Page, answer: &Answer) {
    if let Some(port) = answer.found.as_ref().and_then(|found| found.port.as_ref()) {
        p.head("A question for you");
        p.say(Tone::Plain, &port.question);
    }
}

fn explain(p: &mut Page, answer: &Answer, e: &Explanation, details: bool) {
    if let Some(f) = &e.finding {
        p.say(Tone::Strong, format!("{}. {}", f.number, f.title));
        p.say(Tone::Quiet, spot(f));
        p.fact_in(Tone::Bad, "Costs", format!("{}, {} of the run", seconds(f.seconds), percent_1(f.share)));
        if let Some(most) = f.up_to {
            let most = if most < MOST_GAIN { format!("about {most:.1}×") } else { "10× or more".into() };
            p.fact("At best", format!("the whole run gets {most} faster"));
        }
        p.fact("Cause", &f.label);
        let tone = if f.certainty == Certainty::Unknown { Tone::Warn } else { Tone::Plain };
        p.fact_in(tone, "How sure", sure(f.certainty));
        // With the function below, its calls are told there.
        let called =
            e.function.as_ref().and_then(|function| function.calls).map(|calls| format!("{} calls", count(calls)));
        let seen = f.evidence.iter().filter(|row| called.as_ref().is_none_or(|calls| !row.starts_with(calls)));
        for (at, row) in seen.enumerate() {
            p.fact_in(Tone::Quiet, if at == 0 { "Seen" } else { "" }, row);
        }
        if !f.lines.is_empty() {
            p.head("Lines");
            p.code(&f.lines);
        }
        if f.places.len() > 1 {
            p.head("Places");
            p.rows(f.places.iter().map(|at| Row::new([format!("{}:{}", at.file, at.line), at.note.clone()])));
        }
    } else if let Some(function) = &e.function {
        p.say(Tone::Strong, format!("{}:{}", function.id, function.line));
    }
    if let Some(function) = &e.function {
        p.head_of("Function", &function.id);
        p.fact("Time", format!("{} on its own, {} with what it calls", seconds(function.own), seconds(function.total)));
        if let Some(calls) = function.calls.filter(|calls| *calls > 0) {
            let distinct = function.distinct.filter(|distinct| *distinct > 0 && *distinct < calls);
            let distinct = match distinct {
                Some(1) => ", all with the same input".into(),
                Some(n) => format!(", with about {} different inputs", count(n)),
                None => String::new(),
            };
            p.fact("Calls", format!("{}{distinct}", count(calls)));
        }
        if let Some(runtime) = &function.runtime {
            p.fact_in(Tone::Quiet, "Runs as", runtime);
        }
    }
    for (title, rows) in [("Called by", &e.callers), ("Calls", &e.callees)] {
        if !rows.is_empty() {
            p.head(title);
            let row = |near: &crate::find::findings::Near| {
                Row::new([seconds(near.seconds), format!("{}:{}", near.id, near.line)])
            };
            p.rows(rows.iter().take(if details { 6 } else { 3 }).map(row));
        }
    }
    if !e.io.is_empty() {
        p.head("Reads, writes and waits");
        p.rows(e.io.iter().map(|io| {
            let different =
                io.distinct.filter(|n| *n > 0 && *n < io.count).map(|n| format!(", {} different", count(n)));
            let line = io.line.map(|line| format!("Line {line}")).unwrap_or_default();
            let what = format!("{} × {}{}", count(io.count), io.kind.replace('-', " "), different.unwrap_or_default());
            Row::new([line, what, seconds(io.seconds)])
        }));
    }
    if let Some(f) = &e.finding {
        p.head("What to do");
        p.say(Tone::Good, &f.attempt);
    }
    for line in &e.checks {
        p.say(Tone::Plain, line);
    }
    let keep: Vec<&String> = e.finding.iter().map(|f| &f.keep).chain(&e.watch).collect();
    if !keep.is_empty() {
        p.head("Keep");
        for line in keep {
            p.say(Tone::Warn, line);
        }
    }
    port(p, answer);
    if !e.others.is_empty() {
        p.head("Other problems");
        p.rows(e.others.iter().map(|other| Row::part(other.share, [format!("{}. {}", other.number, other.title)])));
    }
}

/// `120.0 ms less (12.0%)`
pub fn difference(before: f64, after: f64, show: impl Fn(f64) -> String) -> String {
    let change = (before - after).abs();
    if change == 0.0 {
        return "no change".into();
    }
    let amount = format!("{} {}", show(change), if after < before { "less" } else { "more" });
    match change / before {
        _ if before <= 0.0 => amount,
        share if share < 0.0005 => format!("{amount} (<0.1%)"),
        share => format!("{amount} ({})", percent_1(share)),
    }
}

fn check(p: &mut Page, attempt: &Attempt, details: bool) {
    let v = &attempt.verdict;
    let bad = v.result == Same::Changed || v.speed == Speed::Slower;
    let tone = if v.ok {
        Tone::Good
    } else if bad || v.speed == Speed::NotFaster {
        Tone::Bad
    } else {
        Tone::Warn
    };
    p.verdict(tone, &v.headline);
    let timing = Timing::of(&attempt.result);
    let target = timing.as_ref().and_then(|t| Some((t.target()?, t.reading(t.target()?)?)));
    let (tone, text) = match v.speed {
        Speed::Faster => (Tone::Good, "Yes"),
        Speed::NotFaster => (Tone::Warn, "Not by enough to count"),
        Speed::Slower => (Tone::Bad, "No, it is slower"),
        Speed::Unknown => (Tone::Warn, "I cannot tell"),
    };
    p.fact_in(tone, if target.is_some() { "Improved?" } else { "Faster?" }, text);
    let (tone, text) = match v.result {
        Same::Same => (Tone::Good, "Yes"),
        Same::Changed => (Tone::Bad, "No"),
        Same::Unknown => (Tone::Warn, "I cannot tell"),
    };
    p.fact_in(tone, "Still right?", text);
    if let Some(t) = &timing {
        let change = difference(t.before, t.after, seconds);
        p.fact("Time", format!("{} → {}, {change}", seconds(t.before), seconds(t.after)));
        if let Some((metric, m)) = &target {
            p.fact(limits::label(metric), format!("{} → {}", m.unit.show(m.before), m.unit.show(m.after)));
        }
        if !v.ok || details {
            let range = format!("{:.2}× to {:.2}×, noise {}", t.low, t.high, percent_1(t.noise));
            p.fact_in(Tone::Quiet, "Range", range);
        }
    }
    match v.reason.split_once('\n') {
        _ if v.ok => {}
        // The headline names the step. What it printed says why.
        Some(_) => p.output(v.reason.split_once(" failed. ").map_or(&*v.reason, |(_, said)| said), details),
        None => p.say(Tone::Plain, &v.reason),
    }
    if let Some(next) = &v.next {
        p.say(Tone::Quiet, next);
    }
    for warning in &v.warnings {
        p.say(Tone::Warn, warning);
    }
    for limit in timing.iter().filter_map(|t| t.limits.as_ref()).flat_map(|report| &report.checks) {
        p.say(if limit.status == limits::Status::Pass { Tone::Quiet } else { Tone::Warn }, limit.text());
    }
    p.head("What was compared");
    let most = if details { 50 } else { 5 };
    let some = |names: &[String]| {
        let more = names.len().saturating_sub(most);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        format!("{}{more}", names[..names.len().min(most)].join(", "))
    };
    p.fact("Files", some(&attempt.paths));
    p.fact("Functions", some(&attempt.functions));
    let result = &attempt.result;
    let number = |value: &serde_json::Value| value.as_u64().unwrap_or_default();
    if let Some(replay) = result.get("replay").filter(|replay| replay.is_object()) {
        let calls = number(&replay["recorded"]) + number(&replay["generated"]);
        let (caught, planted) = (number(&replay["caught"]), number(&replay["mutants"]));
        let planted =
            if planted > 0 { format!(", and {caught} of {planted} planted errors caught") } else { String::new() };
        p.fact("Calls", format!("{} repeated{planted}", plural(usize::try_from(calls).unwrap_or(0), "call")));
    }
    if let Some(seen) = result.get("observed").filter(|seen| seen.is_object()) {
        let printed = match seen["stdout"].as_str() {
            Some("filtered") => "the printed text, without the ignored parts",
            Some("empty") => "nothing printed",
            Some("ignored") => "printed text not compared",
            _ => "everything on standard output",
        };
        let mut parts = vec![printed.to_string()];
        let files = usize::try_from(number(&seen["files"])).unwrap_or(0);
        parts.extend((files > 0).then(|| plural(files, "file")));
        let state = number(&seen["state"]);
        parts.extend((state > 0).then(|| format!("{state} values saved as state")));
        p.fact("Output", parts.join(", "));
    }
    let passed: Vec<&str> =
        result["checks"].as_array().into_iter().flatten().filter_map(|name| name.as_str()).collect();
    p.fact("Also passed", passed.join(", "));
    if let Some(t) = timing.filter(|_| details) {
        p.fact("Runs", format!("{} of each version, taken in turns", t.samples.base.len()));
    }
}

fn project_page(p: &mut Page, project: &crate::project::Inspection, details: bool) {
    if let Some(file) = project.scenario {
        p.head("Local HTTP service");
        p.say(Tone::Plain, file);
    }
    if !project.workloads.is_empty() {
        p.head("Saved commands");
        p.say(Tone::Plain, project.workloads.join(" · "));
    }
    if let Some(benchmark) = &project.benchmark {
        p.head("Benchmark");
        p.say(Tone::Plain, benchmark.join(" "));
    }
    if !project.packages.is_empty() {
        let manager = serde_json::to_value(project.manager).unwrap_or_default();
        p.head_of("Packages", manager.as_str().unwrap_or_default());
        let mut packages: Vec<_> = project.packages.iter().collect();
        packages.sort_by_key(|package| package.benchmarks.is_empty());
        let shown = if details { packages.len() } else { packages.len().min(8) };
        for package in &packages[..shown] {
            p.say(Tone::Plain, format!("{}  ({})", package.name, package.dir));
            p.fact_in(Tone::Good, "Benchmarks", package.benchmarks.join(", "));
            let checks = &package.checks;
            let checks: Vec<&str> = [&checks.build, &checks.typecheck, &checks.test]
                .into_iter()
                .filter_map(|name| name.as_deref())
                .collect();
            p.fact("Checks", checks.join(", "));
            if details || package.benchmarks.is_empty() {
                let known = |name: &&String| !package.benchmarks.contains(name) && !checks.contains(&name.as_str());
                let other: Vec<&str> = package.scripts.iter().filter(known).map(String::as_str).collect();
                p.fact_in(Tone::Quiet, "Other scripts", other.join(", "));
            }
        }
        if shown < packages.len() {
            p.say(Tone::Quiet, format!("{} more packages. Add --details for all.", packages.len() - shown));
        }
    }
    for warning in &project.warnings {
        p.say(Tone::Warn, warning);
    }
    p.head("Examples");
    for program in [["node", "bench.mjs"], ["python", "main.py"]] {
        p.command(format!("fast find {} {}", argument("--"), program.join(" ")));
    }
}

fn languages_page(p: &mut Page, languages: &[crate::answer::Support]) {
    use crate::find::languages::Level;
    for level in [Level::Complete, Level::Functions, Level::Command] {
        let rows: Vec<Row> = languages
            .iter()
            .filter(|language| language.level == level)
            .map(|language| {
                let found =
                    if language.on_path.is_empty() { "not installed".into() } else { language.on_path.join(", ") };
                let tone = if language.on_path.is_empty() { Tone::Quiet } else { Tone::Plain };
                Row::new([language.name, &found, language.note]).tone(tone)
            })
            .collect();
        if !rows.is_empty() {
            p.head_of(level.name(), level.describe());
            p.rows(rows);
        }
    }
}
