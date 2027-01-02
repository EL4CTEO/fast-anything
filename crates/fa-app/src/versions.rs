//! Runs a command on two versions of the project, in turns, and says whether the later one got worse.
//! `compare --base`, the search for a commit and the check of a pull request all ask here.

use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::check::{Reading, Timing, drop_empty};
use crate::limits::{Unit, label};
use crate::options::Options;
use crate::project::Execution;
use crate::revisions::{self, short};
use crate::vault::Vault;
use crate::words::percent_1;
use crate::{Progress, dependencies, environment, worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Within its limit, for sure.
    Pass,
    /// Over its limit, for sure.
    Worse,
    Unclear,
    /// The two versions do not give the same result.
    Changed,
}

impl State {
    /// What many answers come to together: the worst one counts.
    pub fn all(states: impl IntoIterator<Item = State>) -> State {
        let order = |state: &State| match state {
            State::Pass => 0,
            State::Unclear => 1,
            State::Worse => 2,
            State::Changed => 3,
        };
        states.into_iter().max_by_key(order).unwrap_or(State::Unclear)
    }
}

/// Why nothing could be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Block {
    Packages,
    Environment,
    Unstable,
    Unchanged,
    Execution,
}

/// The change of time or of one resource.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub metric: String,
    pub unit: Unit,
    /// The growth that is allowed. Without one the row only informs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    pub state: State,
    pub before: f64,
    pub after: f64,
    /// The growth, and between what it lies. 0.05 is 5% more.
    pub change: f64,
    pub low: f64,
    pub high: f64,
    /// How much the earlier version differs from itself.
    pub noise: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Compared {
    pub candidate: String,
    pub state: State,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<Block>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Row>,
    pub runs: usize,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub observed: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub tests: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
}

/// How much time and each resource may grow. `time` can come from the budget in fast.toml.
#[derive(Debug, Clone, Default)]
pub struct Allowed {
    pub time: Option<f64>,
    pub others: Vec<(String, f64)>,
}

/// What to run on both versions.
#[derive(Debug)]
pub struct Job<'a> {
    pub root: &'a Path,
    /// The fast.toml that counts for both.
    pub config: String,
    pub execution: Execution,
    pub workload: Option<String>,
    pub runs: Option<u64>,
    pub timeout: Option<u64>,
    pub allowed: Allowed,
    /// Two versions with the same sources say nothing. A search meets them, and there they pass.
    pub same_is_pass: bool,
}

/// Compares the commit `base` with the commit `later`, or with the files as they are now.
pub fn compare(vault: &Vault, job: &Job, base: &str, later: Option<&str>, progress: Progress) -> Result<Compared> {
    let name = later.map_or("your files", short);
    progress(&format!("Copying {} and {name}", short(base)));
    let (id, state, taken) = match later {
        None => {
            let taken = vault.snapshot(progress)?;
            (taken.id.clone(), taken.state.clone(), Some(taken))
        }
        Some(_) => {
            let (id, state) = vault.reserve()?;
            (id, state, None)
        }
    };
    let done = pair(job, base, later, &state, taken.map(|taken| (taken.base, taken.modules)), progress);
    // Nothing refers to the two copies. One that cannot be removed must not hide the answer.
    let _ = vault.discard(&id);
    done
}

