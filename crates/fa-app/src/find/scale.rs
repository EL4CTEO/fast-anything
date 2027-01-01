//! `find --sizes`: measures a command at several input sizes in one private copy and fits a·n^k to the
//! whole run and to each function. A label is given only when the whole uncertainty range fits it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use serde::Serialize;
use serde_json::json;

use crate::answer::Answer;
use crate::cli::commands::not_for;
use crate::cli::options::Options;
use crate::engine::{Engine, selected};
use crate::find::libraries;
use crate::find::scan::Scan;
use crate::problems::Problem;
use crate::project::{self, Execution};
use crate::show::page::{Page, Row, Tone};
use crate::store::lock::Writer;
use crate::store::session::Session;
use crate::store::vault::Taken;
use crate::words::{self, percent, plural, seconds};

const MARKER: &str = "{n}";
/// How much one time differs from the next on a busy computer, as a share.
const NOISE: f64 = 0.1;
/// A function's time is a count of samples, so a count of n adds a variance of 1/n. This is the spacing
/// of the samples when a profile does not say, and the finest one that is believed.
const TICK: f64 = 0.0025;
const FINEST: f64 = 0.0002;
/// Seen in fewer samples than this, a function is mostly luck.
const ENOUGH: f64 = 10.0;
/// Above this, growth is more than linear.
const STEEP: f64 = 1.15;
/// The lower edge of each band of exponents.
const BANDS: &[(f64, &str)] = &[
    (f64::NEG_INFINITY, "flat"),
    (0.3, "sublinear"),
    (0.85, "linear"),
    (STEEP, "superlinear"),
    (1.8, "quadratic"),
    (2.2, "above quadratic"),
    (2.6, "cubic or worse"),
];

#[derive(Debug, Clone, Copy, Serialize)]
struct Growth {
    exponent: f64,
    /// Two standard errors either side.
    low: f64,
    high: f64,
    label: &'static str,
}

impl Growth {
    fn text(self) -> String {
        format!("n^{:.2} ({:.2}–{:.2})", self.exponent, self.low, self.high)
    }
}

/// The band of the middle exponent, kept only when the whole range sits in it, give or take a little.
fn label(exponent: f64, low: f64, high: f64) -> &'static str {
    let at = BANDS.iter().rposition(|(from, _)| exponent >= from - 1e-9).unwrap_or(0);
    let (from, name) = BANDS[at];
    let to = BANDS.get(at + 1).map_or(f64::INFINITY, |next| next.0);
    if low >= from - 0.25 - 1e-9 && high <= to + 0.25 + 1e-9 { name } else { "unclear" }
}

/// Fits seconds = a·n^k on log-log axes. The exponent is the middle one of the slopes between every two
/// sizes (Theil-Sen), so one odd point cannot move it far. Points that sit far from the line widen the
/// range. `samples` is the spacing of the samples each time was counted from, or 0.
fn fit(sizes: &[u64], times: &[f64], samples: &[f64]) -> Option<Growth> {
    let points: Vec<(f64, f64, f64)> = sizes
        .iter()
        .zip(times)
        .zip(samples)
        .filter(|((_, time), _)| **time > 0.0)
        .map(|((n, time), sample)| ((*n as f64).ln(), time.ln(), NOISE * NOISE + sample / time))
        .collect();
    if points.len() < 3 {
        return None;
    }
    let slopes: Vec<f64> = points
        .iter()
        .enumerate()
        .flat_map(|(at, a)| points[at + 1..].iter().map(move |b| (b.1 - a.1) / (b.0 - a.0)))
        .collect();
    let exponent = fa_stats::median(&slopes);
    let base = fa_stats::median(&points.iter().map(|p| p.1 - exponent * p.0).collect::<Vec<_>>());
    let total: f64 = points.iter().map(|p| 1.0 / p.2).sum();
    let mean: f64 = points.iter().map(|p| p.0 / p.2).sum::<f64>() / total;
    let spread: f64 = points.iter().map(|p| (p.0 - mean).powi(2) / p.2).sum();
    let misfit: f64 = points.iter().map(|p| (p.1 - base - exponent * p.0).powi(2) / p.2).sum();
    let margin = 2.0 * (misfit / (points.len() - 2) as f64).max(1.0).sqrt() / spread.sqrt();
    let (low, high) = (exponent - margin, exponent + margin);
    Some(Growth { exponent, low, high, label: label(exponent, low, high) })
}

