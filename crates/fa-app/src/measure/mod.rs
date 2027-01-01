//! The measurements that are not one scan: what a command uses over several runs, whether every run stays
//! under the limits, how noisy this computer is, a local service and memory that keeps growing.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::answer::{Action, Answer, Outcome};
use crate::check::limits::{self, Status, Unit};
use crate::cli::command::shown;
use crate::cli::commands::not_for;
use crate::cli::options::{LIMITS, Options, PLAN, WORKLOAD};
use crate::engine::{Engine, selected};
use crate::problems::Problem;
use crate::project::{self, Execution};
use crate::show::page::{Page, Row, Tone};
use crate::store::lock::Writer;
use crate::store::vault::Taken;
use crate::{
    Progress,
    find::{built, libraries},
    leaks, service, words, worker,
};

mod noise;

const AFTER_EDIT: &str = "After your edit: is it faster, and still right?";

/// What the worker says about a series of runs.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Series {
    runs: usize,
    seconds: f64,
    samples: Vec<f64>,
    metrics: Map<String, Value>,
    load: Option<Vec<f64>>,
    direct_gpu: Option<Value>,
    scope: Value,
}

#[derive(Debug, Deserialize)]
struct Measurement {
    unit: Unit,
    median: f64,
    samples: Vec<f64>,
}

fn reading(value: Option<&Value>) -> Option<Measurement> {
    serde_json::from_value(value?.clone()).ok()
}

/// The private copy a series runs in, removed at the end.
struct Copy<'a, 'e> {
    engine: &'a Engine<'e>,
    taken: Taken,
    run: Execution,
    workload: Option<String>,
}

impl<'a, 'e> Copy<'a, 'e> {
    fn open(engine: &'a Engine<'e>, options: &Options) -> Result<Copy<'a, 'e>> {
        let root = &engine.vault.root;
        let run = selected(root, options, false)?;
        (engine.progress)("Copying the project");
        let taken = engine.vault.snapshot(engine.progress)?;
        let mut copy = Copy { engine, taken, run, workload: options.text("workload").map(str::to_string) };
        if project::needs_cargo(root, &copy.run, copy.workload.as_deref()) {
            libraries::lend(engine.vault.home()?, &copy.taken.base);
        }
        built::use_built(root, &copy.taken.base, &mut copy.run, copy.workload.as_deref())?;
        Ok(copy)
    }

    /// Runs the command `runs` times, after a first run that sets what it has to print.
    fn measure(&self, runs: Option<u64>, progress: Progress) -> Result<(Value, Series)> {
        let mut request = json!({
            "op": "resources",
            "base": self.taken.base,
            "state": self.taken.state,
            "whole": true,
            "argv": self.run.argv,
            "workload": self.workload,
            "jsLinks": self.taken.modules,
            "jsBuild": self.run.build,
            "jsConfig": self.run.config,
            "runs": runs,
        });
        crate::check::drop_empty(&mut request);
        let report: Value = worker::engine(&request, progress).map_err(|error| {
            let text = self.engine.vault.own(&format!("{error:#}"));
            let end = if text.ends_with(['.', '?', '!']) { "" } else { "." };
            anyhow::anyhow!("The runs could not be measured. {}{end}", words::sentence(&text))
        })?;
        let series = serde_json::from_value(report.clone()).context("Cannot read what was measured")?;
        Ok((report, series))
    }
}

impl Drop for Copy<'_, '_> {
    fn drop(&mut self) {
        // Nothing refers to the copy, and a file still locked must not hide the answer.
        let _ = self.engine.vault.discard(&self.taken.id);
    }
}

/// `find --resources`: the same command again, several times, next to what `find` saw.
pub fn resources(engine: &Engine, options: &Options, answer: &mut Answer) -> Result<()> {
    let asked = options.only(WORKLOAD);
    let done = Copy::open(engine, &asked).and_then(|copy| copy.measure(options.whole("runs"), engine.progress));
    match done {
        Ok((raw, series)) => {
            answer.pages.push(page(&series, None, ""));
            answer.data.push(("resources", raw));
        }
        Err(error) if fa_sys::proc::cancelled() => return Err(error),
        // The findings are saved already: they are shown whatever happens here.
        Err(error) => {
            let why = format!("{error:#}");
            let mut note = Page::new("");
            note.head("Resources");
            note.say(Tone::Warn, &why);
            answer.pages.push(note);
            answer.data.push(("resourcesError", why.into()));
        }
    }
    Ok(())
}

