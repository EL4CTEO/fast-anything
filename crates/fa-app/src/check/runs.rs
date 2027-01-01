//! Compares saved runs of `find`, function by function, without running anything.
//!
//! A profile counts how often each function was seen working, so its seconds are a number of samples
//! times the time one sample stands for. Sampling alone moves such a count. A function is named only when
//! its count moved by more than that, with an allowance for how many functions were looked at.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::answer::{Action, Answer, Outcome};
use crate::check::versions::signed;
use crate::cli::options::Options;
use crate::engine::read;
use crate::find::findings::clean;
use crate::find::scan::Scan;
use crate::problems::Problem;
use crate::show::page::{Page, Row, Tone};
use crate::store::session::Session;
use crate::store::vault::Vault;
use crate::words::{list, plural, seconds};

/// The chance to name any function when nothing moved.
const LEVEL: f64 = 0.001;
/// A function needs this many samples, both sides together.
const FEWEST: f64 = 5.0;
/// Samples come in bursts: one long call gives several in a row. On repeated runs of unchanged code the
/// counts of functions with 10 samples or more varied 1.0 times what single samples would at the median,
/// and 2.2 times at the 90th percentile.
const BURSTS: f64 = 2.0;
/// Two single runs of the same code differ by this factor now and then, on a busy computer.
const WHOLE: f64 = 1.25;
/// How many saved runs are read to find a partner, and how many are added up on one side.
const RECENT: usize = 50;
const MOST: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Slower,
    New,
    Faster,
    Gone,
    /// It moved less than can be told. That does not say it did not move.
    Same,
}

#[derive(Debug, Clone, Serialize)]
pub struct Moved {
    pub id: String,
    pub change: Change,
    /// Seconds of its own, the mean when several runs are added up.
    pub before: f64,
    pub after: f64,
    pub samples: [f64; 2],
}

#[derive(Debug)]
pub struct Compared {
    /// 1 when the later side is slower, -1 when it is faster, 0 when that cannot be told.
    pub total: i8,
    pub before: f64,
    pub after: f64,
    pub functions: Vec<Moved>,
    pub notes: Vec<String>,
}

// ---- Chances -------------------------------------------------------------------------------

/// P(Z > z) for a standard normal and z ≥ 0.
fn tail(z: f64) -> f64 {
    let density = (-0.5 * z * z).exp() / std::f64::consts::TAU.sqrt();
    if z < 3.0 {
        let (mut term, mut total) = (z, z);
        for n in 1..80 {
            term *= z * z / f64::from(2 * n + 1);
            total += term;
        }
        return 0.5 - density * total;
    }
    density / (1..=60).rev().fold(z, |fraction, n| z + f64::from(n) / fraction)
}

/// The z with P(Z > z) = p.
fn upper(p: f64) -> f64 {
    let (mut low, mut high) = (0.0, 38.0);
    for _ in 0..60 {
        let middle = f64::midpoint(low, high);
        if tail(middle) > p { low = middle } else { high = middle }
    }
    low
}