#[derive(Debug, Serialize)]
struct Function {
    id: String,
    seconds: Vec<f64>,
    share: Vec<f64>,
    #[serde(flatten)]
    growth: Growth,
    /// Steep, sampled well enough and heavy: fit to be named.
    #[serde(skip)]
    named: bool,
    /// Its share of the run at ten times the largest size, lowest and highest.
    #[serde(skip_serializing_if = "Option::is_none", rename = "shareAt10x")]
    ahead: Option<(f64, f64)>,
}

#[derive(Debug, Serialize)]
struct Whole {
    seconds: Vec<f64>,
    /// Whether the time rose with n by more than two runs of one size differ.
    rises: bool,
    #[serde(flatten)]
    growth: Growth,
}

#[derive(Debug, Serialize)]
struct Report {
    sizes: Vec<u64>,
    command: Vec<String>,
    program: Whole,
    /// The function to name is the first one, when one can be named.
    functions: Vec<Function>,
    unfitted: Vec<String>,
    warnings: Vec<String>,
}

/// The command and the sizes, refused before any project code runs when they cannot give a fit.
fn request(options: &Options) -> Result<(Vec<String>, Vec<u64>)> {
    let argv = options.words("argv");
    let example = r#"such as fast find --sizes 2000,4000,8000 -- node bench.mjs "{n}""#;
    // PowerShell turns an unquoted {n} into a script block, which arrives as -encodedCommand.
    if argv.iter().any(|part| part.eq_ignore_ascii_case("-encodedCommand")) {
        return Err(Problem::input(format!(
            "PowerShell turned {{n}} into a script block. Put it in quotes, {example}."
        )));
    }
    if !argv.iter().any(|part| part.contains(MARKER)) {
        return Err(Problem::input(format!("Write {{n}} in the command where the input size goes, {example}.")));
    }
    let mut sizes: Vec<u64> =
        options.0.get("sizes").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_u64()).collect();
    sizes.sort_unstable();
    sizes.dedup();
    if sizes.len() < 3 {
        return Err(Problem::input("Give at least 3 different sizes, such as --sizes 2000,4000,8000."));
    }
    if sizes[sizes.len() - 1] < 4 * sizes[0] {
        return Err(Problem::input(
            "Spread the --sizes further apart: the largest must be at least 4 times the smallest, such as 2000,4000,8000.",
        ));
    }
    Ok((argv, sizes))
}

pub fn find(engine: &Engine, options: &Options) -> Result<Answer> {
    if let Some(field) = options.beyond(&["argv", "sizes", "noInfer"]) {
        return Err(not_for("find --sizes", field));
    }
    let (argv, sizes) = request(options)?;
    let _writer = Writer::take(engine.vault.home()?)?;
    let root = &engine.vault.root;
    let run = selected(root, options, false)?;
    (engine.progress)("Copying the project");
    let start = Instant::now();
    let taken = engine.vault.snapshot(engine.progress)?;
    let rust = project::needs_cargo(root, &run, None);
    if rust {
        libraries::lend(engine.vault.home()?, &taken.base);
    }
    let measured = measure(engine, &taken, &run, options, &argv, &sizes, start.elapsed());
    let (runs, session) = match measured {
        Ok(done) => done,
        Err(error) => {
            let _ = engine.vault.discard(&taken.id);
            return Err(error);
        }
    };
    if rust {
        libraries::keep(engine.vault.home()?, &taken.base);
    }
    let report = report(sizes, argv, &runs);
    engine.vault.save(&session)?;
    let mut answer = engine.found(&session)?;
    answer.summary = summary(&report);
    answer.pages.push(page(&report, &answer.summary));
    answer.data.push(("scale", json!(report)));
    Ok(answer)
}