/// The forms of `check` that compare with no saved run: `--noise`, and a command with limits. Nothing
/// when this is not one of them.
pub fn check(engine: &Engine, options: &Options) -> Result<Option<Answer>> {
    if options.has("noiseRounds") && !options.has("noise") {
        return Err(Problem::input("check takes --rounds only with --noise."));
    }
    if options.has("noise") {
        return noise::run(engine, options).map(Some);
    }
    if options.any(PLAN) || !(options.any(WORKLOAD) || options.has("scenario")) {
        return Ok(None);
    }
    if !limits::any(options) {
        return Err(Problem::input(
            "check compares your edit with the last fast find, which already knows the command. Give a command only with a limit, such as --max-memory 512MiB.",
        ));
    }
    let allowed: Vec<&str> = [LIMITS, WORKLOAD, &["runs", "scenario"]].concat();
    if let Some(field) = options.beyond(&allowed) {
        return Err(not_for("check with a command and limits", field));
    }
    let _writer = Writer::take(engine.vault.home()?)?;
    let mut asked = options.only(WORKLOAD);
    if let Some(file) = options.text("scenario") {
        if options.any(WORKLOAD) {
            return Err(Problem::input("--scenario starts its own server. Leave out the command."));
        }
        asked.set("argv", service::argv(&this_program()?, file));
    }
    let copy = Copy::open(engine, &asked)?;
    let (mut raw, series) = copy.measure(options.whole("runs"), engine.progress)?;
    let read = |metric: &str| match metric {
        "elapsed" => series.samples.clone(),
        metric => reading(series.metrics.get(metric)).map(|m| m.samples).unwrap_or_default(),
    };
    let report = limits::check(options, read).context("No limit was given.")?;
    let outcome = match report.status {
        Status::Pass => Outcome::Passed,
        Status::Exceeded => Outcome::Failed,
        Status::Unavailable => Outcome::Unclear,
    };
    let command = copy.run.argv.as_deref().map(crate::cli::command::line);
    let command = command.unwrap_or_else(|| copy.workload.clone().unwrap_or_default());
    raw["limits"] = json!(report);
    Ok(Some(Answer {
        outcome,
        judged: true,
        summary: report.summary(),
        pages: vec![page(&series, Some(&report), &shown(&command))],
        data: vec![("resources", raw)],
        ..Answer::of("check")
    }))
}

/// What the runs used, and how they stand against the limits.
fn page(series: &Series, limits: Option<&limits::Report>, command: &str) -> Page {
    let mut p = Page::new("");
    p.say(Tone::Plain, command);
    if let Some(report) = limits {
        let (tone, text) = match report.status {
            Status::Pass => (Tone::Good, "Every run stayed under the limits"),
            Status::Exceeded => (Tone::Bad, "Over a limit you set"),
            Status::Unavailable => (Tone::Warn, "Not every limit could be checked"),
        };
        p.verdict(tone, text);
        for check in &report.checks {
            let tone = if check.status == Status::Pass { Tone::Quiet } else { Tone::Warn };
            p.say(tone, check.text());
        }
    }
    p.head_of("Resources", &format!("{} runs, same output every time", series.runs));
    let row = |name: &str, m: &Measurement| {
        let low = m.samples.iter().copied().fold(f64::INFINITY, f64::min);
        let high = m.samples.iter().copied().fold(0.0, f64::max);
        Row::new([name.to_string(), m.unit.show(m.median), format!("{} to {}", m.unit.show(low), m.unit.show(high))])
    };
    let elapsed = Measurement { unit: Unit::Seconds, median: series.seconds, samples: series.samples.clone() };
    let mut rows = vec![row("Elapsed time", &elapsed)];
    let mut missing = Vec::new();
    for &(key, name) in limits::METRICS {
        match reading(series.metrics.get(key)) {
            Some(m) => rows.push(row(name, &m)),
            None if !matches!(key, "resident" | "gpu" | "vram") => missing.push(name),
            None => {}
        }
    }
    p.table(&["Metric", "Median", "Range"], rows);
    if !missing.is_empty() {
        p.say(Tone::Quiet, format!("Not measured for this command: {}.", words::list(&missing)));
    }
    if series.metrics.get("resident").is_some_and(|value| !value.is_null()) {
        p.say(
            Tone::Quiet,
            "Peak memory counts the command and what it starts. Peak RAM (direct) is the command alone.",
        );
    }
    if let Some(direct) = &series.direct_gpu {
        let rows: Vec<Row> = [("gpu", "GPU engine time"), ("vram", "Video memory")]
            .iter()
            .filter_map(|(key, name)| Some(row(name, &reading(direct.get(key))?)))
            .collect();
        p.head_of("Graphics", "the command's own process only");
        p.say(Tone::Warn, "The programs it starts are not counted.");
        p.rows(rows);
    }
    if let Some(io) = series.scope["io"].as_str() {
        p.say(Tone::Quiet, io);
    }
    p
}