/// The chance of a split at least as uneven as `y` of `m`, when each sample falls in the later run with
/// chance `p`.
fn uneven(y: f64, m: f64, p: f64) -> f64 {
    if m > 20_000.0 {
        return (2.0 * tail((y - m * p).abs() / (m * p * (1.0 - p)).sqrt())).min(1.0);
    }
    let odds = (p / (1.0 - p)).ln();
    // The logarithm of each chance, from the one before it.
    let mut each = vec![m * (1.0 - p).ln()];
    let mut k = 0.0;
    while k < m {
        each.push(each[each.len() - 1] + ((m - k) / (k + 1.0)).ln() + odds);
        k += 1.0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a count of samples")]
    let seen = each[y as usize] + 1e-9;
    each.iter().filter(|chance| **chance <= seen).map(|chance| chance.exp()).sum::<f64>().min(1.0)
}

/// How far from the usual a count has to be, when `looked` functions are looked at.
fn bar(looked: usize) -> f64 {
    #[allow(clippy::cast_precision_loss, reason = "a number of functions")]
    let looked = looked.max(1) as f64;
    upper(LEVEL / (2.0 * looked)) * BURSTS.sqrt()
}

/// Whether a function with these samples before and after moved, when the rest of the run grew by `growth`.
fn moved([a, b]: [f64; 2], growth: f64, bar: f64) -> bool {
    let (x, y) = (a.round(), b.round());
    x + y >= FEWEST && upper(uneven(y, x + y, growth / (1.0 + growth)).max(1e-300) / 2.0) >= bar
}

/// How the part of the run that did not move grew, in samples: by as much as leaves most functions where
/// they were. When two answers leave as many, the computer most likely changed the least.
fn growth(counts: &[[f64; 2]], bar: f64) -> f64 {
    let still = |[a, b]: [f64; 2], growth: f64| {
        let p = growth / (1.0 + growth);
        (b - (a + b) * p).abs() < bar * ((a + b) * p * (1.0 - p)).sqrt()
    };
    // A function seen on one side only says nothing about the computer.
    let both = || counts.iter().filter(|[a, b]| a.round() > 0.0 && b.round() > 0.0);
    let left = |growth: f64| both().filter(|row| still(**row, growth)).count();
    let best =
        both().map(|[a, b]| b / a).max_by(|x, y| left(*x).cmp(&left(*y)).then(y.ln().abs().total_cmp(&x.ln().abs())));
    let Some(best) = best else { return 1.0 };
    let [a, b] = both().filter(|row| still(**row, best)).fold([0.0, 0.0], |[x, y], [a, b]| [x + a, y + b]);
    if a > 0.0 { b / a } else { best }
}

fn mean(values: &[f64]) -> f64 {
    fa_stats::mean(values)
}

/// Whether single readings moved by more than `WHOLE` and by more than they differ among themselves.
fn direction(before: &[f64], after: &[f64]) -> i8 {
    // Two-sided 99% of Student's t, from 1 degree of freedom.
    const STUDENT: [f64; 10] = [63.66, 9.92, 5.84, 4.6, 4.03, 3.71, 3.5, 3.36, 3.25, 3.17];
    if before.iter().chain(after).any(|x| !x.is_finite() || *x <= 0.0) {
        return 0;
    }
    let sides = [before, after].map(|side| side.iter().map(|x| x.ln()).collect::<Vec<_>>());
    let [x, y] = [mean(&sides[0]), mean(&sides[1])];
    let squares: f64 = sides.iter().zip([x, y]).flat_map(|(side, m)| side.iter().map(move |v| (v - m).powi(2))).sum();
    let free = before.len() + after.len() - 2;
    #[allow(clippy::cast_precision_loss, reason = "a number of runs")]
    let spread = if free == 0 {
        0.0
    } else {
        let sizes = 1.0 / before.len() as f64 + 1.0 / after.len() as f64;
        STUDENT.get(free - 1).unwrap_or(&2.58) * (squares / free as f64 * sizes).sqrt()
    };
    match y - x {
        step if step.abs() <= WHOLE.ln().max(spread) + 1e-12 => 0,
        step if step > 0.0 => 1,
        _ => -1,
    }
}

// ---- What a run holds ----------------------------------------------------------------------

/// The seconds one sample stands for, when the stacks of the profile show it. A stack weighs a whole number
/// of samples, so the lightest big group that weighs about the same is the single ones.
fn tick(scan: &Scan) -> Option<f64> {
    let mut weights: Vec<f64> = scan.flame.iter().map(|(_, weight)| *weight).filter(|weight| *weight > 0.0).collect();
    let spaced = scan.interval.filter(|spaced| *spaced > 0.0);
    if weights.len() < 2 {
        // Functions weigh many samples each, so they only help where nothing else says it.
        if spaced.is_some() {
            return spaced.map(|t| t.clamp(0.001, 0.05));
        }
        weights = scan.hot.iter().map(|h| h.own).filter(|own| *own > 0.0).collect();
    }
    weights.sort_unstable_by(f64::total_cmp);
    // Two samples in a row weigh twice one, so they are never in its group.
    let mut groups: Vec<&[f64]> = Vec::new();
    let mut rest = &weights[..];
    while let Some(first) = rest.first() {
        let (group, others) = rest.split_at(rest.partition_point(|weight| *weight <= 1.5 * first));
        groups.push(group);
        rest = others;
    }
    let biggest = groups.iter().map(|group| group.len()).max().unwrap_or(0);
    let need = (biggest * 3).div_ceil(10).max(if weights.len() >= 9 { 3 } else { 2 });
    let single = groups.iter().find(|group| group.len() >= need).map(|group| group[group.len() / 2]);
    // A sample never stands for less than the profiler says they were apart.
    single.into_iter().chain(spaced).reduce(f64::max).map(|t| t.clamp(0.001, 0.05))
}

/// The seconds and the samples of each function on both sides.
type Counts<'a> = BTreeMap<String, ([f64; 2], [f64; 2])>;

fn counts(sides: [&[Scan]; 2]) -> Counts<'_> {
    let mut known: Vec<f64> = sides.iter().flat_map(|side| side.iter().filter_map(tick)).collect();
    known.sort_unstable_by(f64::total_cmp);
    // A profile that does not show it is most likely like the others.
    let usual = known.get(known.len() / 2).copied().unwrap_or(0.05);
    let mut out = Counts::new();
    for (at, side) in sides.into_iter().enumerate() {
        for scan in side {
            let one = tick(scan).unwrap_or(usual);
            for h in scan.hot.iter().filter(|h| h.own > 0.0) {
                let (time, samples) = out.entry(h.symbol.id()).or_default();
                #[allow(clippy::cast_precision_loss, reason = "a number of runs")]
                let runs = side.len() as f64;
                // As explain tells them: a profiled run is slower than the clean one.
                time[at] += h.own * clean(scan, h) / runs;
                samples[at] += h.own / one;
            }
        }
    }
    out
}