/// Every size once, then the smallest and the largest again: two runs of one size show how much a run
/// varies here. The faster run of the largest size is saved, for `explain` and `check`.
fn measure(
    engine: &Engine,
    taken: &Taken,
    run: &Execution,
    options: &Options,
    argv: &[String],
    sizes: &[u64],
    copied: Duration,
) -> Result<(Vec<Vec<Scan>>, Session)> {
    // Counting calls costs time and is not needed. Some languages have only the full profile.
    let mut quick = true;
    let mut one = |size: u64, step: String| -> Result<(Session, Scan)> {
        let sized: Vec<String> = argv.iter().map(|part| part.replace(MARKER, &size.to_string())).collect();
        let progress = |text: &str| (engine.progress)(&format!("{text} · n = {size}, {step}"));
        loop {
            let mut asked = options.clone().with("argv", sized.clone());
            if quick {
                asked.set("quick", true);
            }
            let mut run = run.clone();
            run.argv = Some(sized.clone());
            match engine.profile(taken, &mut run, &asked, copied, &progress) {
                Ok(session) => {
                    let scan = crate::engine::read(&session)?;
                    return Ok((session, scan));
                }
                Err(error) if quick && format!("{error:#}").contains("--quick requires") => quick = false,
                Err(error) => return Err(anyhow!("At n = {size}: {error:#}")),
            }
        }
    };
    let mut runs = Vec::new();
    let mut saved = None;
    for (at, &size) in sizes.iter().enumerate() {
        let (session, scan) = one(size, format!("size {} of {}", at + 1, sizes.len()))?;
        runs.push(vec![scan]);
        saved = Some(session);
    }
    for at in [0, sizes.len() - 1] {
        let (session, scan) = one(sizes[at], "once more".into())?;
        if at > 0 && scan.seconds < runs[at][0].seconds {
            saved = Some(session);
        }
        runs[at].push(scan);
    }
    Ok((runs, saved.context("No size was measured.")?))
}

/// What one profile charges to each function: its own time, or with what it called outside the project,
/// such as a sort, whose time grows with that function's input.
fn charges(scan: &Scan) -> BTreeMap<String, (f64, f64)> {
    let mut rows = BTreeMap::new();
    for hot in &scan.hot {
        let row: &mut (f64, f64) = rows.entry(hot.symbol.id()).or_default();
        let time = hot.own.max(hot.charged.unwrap_or(0.0));
        row.0 += time;
        row.1 += match scan.profile_seconds {
            Some(whole) if time > hot.own && whole > 0.0 => (time / whole).min(1.0),
            _ => hot.share,
        };
    }
    rows
}

struct Times {
    seconds: Vec<f64>,
    share: Vec<f64>,
    samples: Vec<f64>,
    /// Sizes where one of the two runs saw it often and the other not at all.
    lost: Vec<usize>,
}

/// The times of each function at each size. Two runs of a size are averaged, and how far apart they are
/// counts as noise of that point.
fn functions(runs: &[Vec<Scan>], spacing: &[f64]) -> BTreeMap<String, Times> {
    let mut rows = BTreeMap::new();
    for (at, scans) in runs.iter().enumerate() {
        let charged: Vec<_> = scans.iter().map(charges).collect();
        let whole: f64 = scans.iter().filter_map(|scan| scan.profile_seconds).sum();
        let ids: std::collections::BTreeSet<&String> = charged.iter().flat_map(BTreeMap::keys).collect();
        for id in ids {
            let row = rows.entry(id.clone()).or_insert_with(|| Times {
                seconds: vec![0.0; runs.len()],
                share: vec![0.0; runs.len()],
                samples: spacing.to_vec(),
                lost: Vec::new(),
            });
            let each: Vec<(f64, f64)> = charged.iter().map(|one| one.get(id).copied().unwrap_or_default()).collect();
            let sum: f64 = each.iter().map(|one| one.0).sum();
            row.seconds[at] = sum / each.len() as f64;
            row.share[at] = match each[..] {
                [(_, share)] => share,
                _ if whole > 0.0 => sum / whole,
                _ => each[0].1,
            };
            if let [(a, _), (b, _)] = each[..] {
                row.samples[at] = spacing[at].max((a - b).powi(2) / (2.0 * sum.max(f64::MIN_POSITIVE)));
                if (a == 0.0 || b == 0.0) && sum >= ENOUGH * spacing[at] {
                    row.lost.push(at);
                }
            }
        }
    }
    rows
}

