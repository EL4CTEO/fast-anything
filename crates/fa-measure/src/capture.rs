//! Recording real calls: what the target functions are given during the workload and during the
//! project's own tests, kept as cases for the referee to replay. The recordings supply inputs and
//! the outside world's answers; the judge of a candidate is always the original code run again.

use crate::run::{self, Hygiene, RunSpec};
use anyhow::Context as _;
mod spool;
#[cfg(test)]
use fa_core::capture::Case;
use fa_core::capture::{CaptureInfo, CaseOrigin, TargetCapture};
use fa_core::graph::SymbolRef;
use fa_core::protocol::{ProbeMode, ProbeSpec};
use fa_core::{Progress, Project, Workload};
use spool::{Record, Sample};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let chunk = <[u8; 8]>::try_from(&bytes[..8]).unwrap();
            self.hash = (self.hash.rotate_left(5) ^ u64::from_ne_bytes(chunk)).wrapping_mul(Self::K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = <[u8; 4]>::try_from(&bytes[..4]).unwrap();
            self.hash = (self.hash.rotate_left(5) ^ (u32::from_ne_bytes(chunk) as u64)).wrapping_mul(Self::K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            self.hash = (self.hash.rotate_left(5) ^ (b as u64)).wrapping_mul(Self::K);
        }
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// How long the project's tests may run when `checks.timeout` does not say.
const TEST_TIMEOUT: Duration = Duration::from_secs(600);

/// What to record, and where.
#[derive(Debug, Clone)]
pub struct CaptureOptions<'a> {
    /// The task the recordings belong to: they are kept in `project.layout.capture_dir(task_id)`.
    pub task_id: &'a str,
    /// The functions whose calls are recorded.
    pub targets: &'a [SymbolRef],
    /// The workload that makes the calls.
    pub workload: &'a Workload,
    /// The tree to run in (usually the task's base tree).
    pub tree: &'a Path,
    /// What is done to the tree before each run.
    pub hygiene: Hygiene,
    /// Seeds the choice of which cases are held out, so the same recording splits the same way.
    pub seed: u64,
}