fn pair(
    job: &Job,
    base: &str,
    later: Option<&str>,
    state: &Path,
    now: Option<(std::path::PathBuf, Vec<String>)>,
    progress: Progress,
) -> Result<Compared> {
    let candidate = later.unwrap_or("your files").to_string();
    let blocked = |block, state, reason: &str| Compared {
        candidate: candidate.clone(),
        state,
        reason: reason.into(),
        block: Some(block),
        rows: Vec::new(),
        runs: 0,
        observed: Value::Null,
        tests: Value::Null,
        checks: Vec::new(),
    };
    let old = state.join("reference");
    let (new, new_files, modules) = match now {
        Some((tree, modules)) => (tree.clone(), revisions::files(&tree)?, Some(modules)),
        None => {
            let new = state.join("candidate");
            let files = revisions::copy(job.root, &candidate, &new, None)?;
            (new, files, None)
        }
    };
    let old_files = revisions::copy(job.root, base, &old, later.is_none().then_some((&new, &new_files)))?;
    if old_files == new_files {
        let state = if job.same_is_pass { State::Pass } else { State::Unclear };
        return Ok(blocked(Block::Unchanged, state, "The two versions have the same source files."));
    }
    if environment::shared(job.root).is_some() {
        return Ok(blocked(
            Block::Environment,
            State::Unclear,
            "Python loads this project from its own folder (an editable install), so both versions would run the same code. Use an environment without one.",
        ));
    }
    if revisions::other_packages((&old, &old_files), (&new, &new_files)) {
        return Ok(blocked(
            Block::Packages,
            State::Unclear,
            "The two versions ask for different packages, and only one set is installed.",
        ));
    }
    let mount = |tree: &Path, files: &revisions::Files| -> Result<Vec<String>> {
        let folders = dependencies::folders(job.root, &files.keys().cloned().collect::<Vec<_>>());
        dependencies::mount(job.root, tree, &folders)?;
        Ok(folders)
    };
    let mut links = mount(&old, &old_files)?;
    links.extend(if let Some(modules) = modules { modules } else { mount(&new, &new_files)? });
    links.sort_unstable();
    links.dedup();
    let run = &job.execution;
    // The worker measures every resource. The goal only makes it wait until that one is clear as well.
    let goal = job.allowed.others.first().map(|(metric, _)| metric.as_str());
    let graphics = job.allowed.others.iter().any(|(metric, _)| matches!(metric.as_str(), "gpu" | "vram"));
    let mut request = json!({
        "op": "guard", "whole": true, "graphics": graphics, "goal": goal,
        "base": old, "candidate": new, "state": state,
        "guardConfig": job.config, "guardTimeout": job.timeout,
        "argv": run.argv, "workload": job.workload, "runs": job.runs, "slowdown": job.allowed.time,
        "jsLinks": links, "jsBuild": run.build, "jsCheck": run.typecheck, "test": run.test,
    });
    drop_empty(&mut request);
    let result: Value = worker::engine(&request, &|step| progress(&format!("{} · {step}", short(&candidate))))?;
    let reason = result["reason"].as_str().unwrap_or_default();
    let mut compared = match result["status"].as_str() {
        Some("mismatch") => {
            let reason = "The later version prints, writes or returns something else than the earlier one.";
            Compared { block: None, ..blocked(Block::Execution, State::Changed, reason) }
        }
        Some("inconclusive") => blocked(Block::Unstable, State::Unclear, reason),
        _ => {
            let timing = Timing::of(&result).context("The engine gave no timings.")?;
            let time = job.allowed.time.or(result["maxRegression"].as_f64()).unwrap_or(0.05);
            let rows = rows(&timing, &result["timing"], time, &job.allowed.others)?;
            let limited = rows.iter().filter(|row| row.limit.is_some());
            let state = State::all(limited.clone().map(|row| row.state));
            let first = limited.clone().find(|row| row.state == state);
            let reason = first.map(|row| row.reason.clone()).unwrap_or_default();
            let runs = timing.samples.base.len();
            Compared { block: None, rows, runs, ..blocked(Block::Execution, state, &reason) }
        }
    };
    compared.observed = result["observed"].clone();
    compared.tests = result["testCounts"].clone();
    compared.checks = serde_json::from_value(result["checks"].clone()).unwrap_or_default();
    Ok(compared)
}

/// Where a growth between two bounds stands. The bounds are earlier / later, as the engine gives them.
fn stands(low: f64, high: f64, noise: f64, limit: f64) -> State {
    if 1.0 / high > 1.0 + limit.max(noise) {
        State::Worse
    } else if 1.0 / low <= 1.0 + limit && (noise <= limit || low > 1.0 + noise) {
        State::Pass
    } else {
        State::Unclear
    }
}