/// The sizes where a function took no time although it had to show: next to a smaller size where it was
/// seen often, or to a larger one where even n^4 growth leaves it visible. A line through the other sizes
/// would be a claim about a function that does not follow one.
fn missing(sizes: &[u64], row: &Times, spacing: &[f64]) -> Vec<u64> {
    let gone = |at: usize| {
        if row.seconds[at] > 0.0 {
            return row.lost.contains(&at);
        }
        let need = ENOUGH * spacing[at];
        let below = row.seconds[..at].iter().rev().find(|time| **time > 0.0);
        let above = (at + 1..sizes.len()).find(|&later| row.seconds[later] > 0.0);
        below.is_some_and(|time| *time >= need)
            || above.is_some_and(|later| row.seconds[later] * (sizes[at] as f64 / sizes[later] as f64).powi(4) >= need)
    };
    (0..sizes.len()).filter(|&at| gone(at)).map(|at| sizes[at]).collect()
}

/// A function with no name of its own is shown with its file.
fn short(id: &str) -> String {
    let (file, name) = id.rsplit_once("::").unwrap_or(("", id));
    let nameless = matches!(name, "<module>" | "(module)" | "(anonymous)" | "<lambda>");
    if nameless { format!("{}::{name}", file.rsplit('/').next().unwrap_or(file)) } else { name.to_string() }
}

