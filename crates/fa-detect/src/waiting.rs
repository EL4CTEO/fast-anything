//! `polling`, `lock-wait` and `idle-wait`: time in which the program only waits. Sleeps come from the
//! timed outside calls, lock waits from the time sampled on the line that takes the lock. The source
//! only says which of the three the waiting is.

use crate::ctx::{allowed, ev, finish, make_id, num, pct, place, secs, share, symbol_ref, with_line};
use fa_core::finding::{Estimate, Evidence, Finding, FindingStatus, Level, Location, PlayKind};
use fa_core::graph::{Graph, LoopInfo, SmellKind, Symbol};
use fa_core::profile::{IoGroup, IoKind};
use fa_core::traits::{DetectInput, Detector};
use std::collections::{BTreeMap, BTreeSet};

/// A sleeping loop or a lock below this share of the run is not worth a change.
pub const MIN_BLOCKED_SHARE: f64 = 0.05;
/// A plain sleep has to be a bigger part of the run: short pauses are often meant.
pub const MIN_IDLE_SHARE: f64 = 0.1;
/// Sleeps that add up to more than this many runs overlapped one another: which of them the run waited for is unknown.
const OVERLAPPED: f64 = 1.5;
/// How many callers up a loop around a wait is looked for.
const CALLERS_UP: usize = 3;
/// The key of the callback timers the Node probe times.
pub(crate) const TIMER: &str = "setTimeout";

/// Seconds in which no code of the program ran, where the sampler says (Node).
fn idle_s(input: &DetectInput<'_>) -> Option<f64> {
    let p = input.profile;
    let idle = |i: &u32| p.functions.get(*i as usize).is_some_and(|f| f.symbol.name == "(idle)");
    let spent: f64 = p.stacks.iter().filter(|s| s.frames.last().is_some_and(idle)).map(|s| s.self_s).sum();
    (spent > 0.0).then_some(spent)
}

/// The seconds the run can have spent waiting on `groups`. A callback timer only says when it fired:
/// the program waited for it only as far as the sampler saw it idle.
pub(crate) fn waited(input: &DetectInput<'_>, groups: &[&IoGroup]) -> f64 {
    let (timers, rest): (Vec<&IoGroup>, Vec<&IoGroup>) = groups.iter().copied().partition(|g| g.key == TIMER);
    let timers: f64 = timers.iter().map(|g| g.total_s).sum();
    let timers = timers.min(idle_s(input).unwrap_or(0.0));
    timers + rest.iter().map(|g| g.total_s).sum::<f64>()
}

fn inner_loop(sym: &Symbol, line: u32) -> Option<&LoopInfo> {
    sym.loops.iter().filter(|l| l.line <= line && line <= l.end_line).min_by_key(|l| l.end_line - l.line)
}

/// The functions that hold `line` of `file`, the innermost first: the code of a wait may sit in a
/// function written inside the one that matters (`new Promise((ok) => setTimeout(ok, 50))`).
fn around<'g>(graph: &'g Graph, file: &str, line: u32) -> Vec<(String, &'g Symbol)> {
    let Some(index) = graph.file(file) else { return Vec::new() };
    let mut held: Vec<&Symbol> =
        index.symbols.iter().filter(|s| s.is_callable() && s.line <= line && line <= s.end_line).collect();
    held.sort_by_key(|s| s.lines());
    held.into_iter().map(|s| (format!("{}::{}", index.path, s.name), s)).collect()
}

/// A loop that runs the wait, in the function itself or in one that calls it.
pub(crate) struct Looped<'g> {
    pub id: String,
    pub symbol: &'g Symbol,
    pub file: &'g str,
    /// The line in the loop that waits or calls what waits.
    pub line: u32,
    pub span: LoopInfo,
    pub awaited: bool,
    /// The loop is in a caller, not in the function that waits.
    pub climbed: bool,
}