/// Whether two amounts differ by 5% and by `floor`.
fn apart(a: f64, b: f64, floor: f64) -> bool {
    (a - b).abs() >= floor.max(0.05 * a.max(b))
}

pub fn compare(old: &[Scan], new: &[Scan]) -> Compared {
    let clean = [old, new].map(|side| side.iter().map(|scan| scan.seconds).collect::<Vec<_>>());
    let [before, after] = clean.clone().map(|side| fa_stats::median(&side));
    let mut out = Compared { total: 0, before, after, functions: Vec::new(), notes: Vec::new() };
    let all = || old.iter().chain(new);
    let modes: Vec<_> = all().map(|scan| (scan.quick, scan.level)).collect();
    if modes.iter().any(|mode| *mode != modes[0]) {
        out.notes.push("The runs were not measured in the same way, so times of functions may differ for that.".into());
    }
    let own = |scan: &Scan| scan.hot.iter().map(|h| h.own.max(0.0)).sum::<f64>();
    let output = |scan: &Scan| ["baseline", "profile"].iter().any(|run| scan.stdout_checks.get(*run) == Some(&false));
    // The computer alone can move a total a lot, but it moves every function with it. Twice the time in two
    // different runs is not the computer.
    let twice = (after / before).ln().abs() > std::f64::consts::LN_2;
    let mut profile = 0;
    if all().any(output) {
        out.notes.push("The output differed between runs of one command, so only the total times are shown.".into());
    } else if all().any(|scan| own(scan) <= 0.0) {
        out.notes.push("At least one run saved no function times. Only the total times are compared.".into());
    } else {
        let whole = [old, new].map(|side| side.iter().map(own).collect::<Vec<_>>());
        profile = direction(&whole[0], &whole[1]);
        // Where the profiler also kept its wall time, that has to agree.
        let wall = [old, new].map(|side| side.iter().filter_map(|scan| scan.profile_seconds).collect::<Vec<_>>());
        if wall.iter().any(|side| !side.is_empty()) && direction(&wall[0], &wall[1]) != profile {
            profile = 0;
        }
        let counts = counts([old, new]);
        let rows: Vec<[f64; 2]> = counts.values().map(|(_, samples)| *samples).collect();
        let looked = rows.iter().filter(|[a, b]| a.round() + b.round() >= FEWEST).count();
        let bar = bar(looked);
        let growth = if twice && profile != 0 { 1.0 } else { growth(&rows, bar) };
        // One percent of the run is the least worth a name.
        let floor = 0.01 * before.max(after);
        for (id, ([was, is], samples)) in counts {
            // The seconds it would have, had it grown like the rest.
            let expected = if samples[1] > 0.0 { is * samples[0] * growth / samples[1] } else { was };
            let up = is > was;
            let told = moved(samples, growth, bar) && apart(was, is, floor) && up == (samples[1] > samples[0] * growth);
            let change = match samples.map(f64::round) {
                [a, _] if told && up && a == 0.0 => Change::New,
                [_, b] if told && !up && b == 0.0 => Change::Gone,
                // Beyond what the change of the whole run gives it.
                _ if told && apart(expected, is, floor) && up == (is > expected) => {
                    if up {
                        Change::Slower
                    } else {
                        Change::Faster
                    }
                }
                _ => Change::Same,
            };
            out.functions.push(Moved { id, change, before: was, after: is, samples: samples.map(f64::round) });
        }
    }
    let size = |f: &Moved| (f.after - f.before).abs();
    out.functions.sort_by(|a, b| {
        let same = |f: &Moved| f.change == Change::Same;
        same(a).cmp(&same(b)).then(size(b).total_cmp(&size(a)))
    });
    let named = || out.functions.iter().filter(|f| f.change != Change::Same);
    let net: f64 = named().map(|f| f.after - f.before).sum();
    let total = direction(&clean[0], &clean[1]);
    if total != 0 && profile == total && (twice || net * f64::from(total) > 0.0) {
        out.total = total;
    }
    out
}