fn report(sizes: Vec<u64>, command: Vec<String>, runs: &[Vec<Scan>]) -> Report {
    let count = sizes.len();
    // The faster clean time: a cold first run is dropped.
    let wall: Vec<f64> =
        runs.iter().map(|scans| scans.iter().map(|s| s.seconds).fold(f64::INFINITY, f64::min)).collect();
    let apart: Vec<(usize, f64, f64)> = runs
        .iter()
        .enumerate()
        .filter(|(_, scans)| scans.len() > 1)
        .map(|(at, scans)| (at, scans[0].seconds, scans[1].seconds))
        .collect();
    let gap = apart.iter().map(|(_, a, b)| (a / b).ln().abs()).fold(f64::INFINITY, f64::min);
    let gap = if gap.is_finite() { gap } else { 0.0 };
    let rises = (wall[count - 1] / wall[0]).ln() > 1.5f64.ln().max(1.5 * gap);
    let spacing: Vec<f64> = runs
        .iter()
        .map(|scans| scans.iter().filter_map(|s| s.interval).fold(0.0, f64::max))
        .map(|interval| if interval > 0.0 { interval.max(FINEST) } else { TICK })
        .collect();
    let mut program = fit(&sizes, &wall, &vec![0.0; count]).unwrap_or(Growth {
        exponent: 0.0,
        low: 0.0,
        high: 0.0,
        label: "unclear",
    });

    // Other output can mean another code path, so those profiles are not compared.
    let changed = |name: &str| {
        let sizes = sizes.iter().zip(runs);
        let other = sizes.filter(|(_, scans)| scans.iter().any(|s| s.stdout_checks.get(name) == Some(&false)));
        other.map(|(n, _)| n.to_string()).collect::<Vec<_>>()
    };
    let mut warnings = Vec::new();
    let unstable = changed("baseline");
    if !unstable.is_empty() {
        program.label = "unclear";
        warnings.push(format!(
            "The output changed between two runs at n = {}. Give the command a result that does not change from run to run.",
            words::list(&unstable)
        ));
    }
    let altered = changed("profile");
    if !altered.is_empty() {
        warnings.push(format!(
            "The output changed under the profiler at n = {}, so only the times of the whole run are used.",
            words::list(&altered)
        ));
    }
    let comparable = unstable.is_empty() && altered.is_empty();
    let rows = if comparable { functions(runs, &spacing) } else { BTreeMap::new() };

    let mut fitted: Vec<(f64, Function)> = Vec::new();
    let mut small = Vec::new();
    let mut broken = Vec::new();
    for (id, row) in &rows {
        let gone = missing(&sizes, row, &spacing);
        if !gone.is_empty() {
            let at: Vec<String> = gone.iter().map(u64::to_string).collect();
            broken.push(format!("{} at n = {}", short(id), words::list(&at)));
        }
        let Some(mut growth) = fit(&sizes, &row.seconds, &row.samples) else {
            if gone.is_empty() && row.seconds.iter().any(|time| *time > 0.0) {
                small.push(short(id));
            }
            continue;
        };
        if !gone.is_empty() {
            growth.label = "unclear";
        }
        let seen = |at: usize| row.seconds[at] >= 4.0 * row.samples[at];
        let named = gone.is_empty()
            && (0..count).filter(|&at| seen(at)).count() >= 3
            && seen(count - 1)
            && growth.high - growth.low <= 1.0
            && growth.low > STEEP;
        // What it could cost at ten times the largest size, by the low end of its range.
        let last = row.seconds.iter().rposition(|time| *time > 0.0).unwrap_or(0);
        let ratio = 10.0 * sizes[count - 1] as f64 / sizes[last] as f64;
        let weight = row.seconds[last] * ratio.powf(growth.low.max(0.0));
        let share: Vec<f64> = row.share.iter().map(|share| share.min(1.0)).collect();
        fitted.push((
            weight,
            Function { id: id.clone(), seconds: row.seconds.clone(), share, growth, named, ahead: None },
        ));
    }
    fitted.sort_by(|a, b| (b.1.named, b.0).partial_cmp(&(a.1.named, a.0)).unwrap_or(std::cmp::Ordering::Equal));
    let mut listed: Vec<Function> = fitted.into_iter().map(|(_, function)| function).take(12).collect();
    for function in &mut listed {
        let now = function.share[count - 1];
        if function.named && function.growth.low > program.high && now > 0.0 {
            // Its share when the rest keeps growing like the whole run.
            let at = |mine: f64, rest: f64| {
                let (a, b) = (now * 10f64.powf(mine), (1.0 - now) * 10f64.powf(rest));
                a / (a + b)
            };
            function.ahead = Some((at(function.growth.low, program.high), at(function.growth.high, program.low)));
        }
    }

    if wall[0] < 0.05 {
        warnings.push(format!(
            "The smallest size ran in {}, so start-up dominates it. Use larger sizes: the smallest run should take 0.2 s or more.",
            seconds(wall[0])
        ));
    }
    let inside: f64 = rows.values().map(|row| row.share[0]).sum();
    if comparable && !rows.is_empty() && inside < 0.5 && wall[0] >= 0.05 {
        warnings.push(format!(
            "At n = {} only {} of the profiled time was in your functions. The rest is start-up, libraries or waiting, which pulls the whole run's exponent down.",
            sizes[0],
            percent(inside)
        ));
    }
    for (at, a, b) in &apart {
        if (a / b).ln().abs() > 1.35f64.ln() {
            warnings.push(format!(
                "Two runs of n = {} took {} and {}. Close other programs or use larger sizes: every range is less certain.",
                sizes[*at],
                seconds(*a),
                seconds(*b)
            ));
        }
    }
    if rises && (1..count).any(|at| wall[at - 1] > wall[at] * 1.28f64.max(1.0 + 1.5 * gap)) {
        warnings.push("A larger size ran faster than a smaller one, so start-up or a cold cache dominates the small sizes. Use larger ones.".into());
    }
    if count == 3 {
        warnings.push("Three sizes give only a rough label. Add one or two sizes.".into());
    }
    if sizes.windows(2).any(|pair| pair[1] < 2 * pair[0]) {
        warnings.push("Sizes closer than twice the one before make the slopes noisy. Double each size.".into());
    }
    let thin: Vec<String> = listed
        .iter()
        .filter(|f| f.growth.label == "unclear" && f.growth.high > STEEP && f.seconds[0] < ENOUGH * spacing[0])
        // One that is next to nothing at the largest size is just small.
        .filter(|f| f.share[count - 1] >= 0.05)
        .map(|f| short(&f.id))
        .take(3)
        .collect();
    if !thin.is_empty() {
        warnings.push(format!(
            "Too few profiler samples at n = {} to place {}. Raise the smallest size until such a function takes about {} there.",
            sizes[0],
            words::list(&thin),
            seconds(ENOUGH * spacing[0])
        ));
    }
    if !broken.is_empty() {
        broken.truncate(3);
        warnings.push(format!(
            "Took no time although it was well sampled at other sizes: {}. No growth is given for it. Check that the command does the same work at every size.",
            broken.join("; ")
        ));
    }
    if comparable && rows.values().all(|row| row.seconds.iter().all(|time| *time <= 0.0)) {
        warnings.push("No function was timed, so only the whole run is fitted. Its exponent usually reads low, because start-up is in it.".into());
    }
    if !rises {
        // The other notes are about a fit that is not shown.
        warnings.retain(|warning| warning.starts_with("The output"));
        warnings.push(format!(
            "The run took {} at n = {} and {} at n = {}, within the variation between runs.",
            seconds(wall[0]),
            sizes[0],
            seconds(wall[count - 1]),
            sizes[count - 1]
        ));
        listed.clear();
        small.clear();
    }
    small.truncate(12);
    let program = Whole { seconds: wall, rises, growth: program };
    Report { sizes, command, program, functions: listed, unfitted: small, warnings }
}