fn row(metric: &str, r: &Reading, limit: Option<f64>) -> Option<Row> {
    let good = |n: f64| n.is_finite() && n > 0.0;
    let (low, high, noise) = (r.low?, r.high?, r.noise?);
    let sides = [&r.samples.base, &r.samples.trial, &r.samples.control];
    let complete =
        sides.iter().all(|side| side.len() >= 3 && side.len() == sides[0].len() && side.iter().all(|n| good(*n)));
    if ![low, high, noise, r.before, r.after].into_iter().all(good) || high < low || !complete {
        return None;
    }
    let change = r.after / r.before - 1.0;
    // One tick of the clock can be most of a very short reading.
    let least = match metric {
        "cpu" => 0.05,
        "gpu" => 5.0,
        _ => 0.0,
    };
    let brief = r.before.max(r.after) < least;
    let state = if brief { State::Unclear } else { stands(low, high, noise, limit.unwrap_or(0.0)) };
    let (name, most) = (label(metric), limit.map(percent_1).unwrap_or_default());
    let reason = match state {
        _ if limit.is_none() => String::new(),
        State::Worse => format!("{name} grew by {}, over the limit of {most}.", percent_1(change)),
        State::Pass => format!("{name} stays within the limit of {most}."),
        _ if brief => format!("{name} is too short to judge. Repeat more work in each run."),
        _ if noise > limit.unwrap_or(0.0) => format!(
            "{name}: the earlier version differs from itself by {}, more than the limit of {most}. Give each run more work, or use more --runs.",
            percent_1(noise)
        ),
        _ => format!(
            "{name}: the change lies between {} and {}, on both sides of the limit of {most}. Use more --runs.",
            signed(1.0 / high - 1.0),
            signed(1.0 / low - 1.0)
        ),
    };
    let row = Row {
        metric: metric.into(),
        unit: r.unit,
        limit,
        state,
        before: r.before,
        after: r.after,
        change,
        low: 1.0 / high - 1.0,
        high: 1.0 / low - 1.0,
        noise,
        reason,
    };
    Some(row)
}

fn rows(timing: &Timing, raw: &Value, time: f64, others: &[(String, f64)]) -> Result<Vec<Row>> {
    let elapsed = Reading {
        unit: Unit::Seconds,
        before: timing.before,
        after: timing.after,
        ratio: None,
        low: Some(timing.low),
        high: Some(timing.high),
        noise: Some(timing.noise),
        samples: timing.samples.clone(),
    };
    let mut first = row("elapsed", &elapsed, Some(time)).context("Too few usable timings.")?;
    if first.state == State::Unclear && raw["drawn"] == true {
        // Runs taken seconds apart can answer where a busy computer widens the interval of the whole session.
        let s = &timing.samples;
        let load: Option<[Vec<f64>; 3]> = ["base", "trial", "control"]
            .map(|side| serde_json::from_value(raw["load"][side].clone()).ok())
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .and_then(|sides| sides.try_into().ok());
        let rounds = fa_stats::slowdown_by_rounds([&s.base, &s.trial, &s.control], load.as_ref(), time);
        let (state, reason) = match rounds {
            Some(fa_core::proof::Standing::Slower) if first.change > time => {
                (State::Worse, format!("Slower by more than {} in nearly every round of runs.", percent_1(time)))
            }
            Some(fa_core::proof::Standing::Same) if first.change <= time => {
                (State::Pass, format!("Within the limit of {} in nearly every round of runs.", percent_1(time)))
            }
            _ => (first.state, first.reason),
        };
        (first.state, first.reason) = (state, reason);
    }
    let mut rows = vec![first];
    for metric in ["memory", "cpu", "gpu", "vram"] {
        let limit = others.iter().find(|(name, _)| name == metric).map(|(_, limit)| *limit);
        let reading = timing.reading(metric);
        match (reading.as_ref().and_then(|reading| row(metric, reading, limit)), limit) {
            (Some(row), _) => rows.push(row),
            (None, Some(_)) => {
                rows.push(missing(metric, limit, reading.as_ref().map(|reading| reading.unit), reading.is_some()));
            }
            (None, None) => {}
        }
    }
    Ok(rows)
}