// ---- Choosing the runs ---------------------------------------------------------------------

/// Why two runs did not measure the same thing.
fn difference(a: &Session, b: &Session) -> Option<String> {
    let field = |session: &Session, name: &str| session.scan[name].clone();
    let from = |session: &Session, name: &str| {
        let asked = &session.request[name];
        let ran = session.execution.as_ref().map_or(Value::Null, |execution| execution[name].clone());
        if asked.is_null() { ran } else { asked.clone() }
    };
    let program = |session: &Session, name: &str| session.scan["cargoTarget"][name].clone();
    let command = |session: &Session| session.scan["command"].as_str().unwrap_or_default().to_string();
    if command(a) != command(b) {
        return Some(format!("{} and {}", command(a), command(b)));
    }
    let what = [
        ("arguments", from(a, "argv") == from(b, "argv")),
        ("workspaces", from(a, "workspace") == from(b, "workspace")),
        ("workloads", field(a, "workload") == field(b, "workload")),
        ("profilers", from(a, "profileCommand") == from(b, "profileCommand")),
        ("Cargo builds", ["package", "manifest", "buildHash"].iter().all(|name| program(a, name) == program(b, name))),
    ];
    what.iter().find(|(_, same)| !same).map(|(name, _)| format!("different {name} for {}", command(a)))
}

type Sides = [Vec<Session>; 2];

fn pick(vault: &Vault, options: &Options, notes: &mut Vec<String>) -> Result<Sides> {
    let force = options.has("force");
    let given = |key: &str| -> Result<Vec<Session>> {
        let mut ids: Vec<&str> = options.text(key).unwrap_or_default().split(',').filter(|id| !id.is_empty()).collect();
        ids.dedup();
        ensure!(ids.len() <= MOST, "Add up at most {MOST} runs on one side.");
        ids.into_iter().map(|id| vault.load(Some(id))).collect()
    };
    let (before, after) = (given("before")?, given("after")?);
    if let Some(twice) = before.iter().find(|a| after.iter().any(|b| a.id == b.id)) {
        return Err(Problem::input(format!("{} is on both sides. Choose two different runs.", twice.id)));
    }
    let fits = |a: &Session, b: &Session| force || difference(a, b).is_none();
    if !before.is_empty() && !after.is_empty() {
        if let Some(why) = before.iter().chain(&after).skip(1).find_map(|other| difference(&before[0], other)) {
            if !force {
                let message = format!("These runs measured different commands: {why}.");
                return Err(Problem::error("invalid_input", message, "Use --force to compare them anyway."));
            }
            notes.push("The runs measured different commands. Compared because of --force.".into());
        }
        return Ok([before, after]);
    }
    // One that cannot be read must not hide the others.
    let recent: Vec<Session> = vault.list()?.iter().take(RECENT).filter_map(|id| vault.load(Some(id)).ok()).collect();
    let missing = |message: String| {
        Err(Problem::error(
            "session_missing",
            message,
            "Run fast find twice with the same command, before and after a change.",
        ))
    };
    let side = if before.is_empty() { after } else { before };
    if let Some(first) = side.first() {
        let other = recent.into_iter().find(|run| side.iter().all(|own| own.id != run.id) && fits(first, run));
        let Some(other) = other else {
            return missing(format!(
                "No other saved run measured {}.",
                first.scan["command"].as_str().unwrap_or_default()
            ));
        };
        // The clock says which came first.
        let earlier = side.iter().all(|run| run.created <= other.created);
        return Ok(if earlier { [side, vec![other]] } else { [vec![other], side] });
    }
    for (at, later) in recent.iter().enumerate() {
        if let Some(earlier) = recent[at + 1..].iter().find(|run| fits(run, later)) {
            if at > 0 {
                notes.push(format!("{} of other commands skipped.", plural(at, "newer run")));
            }
            return Ok([vec![earlier.clone()], vec![later.clone()]]);
        }
    }
    missing(match recent.len() {
        0 => "No saved run yet.".into(),
        1 => "There is only one saved run.".into(),
        _ => "No two saved runs measured the same command.".into(),
    })
}