/// Records the calls of `opts.targets` and splits them into the cases an agent may read
/// (`visible.jsonl`) and the cases only the referee reads (`held-out.jsonl`), both written to
/// `project.layout.capture_dir(task_id)`. `CaptureInfo::dir` is that folder relative to
/// `project.layout.fast_dir()` (`captures/<task>`).
///
/// 1. The workload runs under the probe in mode capture, with edge cases on. A workload that
///    fails is Fault `workload-failed`.
/// 2. When `capture.tests` is on and `checks.test` exists, the test command runs the same way
///    (edge cases off): tests are written for the corner inputs a normal run rarely sees. Their
///    cases get the origin `Test`. A failing or unrunnable test run is only a warning.
/// 3. Per target: duplicates (same call) are dropped keeping the first; at most `capture.limit`
///    recorded and test cases are kept together, at least a third of them from tests when tests
///    produced any; edge cases come on top, up to `capture.limit` more. Ids are `r1..`, `t1..`
///    and `e1..`. Cases with a value that is not data are counted, not kept.
///    The tests start from a tree that has had the same hygiene as the workload; they leave it as
///    they leave it, and every later run applies its own hygiene.
/// 4. `proof.holdout` of the usable cases are held out (at least one when there are three or
///    more, always leaving one to read), chosen by a shuffle seeded from `opts.seed` and the
///    target, so that each side sees every kind of case there is enough of: by origin, and
///    raised or returned.
pub fn capture(project: &Project, opts: &CaptureOptions<'_>, progress: &dyn Progress) -> anyhow::Result<CaptureInfo> {
    let config = &project.config;
    let dir = project.layout.capture_dir(opts.task_id);
    let raw = dir.join("raw");
    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    progress.step(&format!("recording real calls of {} function(s)", opts.targets.len()));

    let mut targets: Vec<SymbolRef> = Vec::new();
    let mut target_ids: FxHashSet<String> = FxHashSet::default();
    for target in opts.targets {
        let id = target.id();
        if target_ids.insert(id) {
            targets.push(target.clone());
        }
    }

    // 1. the workload
    progress.detail(&format!("running {} under the recorder", crate::run::named(opts.workload)));
    let probe = ProbeSpec {
        mode: ProbeMode::Capture,
        targets: targets.clone(),
        limit: config.capture.limit,
        effects: config.capture.effects,
        edge_cases: true,
        ..ProbeSpec::default()
    };
    let workload_dir = raw.join("workload");
    let mut spec = RunSpec::new(opts.tree, opts.workload, opts.hygiene, &workload_dir);
    spec.probe = Some(probe.clone());
    let ran = run::run(project, &spec, progress)?;
    if !ran.ok {
        return Err(run::workload_failed(&ran, opts.workload).into());
    }
    if let Some(digest) = ran.compared_stdout(opts.workload)? {
        std::fs::write(dir.join("stdout.hash"), digest)?;
    }
    let mut build_flags = fa_core::protocol::BuildFlags::new();
    let mut calls_seen: FxHashMap<String, u64> = FxHashMap::default();
    for report in &ran.reports {
        for (id, flags) in &report.build_flags {
            if !target_ids.contains(id.as_str()) {
                continue;
            }
            anyhow::ensure!(flags.len() <= 8 && flags.keys().all(|key| key.len() <= 32), "invalid build flags");
            if let Some(previous) = build_flags.insert(id.clone(), flags.clone()) {
                anyhow::ensure!(
                    previous == *flags,
                    "conflicting build flags for {id}. Use one workload configuration per trial."
                );
            }
        }
        for (id, count) in &report.calls_seen {
            let n = count.as_u64().unwrap_or(0);
            *calls_seen.entry(id.clone()).or_default() += n;
        }
    }
    let mut from_workload: Vec<Record> = Vec::new();
    for file in &ran.case_files {
        spool::index(file, &mut from_workload)?;
    }
    for case in &mut from_workload {
        if case.origin != CaseOrigin::Edge {
            case.origin = CaseOrigin::Recorded;
        }
    }

    // 2. the project's own tests
    let mut from_tests: Vec<Record> = Vec::new();
    let mut tests_ok = None;
    if config.capture.tests
        && let Some(test) = &config.checks.test
    {
        progress.detail("running the project's tests under the recorder");
        // The workload changed the tree; the tests start from the same place it did.
        for problem in run::tidy(project, opts.tree, opts.workload, opts.hygiene, progress)? {
            progress.warn(&problem);
        }
        let test_dir = raw.join("tests");
        let probe = ProbeSpec { edge_cases: false, ..probe };
        let timeout = config.checks.timeout.map_or(TEST_TIMEOUT, |t| t.duration());
        match run::run_check(project, opts.tree, test, timeout, Some((&probe, &test_dir))) {
            Ok(check) => {
                tests_ok = Some(check.ok);
                if !check.ok {
                    let first = check.summary.lines().last().unwrap_or_default();
                    progress.warn(&format!(
                        "the project's tests failed, so the calls they made are used only as far as they got ({first})"
                    ));
                }
                for file in case_files(&test_dir)? {
                    spool::index(&file, &mut from_tests)?;
                }
            }
            Err(error) => {
                tests_ok = Some(false);
                progress.warn(&format!("the project's tests could not run, so their calls are missing: {error:#}"));
            }
        }
        for case in &mut from_tests {
            if case.origin != CaseOrigin::Edge {
                case.origin = CaseOrigin::Test;
            }
        }
    }

    // 3 and 4. per target
    // As the contract says: a folder under `.fast/`, so the value still means something when the
    // project moves.
    let kept_in = dir.strip_prefix(project.layout.fast_dir()).unwrap_or(&dir);
    let mut info = CaptureInfo { dir: kept_in.to_string_lossy().replace('\\', "/"), tests_ok, targets: Vec::new() };
    let (mut visible, mut held_out): (Vec<Record>, Vec<Record>) = (Vec::new(), Vec::new());
    let mut workload_by_target: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    for (i, c) in from_workload.iter().enumerate() {
        workload_by_target.entry(c.target.as_str()).or_default().push(i);
    }
    let mut tests_by_target: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    for (i, c) in from_tests.iter().enumerate() {
        tests_by_target.entry(c.target.as_str()).or_default().push(i);
    }
    let limit = usize::try_from(config.capture.limit).unwrap_or(usize::MAX);
    for (n, target) in targets.iter().enumerate() {
        progress.tick(n as u64, targets.len() as u64);
        let id = target.id();
        let w_idx = workload_by_target.get(id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let t_idx = tests_by_target.get(id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let kept = select_indexed(&from_workload, w_idx, &from_tests, t_idx, limit);
        let unusable = u32::try_from(kept.unusable).unwrap_or(u32::MAX);
        let (seen, held) = split(kept.cases, config.proof.holdout.0, opts.seed, &id);
        let all = || seen.iter().chain(held.iter());
        info.targets.push(TargetCapture {
            target: id.clone(),
            calls_seen: calls_seen.get(&id).copied().unwrap_or(0),
            visible: u32::try_from(seen.len()).unwrap_or(u32::MAX),
            held_out: u32::try_from(held.len()).unwrap_or(u32::MAX),
            from_tests: u32::try_from(all().filter(|c| c.origin == CaseOrigin::Test).count()).unwrap_or(u32::MAX),
            unusable,
            mutates: all().any(|c| c.mutates),
            has_effects: all().any(|c| c.effects),
            nondeterministic: false,
        });
        visible.extend(seen);
        held_out.extend(held);
    }
    build_flags.retain(|_, flags| !flags.is_empty());
    let flag_path = dir.join("build-flags.json");
    if !build_flags.is_empty() {
        std::fs::write(&flag_path, serde_json::to_vec(&build_flags)?)?;
    } else if flag_path.exists() {
        std::fs::remove_file(flag_path)?;
    }
    spool::write(&dir.join("visible.jsonl"), visible)?;
    spool::write(&dir.join("held-out.jsonl"), held_out)?;
    // The raw recordings are in the two files now.
    let _ = fa_sys::fs::remove_dir_all(&raw);
    progress.done(&format!("{} cases kept", info.total_cases()));
    Ok(info)
}

/// Every `cases-*.jsonl` in a folder, by name.
fn case_files(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy())
                    .is_some_and(|n| n.starts_with("cases-") && n.ends_with(".jsonl"))
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).with_context(|| format!("could not read {}", dir.display())),
    };
    files.sort();
    Ok(files)
}