fn metric_unit(metric: &str) -> Unit {
    match metric {
        "elapsed" | "cpu" => Unit::Seconds,
        "gpu" => Unit::Milliseconds,
        _ => Unit::Bytes,
    }
}

/// `brief` when it was read and some run was too short for it.
fn missing(metric: &str, limit: Option<f64>, unit: Option<Unit>, brief: bool) -> Row {
    let direct = if matches!(metric, "gpu" | "vram") { " Start the GPU program directly, for longer." } else { "" };
    Row {
        metric: metric.into(),
        unit: unit.unwrap_or_else(|| metric_unit(metric)),
        limit,
        state: State::Unclear,
        before: 0.0,
        after: 0.0,
        change: 0.0,
        low: 0.0,
        high: 0.0,
        noise: 0.0,
        reason: if brief {
            format!("{} is too short to measure here. Repeat more work in each run.", label(metric))
        } else {
            format!("{} could not be read.{direct}", label(metric))
        },
    }
}

/// `+12.0%`, `-3.4%`
pub fn signed(change: f64) -> String {
    format!("{}{}", if change > 0.0 { "+" } else { "" }, percent_1(change))
}

impl Allowed {
    /// The limits of `compare --base`: time, and the resource in `--goal`.
    pub fn read(options: &Options) -> Result<Allowed> {
        let goal = options.text("goal").filter(|goal| *goal != "speed");
        ensure!(goal.is_some() || !options.has("growth"), "Use --max-growth with --goal memory, cpu, gpu or vram.");
        let growth = options.number("growth").unwrap_or(0.05);
        Ok(Allowed {
            time: options.number("slowdown"),
            others: goal.map(|goal| (goal.to_string(), growth)).into_iter().collect(),
        })
    }
}