/// The answer of `compare` without a revision.
pub fn answer(vault: &Vault, options: &Options) -> Result<Answer> {
    let mut notes = Vec::new();
    let sides = pick(vault, options, &mut notes)?;
    let scans = |side: &[Session]| side.iter().map(read).collect::<Result<Vec<Scan>>>();
    let (old, new) = (scans(&sides[0])?, scans(&sides[1])?);
    let mut found = compare(&old, &new);
    notes.append(&mut found.notes);
    let change = found.after / found.before - 1.0;
    let times = format!("{} → {} ({})", seconds(found.before), seconds(found.after), signed(change));
    let (tone, summary) = match found.total {
        1 => (Tone::Bad, format!("Slower: {times}")),
        -1 => (Tone::Good, format!("Faster: {times}")),
        _ => (Tone::Warn, format!("No clear change of the total: {times}")),
    };
    let single = old.len() + new.len() == 2;
    let of = |change: Change| found.functions.iter().filter(move |f| f.change == change);
    if found.total == 0 && change.abs() >= 0.05 {
        let more =
            if single { " Measure each side two more times and add them up: compare A1,A2,A3 B1,B2,B3." } else { "" };
        notes.push(format!("One run can differ this much on a busy computer, with the same code.{more}"));
    }
    notes.push("These are saved runs, a hint and no proof. compare --base runs both versions now.".into());

    let last = |side: &[Session]| side.iter().map(|run| run.created.clone()).max().unwrap_or_default();
    let ids = |side: &[Session]| list(&side.iter().map(|run| run.id.as_str()).collect::<Vec<_>>());
    let mut page = Page::new("");
    page.verdict(tone, &summary);
    page.command(crate::cli::command::shown(&new[0].command));
    for (name, side) in [("Before", &sides[0]), ("After", &sides[1])] {
        page.fact_in(Tone::Quiet, name, format!("{} · {}", ids(side), crate::words::age(&last(side))));
    }
    for (change, title, tone) in [
        (Change::Slower, "Slower", Tone::Bad),
        (Change::New, "New", Tone::Bad),
        (Change::Faster, "Faster", Tone::Good),
        (Change::Gone, "Gone", Tone::Good),
    ] {
        let row = |f: &Moved| {
            let one = |amount: f64| if amount > 0.0 { seconds(amount) } else { "–".into() };
            let sign = if f.after > f.before { "+" } else { "-" };
            let step = format!("{sign}{}", seconds((f.after - f.before).abs()));
            Row::new([f.id.clone(), one(f.before), one(f.after), step]).tone(tone)
        };
        if of(change).next().is_some() {
            page.head(title);
            page.table(&["Function", "Before", "After", "Change"], of(change).take(8).map(row));
        }
    }
    let same = of(Change::Same).count();
    if same > 0 {
        page.say(Tone::Quiet, format!("{} moved less than can be told apart.", plural(same, "function")));
    }
    for note in &notes {
        page.say(Tone::Quiet, note);
    }

    let latest = sides[1].iter().max_by(|a, b| a.created.cmp(&b.created));
    let known = |id: &str| new.last().is_some_and(|scan| scan.hot.iter().any(|h| h.known && h.symbol.id() == id));
    let worst = found.functions.iter().find(|f| f.change <= Change::New && known(&f.id));
    let next = worst.zip(latest).map(|(f, run)| {
        let options = Options::default().with("session", run.id.as_str()).with("focus", f.id.as_str());
        Action::new("explain", format!("Explain {}", f.id), options)
    });
    let side = |side: &[Session], seconds: f64| json!({"sessions": side.iter().map(|run| &run.id).collect::<Vec<_>>(), "created": last(side), "seconds": seconds});
    let named: Vec<&Moved> = found.functions.iter().filter(|f| f.change != Change::Same).take(15).collect();
    let word = match found.total {
        1 => "slower",
        -1 => "faster",
        _ => "unclear",
    };
    let data = json!({
        "total": word,
        "change": change,
        "before": side(&sides[0], found.before),
        "after": side(&sides[1], found.after),
        "functions": named,
        "unchanged": same,
        "notes": notes,
    });
    Ok(Answer {
        outcome: if named.is_empty() { Outcome::Unclear } else { Outcome::Ok },
        summary,
        pages: vec![page],
        data: vec![("compare", data)],
        next: next.into_iter().collect(),
        ..Answer::of("compare")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::scan::{Hot, Symbol};

    /// A run whose functions took these samples of 2 ms.
    fn run(rows: &[(&str, f64)]) -> Scan {
        let hot = |(name, samples): &(&str, f64)| Hot {
            symbol: Symbol { file: "a.py".into(), name: (*name).into(), line: 1 },
            own: samples * 0.002,
            known: true,
            ..Hot::default()
        };
        let total: f64 = rows.iter().map(|(_, samples)| samples * 0.002).sum();
        Scan {
            seconds: total,
            profile_seconds: Some(total),
            interval: Some(0.002),
            hot: rows.iter().map(hot).collect(),
            ..Scan::default()
        }
    }

    fn named(found: &Compared) -> Vec<(&str, Change)> {
        found.functions.iter().filter(|f| f.change != Change::Same).map(|f| (f.id.as_str(), f.change)).collect()
    }

    #[test]
    fn chances_match_the_tables() {
        assert!((tail(1.959_964) - 0.025).abs() < 1e-6, "{}", tail(1.959_964));
        assert!((tail(4.0) - 3.167e-5).abs() < 1e-8, "{}", tail(4.0));
        assert!((upper(0.025) - 1.959_964).abs() < 1e-4);
        // 2 of 10 fair coins or anything as rare: 2 × (1 + 10 + 45) / 1024.
        assert!((uneven(2.0, 10.0, 0.5) - 112.0 / 1024.0).abs() < 1e-9);
    }

    #[test]
    fn a_function_that_slowed_is_named_and_the_others_are_not() {
        let found = compare(&[run(&[("a", 200.0), ("b", 200.0)])], &[run(&[("a", 205.0), ("b", 600.0)])]);
        assert_eq!(named(&found), [("a.py::b", Change::Slower)]);
        assert_eq!(found.total, 1);
        let back = compare(&[run(&[("a", 205.0), ("b", 600.0)])], &[run(&[("a", 200.0)])]);
        assert_eq!(named(&back), [("a.py::b", Change::Gone)]);
        assert_eq!(back.total, -1);
    }

    #[test]
    fn a_function_never_takes_longer_than_its_run() {
        let slowed = |samples: f64, seconds: f64| {
            let mut scan = run(&[("a", samples)]);
            scan.seconds = seconds;
            scan.hot[0].share = 1.0;
            scan.hot[0].total = scan.hot[0].own;
            scan
        };
        // The profiler made both runs twice as long.
        let found = compare(&[slowed(600.0, 0.6)], &[slowed(100.0, 0.1)]);
        let f = &found.functions[0];
        assert!((f.before - 0.6).abs() < 1e-9 && (f.after - 0.1).abs() < 1e-9, "{f:?}");
        assert_eq!((f.change, found.total), (Change::Faster, -1));
    }

    #[test]
    fn the_function_that_is_most_of_the_run_is_named_too() {
        let found = compare(&[run(&[("a", 20.0), ("b", 100.0)])], &[run(&[("a", 21.0), ("b", 600.0)])]);
        assert_eq!((named(&found), found.total), (vec![("a.py::b", Change::Slower)], 1));
        let alone = compare(&[run(&[("a", 100.0)])], &[run(&[("a", 600.0)])]);
        assert_eq!((named(&alone), alone.total), (vec![("a.py::a", Change::Slower)], 1));
    }

    #[test]
    fn a_slower_computer_names_no_function() {
        let found = compare(&[run(&[("a", 200.0), ("b", 100.0)])], &[run(&[("a", 300.0), ("b", 150.0)])]);
        assert!(named(&found).is_empty());
        assert_eq!(found.total, 0);
        let luck = compare(&[run(&[("a", 100.0), ("b", 100.0)])], &[run(&[("a", 110.0), ("b", 92.0)])]);
        assert!(named(&luck).is_empty());
    }
}