/// The closing sentence: which function grows faster than the run, and where that leads.
fn summary(r: &Report) -> String {
    let rough = if r.sizes.len() == 3 { " With only 3 sizes this is rough." } else { "" };
    if !r.program.rises {
        return "The run time did not clearly rise with n, so no growth is given. Use larger sizes, or check that {n} reaches the work.".into();
    }
    let whole = r.program.growth;
    let about = match whole.label {
        "unclear" => format!("The whole run grows about {}, too uncertain for a label.", whole.text()),
        label => format!("The whole run is {label}, about {}.", whole.text()),
    };
    let Some(top) = r.functions.first().filter(|f| f.named) else {
        return format!("{about} No function can be named as growing faster.{rough}");
    };
    let (name, growth) = (short(&top.id), top.growth);
    let label = if growth.label == "unclear" { String::new() } else { format!(", {}", growth.label) };
    let now = percent(top.share[top.share.len() - 1]);
    let largest = r.sizes[r.sizes.len() - 1];
    match top.ahead {
        Some((low, high)) => format!(
            "{name} grows faster than the whole run: about {}{label}. At n = {} it would take {} to {} of the time, up from {now}.{rough}",
            growth.text(),
            10 * largest,
            percent(low),
            percent(high)
        ),
        None => format!(
            "{about} {name} grows steeply, about {}{label}, and took {now} of the time at n = {largest}, but is not clearly faster than the whole run.{rough}",
            growth.text()
        ),
    }
}