/// The nearest loop around the wait of `g`.
pub(crate) fn looped<'g>(graph: &'g Graph, g: &IoGroup) -> Option<Looped<'g>> {
    let (site, line) = (g.site.as_ref()?, g.site_line?);
    let held = around(graph, &site.file, line);
    let made = |id: String, symbol: &'g Symbol, line: u32, climbed: bool, awaited: bool| {
        let span = inner_loop(symbol, line)?.clone();
        let (file, _) = graph.find(&id)?;
        Some(Looped { id, symbol, file: &file.path, line, span, awaited, climbed })
    };
    let mut level: Vec<String> = Vec::new();
    for (id, symbol) in &held {
        let awaited = symbol.calls.iter().any(|c| c.line == line && c.awaited);
        if let Some(found) = made(id.clone(), symbol, line, false, awaited) {
            return Some(found);
        }
        level.push(id.clone());
    }
    if held.is_empty() {
        level.push(site.id());
    }
    let mut seen: BTreeSet<String> = level.iter().cloned().collect();
    for _ in 0..CALLERS_UP {
        let mut next = Vec::new();
        for id in &level {
            for (caller, call) in graph.callers(id) {
                let Some((_, symbol)) = graph.find(&caller) else { continue };
                // The call to what waits has to be the awaited one: in `await gather(*[price(i) for i in ids])`
                // the await on that line is `gather`'s.
                if let Some(found) = made(caller.clone(), symbol, call.line, true, call.awaited) {
                    return Some(found);
                }
                if seen.insert(caller.clone()) {
                    next.push(caller);
                }
            }
        }
        level = next;
    }
    None
}

/// The lines of `symbol` that take a lock.
fn lock_lines(symbol: &Symbol) -> impl Iterator<Item = u32> + '_ {
    symbol.smells.iter().filter(|s| s.kind == SmellKind::LockAcquire).map(|s| s.line)
}

/// Seconds sampled on the lock lines of each function, by id.
pub(crate) fn lock_seconds(input: &DetectInput<'_>) -> BTreeMap<String, (f64, Vec<u32>)> {
    let mut out = BTreeMap::new();
    for f in &input.profile.functions {
        let id = f.symbol.id();
        let Some((_, symbol)) = input.graph.find(&id) else { continue };
        let held: Vec<(u32, f64)> = lock_lines(symbol).filter_map(|l| f.lines.get(&l).map(|s| (l, *s))).collect();
        let spent: f64 = held.iter().map(|(_, s)| s).sum();
        if spent > 0.0 {
            out.insert(id, (spent, held.into_iter().map(|(l, _)| l).collect()));
        }
    }
    out
}

/// What a finding of this module says; the rest is the same for all three.
struct Said {
    detector: &'static str,
    id: String,
    title: String,
    summary: String,
    basis: String,
    locations: Vec<Location>,
    evidence: Vec<Evidence>,
    share: f64,
}

fn finding(input: &DetectInput<'_>, said: Said) -> Option<Finding> {
    let plays = allowed(input, &[PlayKind::Concurrency]);
    if plays.is_empty() {
        return None;
    }
    let target =
        symbol_ref(input.graph, &said.id).or_else(|| fa_core::SymbolRef::parse_id(&said.id)).unwrap_or_default();
    Some(finish(Finding {
        id: make_id(said.detector, &said.id),
        detector: said.detector.into(),
        title: said.title,
        summary: said.summary,
        workload: input.profile.workload.clone(),
        targets: vec![with_line(input.graph, &target)],
        locations: said.locations,
        evidence: said.evidence,
        share: said.share,
        estimate: Estimate { low: 0.0, high: said.share, confidence: Level::Low, basis: said.basis },
        effort: Level::Medium,
        risk: Level::Medium,
        plays,
        blockers: Vec::new(),
        status: FindingStatus::Open,
    }))
}

/// Timed sleeps, grouped by the function that `key` names for each.
fn sleeps<'p>(
    input: &DetectInput<'p>,
    mut key: impl FnMut(&'p IoGroup) -> Option<String>,
) -> BTreeMap<String, Vec<&'p IoGroup>> {
    let mut out: BTreeMap<String, Vec<&IoGroup>> = BTreeMap::new();
    for g in input.profile.io.iter().filter(|g| g.kind == IoKind::Sleep) {
        if let Some(id) = key(g) {
            out.entry(id).or_default().push(g);
        }
    }
    out
}

