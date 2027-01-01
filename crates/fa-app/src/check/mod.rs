//! Compares the project's files as they are now with the copy that `find` measured: is it faster, and does
//! it still do the same?

pub mod compare;
pub mod limits;
pub mod plan;
pub mod pull;
pub mod revisions;
pub mod runs;
pub mod versions;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::check::limits::Status;
use crate::cli::options::Options;
use crate::find::scan::{Level, Scan, Symbol};
use crate::problems::Problem;
use crate::store::session::Session;
use crate::store::vault::Vault;
use crate::words::times;
use crate::{
    Progress,
    find::{languages, libraries, profile},
    git, paths, sha256,
    store::environment,
    words, worker,
};

/// One `check` of an edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub id: String,
    pub paths: Vec<String>,
    /// The functions that changed, where they can be told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<String>,
    pub patch: String,
    /// The answer of the worker as it came.
    pub result: Value,
    pub verdict: Verdict,
    pub verified_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Speed {
    Faster,
    NotFaster,
    Slower,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Same {
    Same,
    Changed,
    Unknown,
}

/// The two answers a person wants, and the words for them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    /// Whether the goal, time unless another was asked for, improved.
    pub speed: Speed,
    pub result: Same,
    /// Faster, and the same result.
    pub ok: bool,
    pub headline: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What the timed runs gave.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Timing {
    pub goal: Option<String>,
    pub before: f64,
    pub after: f64,
    pub speedup: f64,
    pub low: f64,
    pub high: f64,
    pub noise: f64,
    pub min_gain: f64,
    pub samples: Samples,
    pub resources: Map<String, Value>,
    pub limits: Option<limits::Report>,
    pub slower_after_trial: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Samples {
    pub base: Vec<f64>,
    pub trial: Vec<f64>,
    pub control: Vec<f64>,
}

/// One resource before and after, from the same runs.
#[derive(Debug, Clone, Deserialize)]
pub struct Reading {
    pub unit: limits::Unit,
    pub before: f64,
    pub after: f64,
    pub ratio: Option<f64>,
    pub low: Option<f64>,
    pub high: Option<f64>,
    pub noise: Option<f64>,
    pub samples: Samples,
}

impl Timing {
    pub fn of(result: &Value) -> Option<Timing> {
        serde_json::from_value(result.get("timing")?.clone()).ok()
    }

    pub fn reading(&self, metric: &str) -> Option<Reading> {
        serde_json::from_value(self.resources.get(metric)?.clone()).ok()
    }

    /// The resource that has to improve, when it is not time.
    pub fn target(&self) -> Option<&str> {
        self.goal.as_deref().filter(|goal| *goal != "speed")
    }
}

impl Attempt {
    pub fn json(&self) -> Value {
        let mut out = json!(self.verdict);
        out["id"] = json!(self.id);
        out["files"] = json!(self.paths);
        if !self.functions.is_empty() {
            out["functions"] = json!(self.functions);
        }
        if let Some(t) = Timing::of(&self.result) {
            let row = json!({"before": t.before, "after": t.after, "times": t.speedup, "low": t.low, "high": t.high, "noise": t.noise});
            out["time"] = row;
            if let Some((metric, m)) = t.target().and_then(|metric| Some((metric, t.reading(metric)?))) {
                out["goal"] = json!({"what": metric, "unit": m.unit, "before": m.before, "after": m.after});
            }
            if let Some(limits) = &t.limits {
                out["limits"] = json!(limits);
            }
        }
        out
    }
}

/// What the request to the worker repeats of the one `find` made.
pub fn request(session: &Session, state: &Path) -> Value {
    let run = session.execution.as_ref().unwrap_or(&Value::Null);
    let asked = &session.request;
    let or = |a: &Value, b: &Value| if a.is_null() { b.clone() } else { a.clone() };
    let mut request = json!({
        "state": state,
        "base": state.join("base"),
        "argv": or(&run["argv"], &asked["argv"]),
        "test": or(&run["test"], &asked["test"]),
        "jsBuild": run["build"],
        "jsCheck": run["typecheck"],
        "jsImports": run["imports"],
        "jsConfig": run["config"],
        "jsLinks": session.modules,
        "whole": asked["whole"],
        "profileCommand": asked["profileCommand"],
        "workload": asked["workload"],
    });
    drop_empty(&mut request);
    request
}

/// The worker has its own defaults for what is not said.
pub fn drop_empty(request: &mut Value) {
    if let Some(request) = request.as_object_mut() {
        request.retain(|_, value| !value.is_null());
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changed {
    functions: Vec<ChangedFunction>,
    module_level: bool,
}

#[derive(Debug, Deserialize)]
struct ChangedFunction {
    id: String,
    kind: String,
}

/// A function whose calls are repeated on both versions, and the built one that really runs.
type Target = (Symbol, Option<Symbol>);

/// The functions to repeat call by call, or nothing when the edit reaches further than the functions
/// `find` saw. Then the whole command decides.
fn targets(scan: &Scan, whole: bool, changed: Option<&Changed>) -> Option<Vec<Target>> {
    let changed = changed.filter(|changed| {
        !changed.module_level
            && scan.level == Level::Replay
            && !whole
            && changed.functions.iter().all(|f| f.kind != "removed")
    })?;
    let edited: Vec<_> = changed.functions.iter().filter(|f| f.kind == "changed").collect();
    let repeats = |file: &str| {
        languages::of(file).is_some_and(|language| matches!(language.id, "python" | "javascript" | "typescript"))
    };
    let row = |id: &str| {
        let seen = |h: &&crate::find::scan::Hot| h.known && h.calls.is_some_and(|n| n > 0) && repeats(&h.symbol.file);
        scan.hot.iter().filter(seen).find(|h| h.symbol.id() == id).map(|h| (h.symbol.clone(), h.runtime.clone()))
    };
    if edited.is_empty() || edited.len() > 8 {
        return None;
    }
    edited.iter().map(|f| row(&f.id)).collect()
}

pub fn check(vault: &Vault, session: &mut Session, options: &Options, progress: Progress) -> Result<Attempt> {
    let state = vault.dir(&session.id)?;
    let scan: Scan =
        serde_json::from_value(session.scan.clone()).context("Cannot read this session. Run find again.")?;
    let prebuilt = session.execution.as_ref().and_then(|run| run["prebuilt"].as_str());
    if let Some(program) = prebuilt.or(scan.prebuilt.then_some("The program")) {
        return Err(Problem::rebuild(&format!(
            "{program} was built before it was measured, so an edit to the sources cannot reach it."
        )));
    }
    progress("Reading what changed");
    let changes = vault.changes(session)?;
    if changes.paths.is_empty() {
        return Err(Problem::error(
            "nothing_changed",
            "The files are the same as when find measured them. Edit the code, then run check again.",
            "",
        ));
    }
    ensure!(
        changes.patch.len() <= 4_000_000,
        "More than 4 MB changed since find. Run find again on the version to compare with."
    );
    let last = session.attempts.iter().filter_map(|a| a["id"].as_str()?.strip_prefix('a')?.parse::<u32>().ok()).max();
    let id = format!("a{}", last.unwrap_or(0) + 1);
    let mut attempt = Attempt {
        paths: changes.paths,
        functions: Vec::new(),
        patch: sha256::hex(changes.patch.as_bytes()),
        result: Value::Null,
        verdict: verdict(&Value::Null),
        verified_at: words::now(),
        id,
    };
    let dir = state.join(&attempt.id);
    crate::store::vault::private_dir(&dir)?;
    std::fs::write(dir.join("change.patch"), &changes.patch)?;
    let copies = Copies { old: dir.join("old"), new: dir.join("new") };
    let compared = compare(vault, session, &scan, options, &mut attempt, &changes.patch, &copies, progress);
    let told = |reason: &str| in_project(reason, &copies);
    let compared = compared
        .map(|mut result| {
            if let Some(reason) = result["reason"].as_str().map(told) {
                result["reason"] = json!(reason);
            }
            result
        })
        .map_err(|error| if error.is::<Problem>() { error } else { anyhow::anyhow!(told(&format!("{error:#}"))) });
    drop(copies);
    attempt.result = match compared {
        Ok(result) => result,
        Err(error) if fa_sys::proc::cancelled() || error.is::<Problem>() => return Err(error),
        Err(error) => {
            let reason = format!("{error:#}");
            json!({"status": if is_incomplete(&reason) { "inconclusive" } else { "rejected" }, "reason": reason})
        }
    };
    attempt.verdict = verdict(&attempt.result);
    // An edit to the benchmark can look faster by doing less.
    if let Some(driver) = attempt.paths.iter().find(|file| decides_the_work(&state.join("base"), file)) {
        let warning = format!("{driver} decides how much work is measured. Check that it still does the same amount.");
        attempt.verdict.warnings.insert(0, warning);
    }
    session.attempts.push(json!(attempt));
    vault.save(session)?;
    Ok(attempt)
}

/// The two copies of a trial, removed when it ends.
struct Copies {
    old: PathBuf,
    new: PathBuf,
}

impl Drop for Copies {
    fn drop(&mut self) {
        for copy in [&self.old, &self.new] {
            // A file still open somewhere must not hide the answer.
            let _ = fa_sys::fs::remove_dir_all(copy);
        }
    }
}

/// A program names its files where they ran. People and agents have them in the project.
fn in_project(text: &str, copies: &Copies) -> String {
    let mut text = text.to_string();
    for copy in [&copies.new, &copies.old] {
        let real = copy.canonicalize().unwrap_or_else(|_| copy.clone());
        for folder in [real.to_string_lossy(), copy.to_string_lossy()] {
            let folder = folder.trim_start_matches(r"\\?\");
            for written in [folder.to_string(), folder.replace('\\', "/"), folder.replace('\\', r"\\")] {
                for end in ["/", r"\\", r"\"] {
                    text = text.replace(&format!("{written}{end}"), "");
                }
            }
        }
    }
    text
}

#[allow(clippy::too_many_arguments)]
fn compare(
    vault: &Vault,
    session: &Session,
    scan: &Scan,
    options: &Options,
    attempt: &mut Attempt,
    patch: &str,
    copies: &Copies,
    progress: Progress,
) -> Result<Value> {
    let state = vault.dir(&session.id)?;
    progress("Making two copies: the original and yours");
    let copy = |name: &str| -> Result<PathBuf> {
        let copy = vault.copy(session, &format!("{}/{name}", attempt.id))?;
        if scan.cargo_target.is_some() {
            libraries::lend(vault.home()?, &copy);
        }
        Ok(copy)
    };
    let (new, old) = rayon::join(|| copy("new"), || copy("old"));
    let (new, old) = (new?, old?);
    debug_assert!(new == copies.new && old == copies.old);
    let applied = git::command(&new, &["apply", "--index", "--whitespace=nowarn", "-"])?.stdin_text(patch).run()?;
    git::output(&new, applied)?;
    git::run(&new, &["commit", "-q", "--no-verify", "-m", "The edit to check"])?;

    let base = request(session, &state);
    let ask = |extra: Value| -> Result<Value> {
        let mut request = base.clone();
        request["base"] = json!(old);
        request["candidate"] = json!(new);
        for (key, value) in extra.as_object().into_iter().flatten() {
            request[key] = value.clone();
        }
        drop_empty(&mut request);
        worker::engine(&request, progress)
    };
    let changed = json!({"op": "changes", "state": state, "base": old, "candidate": new, "paths": attempt.paths});
    let changed: Option<Changed> = worker::engine(&changed, progress).ok();
    attempt.functions = changed.iter().flat_map(|c| &c.functions).map(|f| f.id.clone()).collect();
    let whole = session.request["whole"].as_bool().unwrap_or(false);
    let single = targets(scan, whole, changed.as_ref());
    let shared = || environment::shared(&vault.root);
    if single.is_none()
        && let Some(file) = shared()
    {
        bail!(
            "incomplete observation. {file} makes Python load this project from its own folder, so both copies would run the same code. Use an environment without an editable install."
        );
    }
    let goal = options.text("goal").or(session.request["goal"].as_str());
    let graphics = matches!(goal, Some("gpu" | "vram")) || options.any(&["maxGpu", "maxVram"]);
    let judge = |scope: Option<&[Target]>| {
        let first = scope.and_then(<[Target]>::first);
        ask(json!({
            "op": "verify",
            "whole": scope.is_none(),
            "diff": patch,
            "paths": attempt.paths,
            "target": first.map(|target| &target.0),
            "runtimeTarget": first.and_then(|target| target.1.as_ref()),
            "additional": scope.map(|scope| scope[1..].iter().map(|(focus, runtime)| json!({"focus": focus, "runtime": runtime})).collect::<Vec<_>>()),
            "goal": goal,
            "slowdown": options.number("slowdown"),
            "gain": options.number("gain").or(session.request["gain"].as_f64()),
            "runs": options.whole("runs").or(session.request["runs"].as_u64()),
            "graphics": graphics,
        }))
    };
    let mut result = judge(single.as_deref());
    // What single calls cannot tell, the whole command often can.
    if single.is_some() && says_nothing(&result) && shared().is_none() {
        progress("Single calls say too little. Comparing the whole command instead");
        result = judge(None).map(|mut result| {
            result["fallback"] = json!("Repeating single calls said too little, so the whole command was compared.");
            result
        });
    }
    let mut result = result?;
    apply_limits(&mut result, options);
    Ok(result)
}

/// The person's own limits hold for every run of the new version, whatever the comparison says.
pub fn apply_limits(result: &mut Value, options: &Options) {
    let Some(timing) = Timing::of(result) else { return };
    let read = |metric: &str| match metric {
        "elapsed" => timing.samples.trial.clone(),
        metric => timing.reading(metric).map(|reading| reading.samples.trial).unwrap_or_default(),
    };
    let Some(report) = limits::check(options, read) else { return };
    result["timing"]["limits"] = json!(report);
    let better = result["status"] == "keep";
    let status = match report.status {
        Status::Exceeded if result["status"] != "rejected" => "rejected",
        Status::Unavailable if better => "inconclusive",
        _ => return,
    };
    result["status"] = json!(status);
    result["reason"] = json!(report.summary());
}

/// Whether repeating single calls gave no answer: none was recorded, or errors planted on purpose went by.
fn says_nothing(result: &Result<Value>) -> bool {
    let reason = match result {
        Ok(result) if result["status"] == "inconclusive" => result["reason"].as_str().unwrap_or_default().to_string(),
        Ok(_) => return false,
        Err(error) => format!("{error:#}"),
    };
    ["no replayable calls were recorded", "inconclusive replay"].iter().any(|words| reason.contains(words))
}

/// The run says nothing about the edit, good or bad.
fn is_incomplete(reason: &str) -> bool {
    [
        "no replayable calls were recorded",
        "unstable or unavailable original",
        "inconclusive replay",
        "incomplete observation",
        "missing or partial write trace",
        "insufficient whole-workload evidence",
        "build did not refresh",
    ]
    .iter()
    .any(|words| reason.to_lowercase().contains(words))
}

/// The step the new version no longer passes, such as `test`.
fn failed_step(reason: &str) -> Option<&str> {
    let (step, _) = reason.split_once(" failed.")?;
    let plain = step.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
    (plain && !step.is_empty() && step.len() < 60).then_some(step)
}

/// What a repeated call did differently, from `replay mismatch on a.py::f, case 3 (Result at $.name)`.
fn difference(reason: &str) -> Option<String> {
    let (id, rest) = reason.split_once("replay mismatch on ")?.1.split_once(", case ")?;
    let (kind, path) = rest.split_once(" (")?.1.strip_suffix(')')?.split_once(" at ")?;
    let name = id.rsplit("::").next()?;
    let place = path.trim_start_matches('$').trim_start_matches('.');
    let place = if place.is_empty() || place.starts_with(' ') { String::new() } else { format!(", at {place}") };
    Some(match kind {
        "Result" => format!("With the same input, {name} returns something else than before{place}."),
        "Exception" => format!("With the same input, {name} fails where it did not, or with another error."),
        "Mutation" => format!("With the same input, {name} changes what it was given in another way{place}."),
        "Effects" => format!("With the same input, {name} reads, writes or asks for something else than before."),
        "Timeout" => format!("With the same input, {name} does not finish in time."),
        "Crash" => format!("With the same input, {name} ends the whole program."),
        _ => return None,
    })
}

/// The answer of the worker in words.
pub fn verdict(result: &Value) -> Verdict {
    let reason = result["reason"].as_str().unwrap_or_default().to_string();
    let status = result["status"].as_str().unwrap_or_default();
    let timing = Timing::of(result);
    let metric = timing.as_ref().and_then(|t| t.target().map(String::from));
    let reading = timing.as_ref().and_then(|t| t.reading(metric.as_deref()?));
    let step = failed_step(&reason);
    let differs = ["differs from original", "outside writes differ", "replay mismatch"]
        .iter()
        .any(|words| reason.to_lowercase().contains(words));
    let fails = reason.strip_prefix("candidate exit status differs from original: ");
    let same = match &timing {
        _ if status == "rejected" && (differs || step.is_some()) => Same::Changed,
        // Times are taken only after both versions gave the same result.
        Some(_) => Same::Same,
        None => Same::Unknown,
    };
    let range = timing.as_ref().and_then(|t| match (&metric, &reading) {
        (None, _) => Some((t.low, t.high, t.noise)),
        (Some(_), Some(m)) => Some((m.low?, m.high?, m.noise.unwrap_or(0.0))),
        _ => None,
    });
    let speed = match (&timing, range) {
        (Some(_), _) if status == "keep" => Speed::Faster,
        (Some(_), Some((_, high, noise))) if high < 1.0 / (1.0 + noise.max(0.01)) => Speed::Slower,
        // The whole range is under the smallest gain that counts: enough was measured to say no.
        (Some(t), Some((_, high, noise)))
            if high < 1.0 / (1.0 - t.min_gain) || high < (1.0 + noise).min(1.0 / (1.0 - 4.0 * t.min_gain)) =>
        {
            Speed::NotFaster
        }
        _ => Speed::Unknown,
    };
    let ok = speed == Speed::Faster && same == Same::Same;
    let ratio = match &metric {
        Some(_) => reading.as_ref().and_then(|m| m.ratio).filter(|ratio| *ratio > 0.0).map(|ratio| 1.0 / ratio),
        None => timing.as_ref().map(|t| t.speedup),
    };
    let by = ratio.map(|ratio| format!(" {}", times(ratio))).unwrap_or_default();
    let over = timing.as_ref().and_then(|t| t.limits.as_ref()).is_some_and(|limits| limits.status == Status::Exceeded);
    let headline = match (same, speed) {
        _ if ok => match &metric {
            Some(metric) => {
                format!("Better: {} went down{by}, and the result is the same.", limits::label(metric).to_lowercase())
            }
            None => format!("Faster:{by}, and the result is the same."),
        },
        (Same::Changed, _) => match step {
            Some(step) => format!("It no longer passes: {step} failed."),
            None if fails.is_some() => "The new version fails.".into(),
            None => "The result changed.".into(),
        },
        _ if over => "Over a limit you set.".into(),
        (_, Speed::Slower) => "Slower than before.".into(),
        (_, Speed::NotFaster) => "Not faster by enough to count.".into(),
        _ => "I cannot tell.".into(),
    };
    let next = match (same, speed) {
        _ if ok => None,
        (Same::Changed, _) => Some("Correct the edit, then run check again."),
        (_, Speed::Slower | Speed::NotFaster) => Some("Undo the edit or try another cause from find."),
        _ if timing.is_some() => Some("Close other programs, give the command more work or use more --runs."),
        _ => None,
    };
    let reason = if reason.contains("output, state or exit status differs") {
        "It prints, writes or returns something else than before.".into()
    } else if let Some(how) = fails {
        // What it printed starts on a line of its own.
        words::sentence(&how.replacen(": ", ":\n", 1))
    } else if let Some(lines) = reason.strip_prefix("candidate standard error differs from original (") {
        format!("It prints something else on standard error than before: {}", lines.trim_end_matches(')'))
    } else if reason.starts_with("Baseline output") {
        "Without the edit the command prints, writes or returns something else each time, so the two versions cannot be compared. Keep times and random values out of its output, or list those lines in ignore_lines in fast.toml.".into()
    } else {
        difference(&reason).unwrap_or(reason)
    };
    Verdict {
        speed,
        result: same,
        ok,
        headline,
        reason,
        next: next.map(String::from),
        warnings: warnings(result, timing.as_ref()),
    }
}

fn warnings(result: &Value, timing: Option<&Timing>) -> Vec<String> {
    let mut warnings = Vec::new();
    let replay = &result["replay"];
    if result["status"] == "keep"
        && result["level"] == "replay"
        && let (Some(caught), Some(planted)) = (replay["caught"].as_u64(), replay["mutants"].as_u64())
        && caught < planted
    {
        warnings.push(format!(
            "The repeated calls noticed {caught} of {planted} errors planted on purpose, so they could miss a small change of the result."
        ));
    }
    if timing.is_some_and(|t| t.slower_after_trial.is_some()) {
        warnings.push(
            "The original was slower right after the new version ran. Something they share, such as a cache, may favour one of them."
                .into(),
        );
    }
    warnings.extend(result["fallback"].as_str().map(String::from));
    warnings
}

/// Whether `file` is a benchmark that loads the measured code: it decides how much work is done, so an
/// edit there can do less and print the same.
fn decides_the_work(base: &Path, file: &str) -> bool {
    let stem =
        |path: &str| Path::new(path).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let name = |path: &str| match stem(path).as_str() {
        "index" | "__init__" => Path::new(path).parent().map(|dir| stem(&dir.to_string_lossy())).unwrap_or_default(),
        name => name.to_string(),
    };
    let benchmark = Path::new(file).file_name().is_some_and(|name| languages::is_benchmark(&name.to_string_lossy()));
    if !benchmark {
        return false;
    }
    let text = paths::safe(base, file).ok().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
    let words = |line: &str| -> Vec<String> {
        line.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).map(String::from).collect()
    };
    let loaded: Vec<String> = text
        .lines()
        .map(words)
        .filter(|words| words.iter().any(|word| matches!(word.as_str(), "import" | "from" | "require")))
        .flatten()
        .collect();
    let own = profile::sources(base).unwrap_or_default();
    own.iter().any(|path| path != file && languages::of(path).is_some() && loaded.contains(&name(path)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn timing(low: f64, high: f64) -> Value {
        json!({"goal": "speed", "before": 1.0, "after": 0.5, "speedup": 2.0, "low": low, "high": high, "noise": 0.02,
            "minGain": 0.05, "samples": {"base": [1.0], "trial": [0.5], "control": [1.0]}})
    }

    #[test]
    fn a_verdict_answers_both_questions() {
        let rows = [
            (
                json!({"status": "keep", "reason": "", "timing": timing(1.8, 2.2)}),
                true,
                Speed::Faster,
                Same::Same,
                "Faster: 2.00×, and the result is the same.",
            ),
            (
                json!({"status": "rejected", "reason": "slower", "timing": timing(0.5, 0.7)}),
                false,
                Speed::Slower,
                Same::Same,
                "Slower than before.",
            ),
            (
                json!({"status": "rejected", "reason": "no", "timing": timing(0.99, 1.02)}),
                false,
                Speed::NotFaster,
                Same::Same,
                "Not faster by enough to count.",
            ),
            (
                json!({"status": "inconclusive", "reason": "no", "timing": timing(0.8, 1.4)}),
                false,
                Speed::Unknown,
                Same::Same,
                "I cannot tell.",
            ),
            (
                json!({"status": "rejected", "reason": "test failed. 1 of 3"}),
                false,
                Speed::Unknown,
                Same::Changed,
                "It no longer passes: test failed.",
            ),
            (
                json!({"status": "rejected", "reason": "stdout differs from original"}),
                false,
                Speed::Unknown,
                Same::Changed,
                "The result changed.",
            ),
            (
                json!({"status": "inconclusive", "reason": "incomplete observation"}),
                false,
                Speed::Unknown,
                Same::Unknown,
                "I cannot tell.",
            ),
        ];
        for (result, ok, speed, same, headline) in rows {
            let v = verdict(&result);
            assert_eq!((v.ok, v.speed, v.result, v.headline.as_str()), (ok, speed, same, headline), "{result}");
            // Without a comparison the reason says what to do.
            assert_eq!(v.next.is_none(), ok || same == Same::Unknown);
        }
    }

    #[test]
    fn a_change_is_told_whatever_the_times_say() {
        let of = |reason: &str, timed: bool| {
            let mut result = json!({"status": "rejected", "reason": reason});
            if timed {
                result["timing"] = timing(0.9, 1.1);
            }
            verdict(&result)
        };
        let v = of("candidate standard error differs from original (-warn: x · +warn: y)", true);
        assert_eq!((v.result, v.headline.as_str()), (Same::Changed, "The result changed."));
        assert_eq!(v.reason, "It prints something else on standard error than before: -warn: x · +warn: y");
        let v = of(
            "candidate exit status differs from original: the command failed with exit code 3: Traceback\n  a.py: 1",
            false,
        );
        assert_eq!((v.result, v.headline.as_str()), (Same::Changed, "The new version fails."));
        assert_eq!(v.reason, "The command failed with exit code 3:\nTraceback\n  a.py: 1");
    }

    #[test]
    fn with_much_noise_it_cannot_tell() {
        let mut result = json!({"status": "rejected", "reason": "", "timing": timing(0.77, 1.53)});
        result["timing"]["noise"] = json!(0.78);
        assert_eq!(verdict(&result).speed, Speed::Unknown);
    }

    #[test]
    fn a_limit_stops_a_faster_edit() {
        let mut result = json!({"status": "keep", "reason": "", "timing": timing(1.8, 2.2)});
        apply_limits(&mut result, &Options::default().with("maxTime", "100ms"));
        let v = verdict(&result);
        assert!(!v.ok);
        assert_eq!(v.headline, "Over a limit you set.");
        assert!(v.reason.starts_with("Elapsed time: up to 500.0 ms"), "{}", v.reason);
    }

    #[test]
    fn single_calls_are_repeated_only_for_functions_find_saw() {
        let symbol = |name: &str| Symbol { file: "a.py".into(), name: name.into(), line: 1 };
        let hot = |name: &str, calls| crate::find::scan::Hot {
            symbol: symbol(name),
            known: true,
            calls,
            ..Default::default()
        };
        let scan = Scan { level: Level::Replay, hot: vec![hot("f", Some(3)), hot("g", None)], ..Scan::default() };
        let changed = |rows: &[(&str, &str)], module_level| Changed {
            functions: rows
                .iter()
                .map(|(id, kind)| ChangedFunction { id: format!("a.py::{id}"), kind: (*kind).into() })
                .collect(),
            module_level,
        };
        let seen = |changed: Changed| targets(&scan, false, Some(&changed)).map(|rows| rows.len());
        assert_eq!(seen(changed(&[("f", "changed"), ("new", "added")], false)), Some(1));
        assert_eq!(seen(changed(&[("f", "changed"), ("g", "changed")], false)), None);
        assert_eq!(seen(changed(&[("f", "changed"), ("old", "removed")], false)), None);
        assert_eq!(seen(changed(&[("f", "changed")], true)), None);
    }

    #[test]
    fn a_benchmark_that_loads_the_code_decides_the_work() {
        let dir = tempfile::tempdir().unwrap();
        for (file, text) in [("bench.py", "from store import load\n"), ("store.py", ""), ("perf.py", "import time\n")] {
            std::fs::write(dir.path().join(file), text).unwrap();
        }
        git::run(dir.path(), &["init", "-q"]).unwrap();
        git::run(dir.path(), &["add", "."]).unwrap();
        assert!(decides_the_work(dir.path(), "bench.py"));
        assert!(!decides_the_work(dir.path(), "perf.py") && !decides_the_work(dir.path(), "store.py"));
    }

    #[test]
    fn files_of_a_copy_are_told_as_files_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let copies = Copies { old: dir.path().join("old"), new: dir.path().join("new") };
        std::fs::create_dir_all(copies.new.join("src")).unwrap();
        let file = copies.new.join("src").join("a.py");
        let said = in_project(&format!("File \"{}\", line 4", file.display()), &copies);
        assert_eq!(said.replace('\\', "/"), "File \"src/a.py\", line 4");
    }

    #[test]
    fn a_different_call_is_told_in_words() {
        let told = |reason: &str| super::difference(reason);
        assert_eq!(
            told("replay mismatch on shop/a.py::find, case 3 (Result at $.name)").as_deref(),
            Some("With the same input, find returns something else than before, at name.")
        );
        assert_eq!(
            told("replay mismatch on a.ts::Cart.total, case 1 (Result at $)").as_deref(),
            Some("With the same input, Cart.total returns something else than before.")
        );
        assert_eq!(told("replay mismatch on a.py::f, case 2. The original returns the same object again"), None);
    }
}