fn page(r: &Report, summary: &str) -> Page {
    let mut p = Page::new("");
    p.head_of("Growth with input size", &plural(r.sizes.len(), "size"));
    let sizes: Vec<String> = r.sizes.iter().map(u64::to_string).collect();
    p.say(Tone::Quiet, format!("{}   ·   n = {}", r.command.join(" "), sizes.join(", ")));
    let steep = |label: &str| matches!(label, "quadratic" | "above quadratic" | "cubic or worse");
    p.verdict(if r.functions.iter().any(|f| f.named) { Tone::Bad } else { Tone::Plain }, summary);
    if r.program.rises {
        let row = |name: String, growth: Growth, change: String| {
            let tone = match growth.label {
                label if steep(label) => Tone::Bad,
                "flat" | "unclear" => Tone::Quiet,
                _ => Tone::Plain,
            };
            Row::new([name, growth.label.to_string(), growth.text(), change]).tone(tone)
        };
        let ends = |values: &[f64], show: fn(f64) -> String| {
            format!("{} → {}", show(values[0]), show(values[values.len() - 1]))
        };
        let mut rows: Vec<Row> =
            r.functions.iter().map(|f| row(short(&f.id), f.growth, ends(&f.share, percent))).collect();
        rows.push(row("Whole run".into(), r.program.growth, ends(&r.program.seconds, seconds)));
        p.table(&["Function", "Growth", "n^k (range)", "Smallest → largest"], rows);
    }
    if !r.unfitted.is_empty() {
        p.say(Tone::Quiet, format!("Too small to measure: {}.", words::list(&r.unfitted)));
    }
    for warning in &r.warnings {
        p.say(Tone::Warn, warning);
    }
    p
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::find::scan::{Hot, Symbol};

    fn scan(wall: f64, functions: &[(&str, f64)]) -> Scan {
        let hot = functions
            .iter()
            .map(|(name, own)| Hot {
                symbol: Symbol { file: "a.py".into(), name: (*name).into(), line: 1 },
                own: *own,
                share: own / wall,
                ..Hot::default()
            })
            .collect();
        Scan { seconds: wall, profile_seconds: Some(wall), interval: Some(0.001), hot, ..Scan::default() }
    }

    fn grown(sizes: [u64; 4], run: impl Fn(f64) -> Scan) -> Report {
        let runs: Vec<Vec<Scan>> = sizes.iter().map(|n| vec![run(*n as f64 / 1000.0)]).collect();
        report(sizes.to_vec(), vec!["x".into()], &runs)
    }

    #[test]
    fn the_quadratic_function_is_named_and_the_linear_one_is_not() {
        let found = grown([1000, 2000, 4000, 8000], |n| {
            let (square, line) = (0.01 * n * n, 0.05 * n);
            scan(square + line, &[("pairs", square), ("sum", line)])
        });
        let first = &found.functions[0];
        assert_eq!((first.id.as_str(), first.growth.label, first.named), ("a.py::pairs", "quadratic", true));
        assert!((found.functions[1].growth.exponent - 1.0).abs() < 1e-9 && !found.functions[1].named);
        assert!(summary(&found).starts_with("pairs grows faster than the whole run"), "{}", summary(&found));
    }

    #[test]
    fn a_time_that_does_not_rise_gives_no_growth() {
        let found = grown([1000, 2000, 4000, 8000], |_| scan(0.5, &[("main", 0.4)]));
        assert!(!found.program.rises && found.functions.is_empty());
        assert!(summary(&found).contains("did not clearly rise"));
    }

    #[test]
    fn a_label_needs_the_whole_range_and_a_vanishing_function_gets_none() {
        assert_eq!(
            (label(2.0, 1.8, 2.1), label(2.0, 1.2, 2.8), label(0.0, -0.1, 0.1)),
            ("quadratic", "unclear", "flat")
        );
        let found = grown([1000, 2000, 4000, 8000], |n| {
            let odd = if n == 4.0 { 0.0 } else { 0.1 * n };
            scan(0.2 * n, &[("odd", odd)])
        });
        assert_eq!(found.functions[0].growth.label, "unclear");
        assert!(
            found.warnings.iter().any(|w| w.contains("Took no time") && w.contains("4000")),
            "{:?}",
            found.warnings
        );
    }

    #[test]
    fn a_request_that_cannot_give_a_fit_is_refused() {
        let refused = |sizes: &[u64], argv: &[&str]| {
            let options = Options::default().with("sizes", sizes.to_vec()).with("argv", argv.to_vec());
            request(&options).unwrap_err().to_string()
        };
        assert!(refused(&[1, 2, 8], &["node", "a.js"]).contains("Write {n}"));
        assert!(refused(&[100, 200, 300], &["node", "{n}"]).contains("further apart"));
        assert!(refused(&[1, 1, 8], &["node", "{n}"]).contains("at least 3 different"));
        assert!(refused(&[1, 2, 8], &["node", "-encodedCommand", "x"]).contains("script block"));
    }
}