fn timed(input: &DetectInput<'_>, groups: &[&IoGroup], least: f64) -> Option<(f64, f64, u64)> {
    let wall = input.profile.wall();
    // Sleeps of one thread cannot add up to more than the run: these overlapped.
    if groups.iter().map(|g| g.total_s).sum::<f64>() > OVERLAPPED * wall {
        return None;
    }
    let total = waited(input, groups);
    let sh = share(input, total);
    (sh >= least).then(|| (total, sh, groups.iter().map(|g| g.count).sum()))
}

/// Sleeps that ran side by side, as in a pool of threads: they add up to more than the run, so only
/// the time in which `id` was seen on the stack is counted.
fn side_by_side(input: &DetectInput<'_>, id: &str, groups: &[&IoGroup], least: f64) -> Option<(f64, f64, u64)> {
    let slept: f64 = groups.iter().map(|g| g.total_s).sum();
    let seen = input.profile.function(id)?.total_s.min(slept);
    let sh = share(input, seen);
    (slept > OVERLAPPED * input.profile.wall() && sh >= least).then(|| (seen, sh, groups.iter().map(|g| g.count).sum()))
}

fn sleep_places(graph: &Graph, groups: &[&IoGroup], note: &str) -> Vec<Location> {
    let mut out: Vec<Location> = Vec::new();
    for g in groups {
        if let (Some(site), Some(line)) = (&g.site, g.site_line)
            && graph.file(&site.file).is_some()
        {
            let at = place(&site.file, line, line, note);
            if !out.contains(&at) {
                out.push(at);
            }
        }
    }
    out
}

/// Finds loops that sleep until something is true.
#[derive(Debug, Clone, Copy, Default)]
pub struct Polling;

impl Detector for Polling {
    fn id(&self) -> &'static str {
        "polling"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let mut out = Vec::new();
        for (id, groups) in sleeps(input, |g| looped(input.graph, g).filter(|l| l.span.polls).map(|l| l.id)) {
            let Some((total, sh, count)) = timed(input, &groups, MIN_BLOCKED_SHARE) else { continue };
            let Some(at) = looped(input.graph, groups[0]) else { continue };
            if count < 2 {
                continue;
            }
            let name = &at.symbol.name;
            let mut locations =
                vec![place(at.file, at.span.line, at.span.end_line, "this loop sleeps until something is true")];
            locations.extend(sleep_places(input.graph, &groups, "sleeps here between two looks"));
            out.extend(finding(
                input,
                Said {
                    detector: self.id(),
                    id,
                    title: format!("{} of the run is polling: `{name}` sleeps in a loop while it waits", pct(sh)),
                    summary: format!(
                        "`{name}` looks, sleeps and looks again: {} sleeps took {} ({} of the run). The program finds out \
                         late, by up to one sleep each time. Waiting on an event, a condition or the task itself wakes \
                         it as soon as the answer is there.",
                        num(count),
                        secs(total),
                        pct(sh)
                    ),
                    basis: format!("{} of the run was measured asleep in this loop.", pct(sh)),
                    locations,
                    evidence: vec![
                        ev("sleeps per run", num(count)),
                        ev("time asleep", secs(total)),
                        ev("share of the run", pct(sh)),
                    ],
                    share: sh,
                },
            ));
        }
        out
    }
}

/// Finds time blocked on a lock.
#[derive(Debug, Clone, Copy, Default)]
pub struct LockWait;