/// The cases kept for one target, with ids, and how many were unusable.
#[derive(Debug, Default)]
struct Kept<T> {
    cases: Vec<T>,
    unusable: usize,
}

/// Picks the cases of one target to keep: see [`capture`], step 3. Only usable cases are kept.
#[cfg(test)]
fn select<T: Sample>(workload: &[T], tests: &[T], limit: usize) -> Kept<T> {
    let w_idx: Vec<usize> = (0..workload.len()).collect();
    let t_idx: Vec<usize> = (0..tests.len()).collect();
    select_indexed(workload, &w_idx, tests, &t_idx, limit)
}

/// Indexed variant of [`select`] used by [`capture`] to avoid scanning all records per target.
fn select_indexed<T: Sample>(workload: &[T], w_idx: &[usize], tests: &[T], t_idx: &[usize], limit: usize) -> Kept<T> {
    let unusable =
        w_idx.iter().map(|&i| &workload[i]).chain(t_idx.iter().map(|&i| &tests[i])).filter(|c| !c.usable()).count();
    let mut seen: FxHashSet<T::Key> = FxHashSet::default();
    let mut fresh = |source: &[T], idx: &[usize], edge: bool| -> Vec<T> {
        let mut out = Vec::new();
        for &i in idx {
            let c = &source[i];
            if c.usable()
                && (c.origin() == CaseOrigin::Edge) == edge
                && let Some(key) = c.input_key()
                && seen.insert(key)
            {
                out.push(c.clone());
            }
        }
        out
    };
    let recorded = fresh(workload, w_idx, false);
    let tested = fresh(tests, t_idx, false);
    let mut edges = fresh(workload, w_idx, true);
    edges.extend(fresh(tests, t_idx, true));

    let (take_recorded, take_tested) = quota(recorded.len(), tested.len(), limit);
    let mut cases = Vec::new();
    for (prefix, list, take) in [("r", recorded, take_recorded), ("t", tested, take_tested)] {
        for (n, mut case) in spread(list, take).into_iter().enumerate() {
            case.number(format!("{prefix}{}", n + 1));
            cases.push(case);
        }
    }
    for (n, mut case) in spread(edges, limit).into_iter().enumerate() {
        case.number(format!("e{}", n + 1));
        cases.push(case);
    }
    Kept { cases, unusable }
}