fn this_program() -> Result<PathBuf> {
    std::env::current_exe().context("Cannot find the program fast itself")
}

/// `find --leaks`: repeats the same work and watches the memory that stays.
pub fn leaks(engine: &Engine, options: &Options) -> Result<Answer> {
    if let Some(field) = options.beyond(&["leaks", "focus", "inputs", "scenario", "resident", "timeout"]) {
        if field.key == "argv" {
            return Err(Problem::error(
                "invalid_input",
                "find --leaks repeats one function, not a command.",
                "Name the function and its inputs: fast find --leaks --focus app.py::handle --inputs cases.json",
            ));
        }
        return Err(not_for("find --leaks", field));
    }
    let focus = options.text("focus");
    let fits = |focus: &str| focus.split_once("::").is_some_and(|(file, name)| leaks::is_target(file, name));
    if focus.is_some_and(|focus| !fits(focus)) {
        return Err(Problem::input(
            "With --leaks, --focus is a JavaScript, TypeScript or Python file and one of its functions, such as app.py::handle.",
        ));
    }
    if focus.is_some() != options.has("inputs") {
        return Err(Problem::input("find --leaks takes --focus and --inputs together."));
    }
    let request = leaks::Request {
        focus,
        inputs: options.text("inputs"),
        scenario: options.text("scenario"),
        timeout: options.whole("timeout"),
        resident: options.has("resident"),
    };
    let _writer = Writer::take(engine.vault.home()?)?;
    let report = leaks::run(&engine.vault, &request, engine.progress)?;
    Ok(Answer {
        outcome: match report.status {
            leaks::Status::Growth => Outcome::Found,
            leaks::Status::Stable => Outcome::Ok,
            leaks::Status::Inconclusive => Outcome::Unclear,
        },
        summary: report.reason.clone(),
        pages: vec![leaks::page(&report, &engine.vault.root)],
        data: vec![("leaks", json!(report))],
        ..Answer::of("find")
    })
}

/// `find --scenario`: times the requests, then saves the same requests as a run, so an edit can be checked.
pub fn scenario(engine: &Engine, options: &Options) -> Result<Answer> {
    if let Some(field) = options.beyond(&["scenario", "test", "build", "noInfer"]) {
        return Err(not_for("find --scenario", field));
    }
    let file = options.text("scenario").unwrap_or(service::FILE);
    let _writer = Writer::take(engine.vault.home()?)?;
    let report = service::run(&engine.vault.root, file, engine.progress)?;
    let driver = options.clone().with("argv", service::argv(&this_program()?, file)).with("whole", true);
    let session = engine.scan(&driver)?;
    let slowest = report.routes.iter().max_by(|a, b| a.latencies.p95_ms.total_cmp(&b.latencies.p95_ms));
    let summary = slowest.map_or_else(
        || "The service answered.".to_string(),
        |route| {
            let p95 = route.latencies.p95_ms;
            format!("The slowest request is {} {}: {p95:.1} ms at the 95th percentile.", route.method, route.name)
        },
    );
    let next = Action::new("check", AFTER_EDIT, Options::default().with("session", session.id.as_str()));
    Ok(Answer {
        outcome: Outcome::Ok,
        pages: vec![service::page(&report, &summary)],
        data: vec![("service", json!(report))],
        summary,
        session: Some(session.id),
        next: vec![next],
        ..Answer::of("find")
    })
}