impl Detector for LockWait {
    fn id(&self) -> &'static str {
        "lock-wait"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let mut out = Vec::new();
        for (id, (blocked, lines)) in lock_seconds(input) {
            // Several threads can be blocked at once, and some profilers add their seconds up.
            let sh = share(input, blocked);
            if sh < MIN_BLOCKED_SHARE {
                continue;
            }
            let Some((file, symbol)) = input.graph.find(&id) else { continue };
            let name = &symbol.name;
            let mut evidence = vec![ev("time blocked on the lock", secs(blocked))];
            let asleep: f64 = input
                .profile
                .io
                .iter()
                .filter(|g| g.kind == IoKind::Sleep && g.site.as_ref().is_some_and(|s| s.id() == id))
                .map(|g| g.total_s)
                .sum();
            if asleep > 0.0 {
                evidence.push(ev("of the same function, time asleep", secs(asleep)));
            }
            evidence.push(ev("share of the run", pct(sh)));
            out.extend(finding(
                input,
                Said {
                    detector: self.id(),
                    id: id.clone(),
                    title: format!("threads are blocked for {} on a lock in `{name}`", secs(blocked)),
                    summary: format!(
                        "Threads that call `{name}` wait for one another at its lock: {} of blocked time was sampled there, \
                         in a run of {}. Holding the lock for less, or not across slow work, lets them run side by side.",
                        secs(blocked),
                        secs(input.profile.wall())
                    ),
                    basis: format!("{} was sampled on the lines that take the lock.", secs(blocked)),
                    locations: lines.iter().map(|&l| place(&file.path, l, l, "threads wait here for the lock")).collect(),
                    evidence,
                    share: sh,
                },
            ));
        }
        out
    }
}

/// Finds sleeps that no other finding explains.
#[derive(Debug, Clone, Copy, Default)]
pub struct IdleWait;