impl Compared {
    pub fn json(&self) -> Map<String, Value> {
        json!(self).as_object().cloned().unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::check::Samples;

    #[test]
    fn a_growth_is_worse_only_past_limit_and_noise() {
        for (low, high, noise, limit, state) in [
            (0.70, 0.80, 0.02, 0.05, State::Worse),
            (0.90, 0.94, 0.10, 0.05, State::Unclear),
            (0.98, 1.02, 0.02, 0.05, State::Pass),
            (0.98, 1.02, 0.08, 0.05, State::Unclear),
            (1.20, 1.30, 0.08, 0.05, State::Pass),
            (0.90, 1.10, 0.02, 0.05, State::Unclear),
        ] {
            assert_eq!(stands(low, high, noise, limit), state, "{low} {high} {noise} {limit}");
        }
    }

    #[test]
    fn the_worst_answer_counts() {
        assert_eq!(State::all([State::Pass, State::Worse, State::Unclear]), State::Worse);
        assert_eq!(State::all([State::Worse, State::Changed]), State::Changed);
        assert_eq!(State::all([]), State::Unclear);
    }

    #[test]
    fn a_reason_has_its_numbers() {
        let side = vec![1.0, 1.0, 1.0];
        let reading = |unit, before, after: f64| Reading {
            unit,
            before,
            after,
            ratio: None,
            low: Some(before / after * 0.99),
            high: Some(before / after * 1.01),
            noise: Some(0.01),
            samples: Samples { base: side.clone(), trial: side.clone(), control: side.clone() },
        };
        let slower = row("elapsed", &reading(Unit::Seconds, 1.0, 1.5), Some(0.05)).unwrap();
        assert_eq!(
            (slower.state, slower.reason.as_str()),
            (State::Worse, "Elapsed time grew by 50.0%, over the limit of 5.0%.")
        );
        let brief = row("cpu", &reading(Unit::Seconds, 0.01, 0.03), Some(0.05)).unwrap();
        assert_eq!(brief.state, State::Unclear);
    }

    #[test]
    fn missing_rows_preserve_metric_units() {
        let samples = json!({ "base": [1.0, 1.0, 1.0], "trial": [1.0, 1.0, 1.0], "control": [1.0, 1.0, 1.0] });
        let timing = Timing::of(&json!({
            "timing": {
                "before": 1.0,
                "after": 1.0,
                "speedup": 1.0,
                "low": 0.99,
                "high": 1.01,
                "noise": 0.01,
                "samples": samples,
                "resources": {
                    "cpu": {
                        "unit": "seconds",
                        "before": 0.01,
                        "after": 0.01,
                        "ratio": null,
                        "low": null,
                        "high": null,
                        "noise": null,
                        "samples": { "base": [], "trial": [], "control": [] },
                    },
                    "gpu": {
                        "unit": "milliseconds",
                        "before": 1.0,
                        "after": 1.0,
                        "ratio": null,
                        "low": null,
                        "high": null,
                        "noise": null,
                        "samples": { "base": [], "trial": [], "control": [] },
                    },
                    "vram": {
                        "unit": "bytes",
                        "before": 1024.0,
                        "after": 1024.0,
                        "ratio": null,
                        "low": null,
                        "high": null,
                        "noise": null,
                        "samples": { "base": [], "trial": [], "control": [] },
                    }
                }
            }
        }))
        .unwrap();
        let others = vec![
            ("memory".to_string(), 0.05),
            ("cpu".to_string(), 0.05),
            ("gpu".to_string(), 0.05),
            ("vram".to_string(), 0.05),
        ];
        let out = rows(&timing, &json!({}), 0.05, &others).unwrap();
        assert_eq!(out.len(), 5);

        let find = |metric: &str| out.iter().find(|r| r.metric == metric).unwrap();
        assert_eq!(find("memory").unit, Unit::Bytes);
        assert_eq!(find("memory").reason, "Peak memory could not be read.");

        assert_eq!(find("cpu").unit, Unit::Seconds);
        assert_eq!(find("cpu").reason, "CPU time is too short to measure here. Repeat more work in each run.");

        assert_eq!(find("gpu").unit, Unit::Milliseconds);
        assert_eq!(find("gpu").reason, "GPU engine time is too short to measure here. Repeat more work in each run.");

        assert_eq!(find("vram").unit, Unit::Bytes);
        assert_eq!(find("vram").reason, "Video memory is too short to measure here. Repeat more work in each run.");

        // Also check unread cpu and gpu rows (no resource entry at all).
        let empty_timing = Timing::of(&json!({
            "timing": {
                "before": 1.0,
                "after": 1.0,
                "speedup": 1.0,
                "low": 0.99,
                "high": 1.01,
                "noise": 0.01,
                "samples": samples,
                "resources": {}
            }
        }))
        .unwrap();
        let unread = rows(&empty_timing, &json!({}), 0.05, &others).unwrap();
        let find_unread = |metric: &str| unread.iter().find(|r| r.metric == metric).unwrap();
        assert_eq!(find_unread("memory").unit, Unit::Bytes);
        assert_eq!(find_unread("cpu").unit, Unit::Seconds);
        assert_eq!(find_unread("cpu").reason, "CPU time could not be read.");
        assert_eq!(find_unread("gpu").unit, Unit::Milliseconds);
        assert_eq!(
            find_unread("gpu").reason,
            "GPU engine time could not be read. Start the GPU program directly, for longer."
        );
        assert_eq!(find_unread("vram").unit, Unit::Bytes);
        assert_eq!(
            find_unread("vram").reason,
            "Video memory could not be read. Start the GPU program directly, for longer."
        );
    }
}
