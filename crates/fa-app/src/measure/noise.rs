//! `check --noise`: times the unchanged command again and again, then asks which gains a later `check`
//! could prove from runs like these.

use std::sync::Mutex;
use std::time::Instant;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Copy;
use crate::answer::Answer;
use crate::cli::command::{line, shown};
use crate::cli::commands::not_for;
use crate::cli::options::{Options, WORKLOAD};
use crate::engine::Engine;
use crate::problems::Problem;
use crate::show::page::{Page, Row, Tone};
use crate::store::lock::Writer;
use crate::words::{percent, seconds};
use crate::{project, worker};

const ROUNDS: u64 = 21;
const FEWEST: u64 = 8;
/// Seconds. A slow command gets fewer rounds, never fewer than `FEWEST`.
const BUDGET: u64 = 90;
/// A gain counts as provable when this share of the replayed sessions kept it.
const PROVABLE: f64 = 0.8;
/// The worker takes at most this many runs at once.
const AT_ONCE: u64 = 100;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Gain {
    gain: f64,
    /// The share of replayed sessions that called the new version faster.
    kept: f64,
    rounds: f64,
}

#[derive(Deserialize)]
struct Replayed {
    curve: Vec<Gain>,
}

pub fn run(engine: &Engine, options: &Options) -> Result<Answer> {
    let allowed: Vec<&str> = [WORKLOAD, &["noise", "noiseRounds", "budget", "session"]].concat();
    if let Some(field) = options.beyond(&allowed) {
        return Err(not_for("check --noise", field));
    }
    let _writer = Writer::take(engine.vault.home()?)?;
    let asked = match options.text("session") {
        Some(_) if options.any(WORKLOAD) => {
            return Err(Problem::input("With --session the command comes from the saved run. Leave out the command."));
        }
        Some(id) => saved(engine, id)?,
        None => options.only(WORKLOAD),
    };
    let copy = Copy::open(engine, &asked)?;
    // The warm-up also tells what a run costs with everything around it: the worker says when each starts.
    let starts = Mutex::new(Vec::new());
    let (_, warm) = copy.measure(Some(3), &|step| {
        if let (true, Ok(mut starts)) = (step.starts_with("Measuring resources"), starts.lock()) {
            starts.push(Instant::now());
        }
        (engine.progress)(&step.replace("Measuring resources", "Warming up, run"));
    })?;
    let starts = starts.into_inner().unwrap_or_default();
    let gap = match (starts.first(), starts.last()) {
        (Some(first), Some(last)) if starts.len() > 1 => (*last - *first).as_secs_f64() / (starts.len() - 1) as f64,
        _ => 0.0,
    };
    let per_run = warm.seconds.max(gap).max(0.001);
    let wanted = options.whole("noiseRounds").unwrap_or(ROUNDS);
    let budget = options.whole("budget").unwrap_or(BUDGET);
    let affordable = |rounds: &u64| 3.0 * *rounds as f64 * per_run <= budget as f64;
    let rounds = (FEWEST..=wanted).rev().find(affordable).unwrap_or(FEWEST);
    let total = 3 * rounds;
    let (mut times, mut load) = (Vec::new(), Vec::new());
    while (times.len() as u64) < total {
        let done = times.len() as u64;
        // Equal parts, so the last one is never too small for the worker.
        let parts = (total - done).div_ceil(AT_ONCE);
        let runs = (total - done).div_ceil(parts);
        let (_, series) = copy.measure(Some(runs), &|step| {
            let number = step.strip_prefix("Measuring resources ").and_then(|rest| rest.split(' ').next());
            match number.and_then(|n| n.parse::<u64>().ok()) {
                Some(n) => (engine.progress)(&format!("Timing the command, run {} of {total}", done + n)),
                None => (engine.progress)(step),
            }
        })?;
        times.extend(series.samples);
        load.extend(series.load.unwrap_or_default());
    }
    (engine.progress)("Replaying the timings");
    let mut request = json!({"op": "power", "times": times});
    if load.len() == times.len() {
        request["load"] = json!(load);
    }
    let replayed: Replayed = worker::engine(&request, engine.progress)?;
    let command =
        copy.run.argv.clone().or_else(|| project::workload_command(&engine.vault.root, asked.text("workload")));
    let command = shown(&command.map(|argv| line(&argv)).unwrap_or_default());
    let mut sorted = times.clone();
    sorted.sort_by(f64::total_cmp);
    let median = fa_stats::median(&times);
    let steps: Vec<f64> = times.windows(2).map(|pair| (pair[1] - pair[0]).abs()).collect();
    let spread = fa_stats::median(&steps) / median;
    let provable = replayed.curve.iter().find(|row| row.gain > 0.0 && row.kept >= PROVABLE);
    let top = replayed.curve.last().map_or(0.5, |row| row.gain);
    let rating = match provable.map(|row| row.gain) {
        Some(gain) if gain <= 0.05 + 1e-9 => "quiet",
        Some(gain) if gain <= 0.15 + 1e-9 => "usable",
        _ => "noisy",
    };
    let summary = match provable {
        Some(row) => format!(
            "The smallest gain that can be proven here is {}: this computer is {rating} for this command.",
            percent(row.gain)
        ),
        None => {
            format!("No gain up to {} can be proven here: this computer is {rating} for this command.", percent(top))
        }
    };

    let mut p = Page::new("");
    p.say(Tone::Plain, &command);
    let tone = match rating {
        "quiet" => Tone::Good,
        "usable" => Tone::Strong,
        _ => Tone::Bad,
    };
    p.verdict(tone, &summary);
    p.fact("Runs", format!("{}, typically {} each", times.len(), seconds(median)));
    p.fact("Variation", format!("one run differs from the next by about {}", percent(spread)));
    if rating != "quiet" {
        p.say(Tone::Plain, "Close other programs, or give the command more work, to prove smaller gains.");
    }
    let false_wins = replayed.curve.iter().find(|row| row.gain == 0.0).map_or(0.0, |row| row.kept);
    if false_wins > 0.05 {
        let text = format!(
            "With no real gain, {} of replays still said faster. Treat small wins with care.",
            percent(false_wins)
        );
        p.say(Tone::Warn, text);
    }
    if rounds < wanted {
        p.say(Tone::Quiet, format!("The {budget} s budget lowered the rounds from {wanted} to {rounds}. Raise --budget for a firmer answer."));
    }
    let rows = replayed.curve.iter().map(|row| {
        let tone = if row.kept >= PROVABLE { Tone::Good } else { Tone::Plain };
        Row::new([percent(row.gain), percent(row.kept), format!("{:.1}", row.rounds)]).tone(tone)
    });
    p.table(&["Real gain", "Seen as faster", "Rounds needed"], rows);
    let data = json!({
        "command": command,
        "runs": times.len(),
        "rounds": rounds,
        "medianSeconds": median,
        "minSeconds": sorted.first(),
        "maxSeconds": sorted.last(),
        "spread": spread,
        "smallestGain": provable.map(|row| row.gain),
        "rating": rating,
        "falseWins": false_wins,
        "curve": replayed.curve,
        "samples": times,
    });
    Ok(Answer { summary, pages: vec![p], data: vec![("noise", data)], ..Answer::of("check") })
}

/// The command of a saved run, chosen the way `find` chose it.
fn saved(engine: &Engine, id: &str) -> Result<Options> {
    let session = engine.vault.load(Some(id))?;
    let request: Options = match &session.request {
        Value::Object(map) => Options(map.clone()),
        _ => Options::default(),
    };
    if request.has("scenario") {
        return Err(Problem::input(format!(
            "Run {id} measured a local service. check --noise times a command, not a service."
        )));
    }
    Ok(request.only(WORKLOAD))
}