impl Detector for IdleWait {
    fn id(&self) -> &'static str {
        "idle-wait"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let locked = lock_seconds(input);
        let explained = |g: &IoGroup| {
            looped(input.graph, g).is_some_and(|l| l.span.polls || crate::sequential_waits::one_by_one(g, &l))
        };
        let grouped = sleeps(input, |g| {
            let id = g.site.as_ref()?.id();
            let (site, line) = (g.site.as_ref()?, g.site_line?);
            // Name the function a reader knows, not one written inside it.
            let outer = around(input.graph, &site.file, line).pop().map_or(id.clone(), |(id, _)| id);
            (!explained(g) && !locked.contains_key(&id)).then_some(outer)
        });
        let mut out = Vec::new();
        for (id, groups) in grouped {
            let (waited, beside) = match timed(input, &groups, MIN_IDLE_SHARE) {
                Some(waited) => (Some(waited), ""),
                None => (side_by_side(input, &id, &groups, MIN_IDLE_SHARE), ", side by side,"),
            };
            let Some((total, sh, count)) = waited else { continue };
            let name = id.split_once("::").map_or(id.as_str(), |(_, n)| n).to_string();
            out.extend(finding(
                input,
                Said {
                    detector: self.id(),
                    id,
                    title: format!("{} of the run is spent asleep in `{name}`", pct(sh)),
                    summary: format!(
                        "`{name}` waits on a timer: {} sleeps{beside} took {} ({} of the run). The program does nothing in that \
                         time. Check whether the pause is needed, and whether other work can go on meanwhile.",
                        num(count),
                        secs(total),
                        pct(sh)
                    ),
                    basis: format!("{} of the run was measured asleep here.", pct(sh)),
                    locations: sleep_places(input.graph, &groups, "sleeps here"),
                    evidence: vec![
                        ev("sleeps per run", num(count)),
                        ev("time asleep", secs(total)),
                        ev("share of the run", pct(sh)),
                    ],
                    share: sh,
                },
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{SymExt, World, assert_readable, sym};
    use fa_core::profile::FunctionStat;

    const FILE: &str = "app/a.py";

    fn sleeping(w: &mut World, function: &str, line: u32, count: u64, total_s: f64) {
        w.io(IoKind::Sleep, count, total_s, (FILE, function, line), None);
    }

    fn waiter(polls: bool) -> World {
        let mut w = World::new(2.0);
        let mut s = sym("wait_done", 6, 8).looping(7, 8);
        s.loops[0].polls = polls;
        w.code(FILE, vec![s]);
        sleeping(&mut w, "wait_done", 8, 8, 1.8);
        w
    }

    fn kinds(w: &World) -> Vec<(String, String)> {
        let found = crate::detect(&w.input());
        assert_readable(&found);
        found.into_iter().map(|f| (f.detector, f.targets[0].id())).collect()
    }

    fn one(detector: &str, function: &str) -> Vec<(String, String)> {
        vec![(detector.to_string(), format!("{FILE}::{function}"))]
    }

    #[test]
    fn a_sleep_in_a_loop_that_waits_for_a_condition_is_polling() {
        assert_eq!(kinds(&waiter(true)), one("polling", "wait_done"));
    }

    #[test]
    fn a_sleep_in_a_counted_loop_is_an_idle_wait() {
        assert_eq!(kinds(&waiter(false)), one("idle-wait", "wait_done"));
    }

    #[test]
    fn a_loop_that_calls_a_sleeping_helper_polls_too() {
        let mut w = World::new(2.0);
        let mut caller = sym("main", 1, 6).looping(2, 4).calls("nap", 3, 1, Some("app/a.py::nap"));
        caller.loops[0].polls = true;
        w.code(FILE, vec![caller, sym("nap", 8, 10)]);
        sleeping(&mut w, "nap", 9, 8, 1.8);
        assert_eq!(kinds(&w), one("polling", "main"));
    }

    #[test]
    fn sleeps_that_overlap_are_not_counted_as_the_run() {
        // Forty tasks of half a second at once, in a run of 0.6 s.
        let mut w = World::new(0.6);
        w.code(FILE, vec![sym("price", 2, 4).asynchronous()]);
        sleeping(&mut w, "price", 3, 40, 20.0);
        assert!(kinds(&w).is_empty());
    }

    #[test]
    fn timers_that_ran_together_are_not_added_up() {
        let mut w = timer(1.5);
        w.profile.io[0].total_s = 18.0;
        assert!(kinds(&w).is_empty());
    }

    #[test]
    fn sleeps_of_a_pool_count_for_the_time_the_function_was_seen() {
        let mut w = World::new(0.6);
        w.code(FILE, vec![sym("download", 2, 4)]);
        w.project(FILE, "download", 0.45, 0.45);
        sleeping(&mut w, "download", 3, 16, 3.2);
        let found = crate::detect(&w.input());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].detector, "idle-wait");
        assert!(found[0].summary.contains("side by side"), "{}", found[0].summary);
        crate::testkit::close(found[0].share, 0.75);
    }

    #[test]
    fn a_short_pause_is_not_reported() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("f", 1, 4)]);
        sleeping(&mut w, "f", 2, 1, 0.9);
        assert!(kinds(&w).is_empty());
    }

    fn locked(on_lock_s: f64) -> World {
        let mut w = World::new(2.0);
        w.code(FILE, vec![sym("write_row", 4, 8).smell(SmellKind::LockAcquire, 6)]);
        let at = w.project(FILE, "write_row", 16.0, 16.0) as usize;
        let f: &mut FunctionStat = &mut w.profile.functions[at];
        f.lines.insert(6, on_lock_s);
        f.lines.insert(7, 16.0 - on_lock_s);
        sleeping(&mut w, "write_row", 7, 200, 16.0 - on_lock_s);
        w
    }

    #[test]
    fn time_on_the_line_that_takes_a_lock_is_a_lock_wait_and_not_computing() {
        let w = locked(14.0);
        assert_eq!(kinds(&w), one("lock-wait", "write_row"));
        let f = &LockWait.detect(&w.input())[0];
        assert_eq!(f.locations[0].line, 6);
        assert!(f.evidence.iter().any(|e| e.label.ends_with("asleep")), "{f:?}");
    }

    #[test]
    fn a_lock_nobody_waited_for_is_not_reported() {
        let w = locked(0.0);
        assert!(LockWait.detect(&w.input()).is_empty());
    }

    fn timer(idle_s: f64) -> World {
        let mut w = World::new(2.0);
        w.code(FILE, vec![sym("pause", 1, 6)]);
        sleeping(&mut w, "pause", 3, 10, 1.0);
        w.profile.io[0].key = TIMER.into();
        let idle = w.func("<v8>", "(idle)", fa_core::profile::Origin::Runtime, idle_s, idle_s);
        if idle_s > 0.0 {
            w.stack(&[idle], idle_s);
        }
        w
    }

    #[test]
    fn a_timer_counts_only_as_far_as_the_program_was_idle() {
        assert_eq!(kinds(&timer(1.5)), one("idle-wait", "pause"));
        // The timer ran while the program computed: nobody waited for it.
        assert!(kinds(&timer(0.0)).is_empty());
    }
}