/// How many recorded and how many test cases to keep out of what there is, within `limit` in
/// all. When tests produced any, a third of the limit is kept for them.
fn quota(recorded: usize, tested: usize, limit: usize) -> (usize, usize) {
    if tested == 0 {
        return (recorded.min(limit), 0);
    }
    let reserved = tested.min(limit.div_ceil(3));
    let take_recorded = recorded.min(limit - reserved);
    (take_recorded, tested.min(limit - take_recorded))
}

/// `take` of the items, evenly spread over the list (all of them when there are no more than
/// `take`), so the kept ones do not all come from the start of the run.
fn spread<T>(items: Vec<T>, take: usize) -> Vec<T> {
    let len = items.len();
    if len <= take {
        return items;
    }
    if take == 0 {
        return Vec::new();
    }
    let mut chosen: Vec<usize> = (0..take).map(|i| i * len / take).collect();
    chosen.dedup();
    let mut out = Vec::with_capacity(chosen.len());
    let mut next_chosen = 0;
    for (i, item) in items.into_iter().enumerate() {
        if chosen[next_chosen] == i {
            out.push(item);
            next_chosen += 1;
            if next_chosen == chosen.len() {
                break;
            }
        }
    }
    out
}

/// How many of `n` usable cases are held out.
fn holdout_count(n: usize, share: f64) -> usize {
    if n == 0 || share <= 0.0 {
        return 0;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a share of a small count, never negative"
    )]
    let mut held = (share * n as f64).round() as usize;
    if n >= 3 {
        held = held.max(1);
    }
    held.min(n - 1)
}

/// Splits cases into (visible, held out). The held-out ones are drawn from a shuffle seeded from
/// `seed` and the target, within groups of the same origin and the same way of ending (raised or
/// returned): each group with at least two cases puts one on each side first, then the rest is
/// shared out in proportion.
fn split<T: Sample>(cases: Vec<T>, share: f64, seed: u64, target: &str) -> (Vec<T>, Vec<T>) {
    let n = cases.len();
    let want = holdout_count(n, share);
    if want == 0 {
        return (cases, Vec::new());
    }
    let mut rng = fastrand::Rng::with_seed(fa_core::fnv64(format!("{seed}:{target}").as_bytes()));
    let mut groups: BTreeMap<(u8, bool), Vec<usize>> = BTreeMap::new();
    for (at, case) in cases.iter().enumerate() {
        let rank = match case.origin() {
            CaseOrigin::Recorded => 0,
            CaseOrigin::Test => 1,
            CaseOrigin::Edge => 2,
            CaseOrigin::Fuzz => 3,
        };
        groups.entry((rank, case.raised())).or_default().push(at);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().collect();
    for group in &mut groups {
        rng.shuffle(group);
    }
    let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
    let mut held = vec![0_usize; groups.len()];
    let mut left = want;

    // One on each side for every group that can spare it, the biggest groups first.
    let mut by_size: Vec<usize> = (0..groups.len()).collect();
    by_size.sort_by(|a, b| sizes[*b].cmp(&sizes[*a]).then(a.cmp(b)));
    for &g in &by_size {
        if left > 0 && sizes[g] >= 2 {
            held[g] = 1;
            left -= 1;
        }
    }
    // The rest in proportion, never emptying a group that has two or more; and, when that is not
    // enough, from anywhere (the visible side always keeps at least one case overall).
    for keep_one in [true, false] {
        while left > 0 {
            #[allow(clippy::cast_precision_loss, reason = "counts of cases")]
            let wanted = |g: usize| want as f64 * sizes[g] as f64 / n as f64 - held[g] as f64;
            let room = |g: usize| {
                if keep_one && sizes[g] >= 2 {
                    sizes[g] - 1
                } else if keep_one {
                    0
                } else {
                    sizes[g]
                }
            };
            let best = (0..groups.len())
                .filter(|&g| held[g] < room(g))
                .max_by(|&a, &b| wanted(a).total_cmp(&wanted(b)).then(b.cmp(&a)));
            let Some(g) = best else { break };
            held[g] += 1;
            left -= 1;
        }
    }

    let mut is_held = vec![false; n];
    for (g, group) in groups.iter().enumerate() {
        for &at in &group[..held[g]] {
            is_held[at] = true;
        }
    }
    let (mut visible, mut hidden) = (Vec::new(), Vec::new());
    for (at, case) in cases.into_iter().enumerate() {
        if is_held[at] { hidden.push(case) } else { visible.push(case) }
    }
    (visible, hidden)
}

#[cfg(test)]
mod tests;
