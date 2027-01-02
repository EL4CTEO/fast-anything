//! Measuring: run a workload clean a few times, once under the probe, once more to count calls,
//! and turn what the probes wrote into one [`Profile`].

use crate::run::{self, Hygiene, RunSpec};
use fa_core::graph::{FileIndex, Graph, Symbol, SymbolRef};
use fa_core::profile::{
    AllocStat, CleanUsage, Edge, FunctionStat, ImportStat, IoGroup, IoKind, Origin, Profile, RunSample, Stack, TestStat,
};
use fa_core::protocol::{ProbeMode, ProbeReport, ProbeSpec};
use fa_core::{Language, Progress, Project, Workload};
use fa_sys::proc::Io;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;

/// Fast non-cryptographic hasher for internal profile-assembly maps.
#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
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
            self.add(u64::from_ne_bytes(chunk));
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = <[u8; 4]>::try_from(&bytes[..4]).unwrap();
            self.add(u32::from_ne_bytes(chunk) as u64);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let chunk = <[u8; 2]>::try_from(&bytes[..2]).unwrap();
            self.add(u16::from_ne_bytes(chunk) as u64);
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(b as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

#[inline]
fn fx_u64(key: u64) -> u64 {
    let mut h = FxHasher::default();
    h.write_u64(key);
    h.finish()
}

#[inline]
fn norm_path_cow(path: &str) -> Cow<'_, str> {
    if path.contains('\\') {
        Cow::Owned(fa_core::norm_path(path))
    } else {
        Cow::Borrowed(path.strip_prefix("./").unwrap_or(path))
    }
}

/// Compact single-or-multi index bucket used to avoid cloning keys (`Vec<u32>`, `String`) on hits.
#[derive(Clone, Copy)]
enum IndexSlot {
    One(usize),
    Many(usize),
}

/// Pre-indexed view of [`Graph`] for O(1) file/symbol lookup and span-sorted enclosing lookup.
struct FileLookup<'g> {
    file: &'g FileIndex,
    by_name: FxHashMap<&'g str, &'g Symbol>,
    name_count: FxHashMap<&'g str, u32>,
    /// Callable symbols sorted stably by `s.lines()` ascending so the first match equals
    /// `Graph::enclosing`.
    spans: Vec<&'g Symbol>,
}

struct GraphLookup<'g> {
    files: FxHashMap<&'g str, FileLookup<'g>>,
}

impl<'g> GraphLookup<'g> {
    fn new(graph: &'g Graph) -> Self {
        let mut files = FxHashMap::with_capacity_and_hasher(graph.files.len(), Default::default());
        for file in &graph.files {
            files.entry(file.path.as_str()).or_insert_with(|| {
                let mut by_name: FxHashMap<&'g str, &'g Symbol> =
                    FxHashMap::with_capacity_and_hasher(file.symbols.len(), Default::default());
                let mut name_count: FxHashMap<&'g str, u32> =
                    FxHashMap::with_capacity_and_hasher(file.symbols.len(), Default::default());
                let mut spans: Vec<&'g Symbol> = Vec::new();
                for sym in &file.symbols {
                    by_name.entry(sym.name.as_str()).or_insert(sym);
                    *name_count.entry(sym.name.as_str()).or_insert(0) += 1;
                    if sym.is_callable() {
                        spans.push(sym);
                    }
                }
                spans.sort_by_key(|s| s.lines());
                FileLookup { file, by_name, name_count, spans }
            });
        }
        Self { files }
    }

    #[inline]
    fn file(&self, path: &str) -> Option<&FileLookup<'g>> {
        self.files.get(path)
    }

    #[inline]
    fn find_parts(&self, file: &str, name: &str) -> Option<(&'g FileIndex, &'g Symbol)> {
        let entry = self.files.get(file)?;
        let &sym = entry.by_name.get(name)?;
        Some((entry.file, sym))
    }

    #[inline]
    fn enclosing(&self, file: &str, line: u32) -> Option<&'g Symbol> {
        let entry = self.files.get(file)?;
        entry.spans.iter().copied().find(|s| s.line <= line && line <= s.end_line)
    }
}

/// The pseudo function the probes use to account for their own work.
const PROBE_FILE: &str = "<fast-anything>";
const PROBE_NAME: &str = "(probe)";
/// Most call stacks a profile keeps.
const MAX_STACKS: usize = 2000;
/// Above this share of the run, the probes' own cost is worth telling the user about.
const PROBE_NOTE_SHARE: f64 = 0.05;

/// How a measurement is made.
#[derive(Debug, Clone)]
pub struct MeasureOptions {
    /// Runs without the probe, to know how long the workload really takes.
    pub clean_runs: u32,
    /// Also count calls and distinct arguments of the busiest project functions.
    pub census: bool,
    /// How many functions the census watches.
    pub census_top: u32,
    /// Check short-lived allocation sites in observed modules with spare census slots.
    pub memory_census: bool,
    /// Seconds between stack samples; `None` leaves it to the probe's default.
    pub interval_s: Option<f64>,
    /// Also attribute memory allocations to functions (slower).
    pub alloc: bool,
    /// Watch child processes during the same sampled run, on supported platforms.
    pub monitor_children: bool,
    /// What is done to the tree before each run.
    pub hygiene: Hygiene,
    /// Ask git for the commit of the tree and whether it has changes, to note them in the profile.
    pub commit: bool,
}

impl Default for MeasureOptions {
    /// Three clean runs, a census of the 40 busiest functions, the careful hygiene for the user's
    /// own checkout.
    fn default() -> MeasureOptions {
        MeasureOptions {
            clean_runs: 3,
            census: true,
            census_top: 40,
            memory_census: false,
            interval_s: None,
            alloc: false,
            monitor_children: false,
            hygiene: Hygiene::checkout(),
            commit: true,
        }
    }
}

/// What [`assemble`] needs to know about the run that is not in the probe reports.
#[derive(Debug, Clone, Default)]
pub struct ProfileMeta {
    /// Run id: `m` and the start time in base 36.
    pub id: String,
    /// The name of the workload.
    pub workload: String,
    /// The commit the tree was on.
    pub commit: Option<String>,
    /// The tree had uncommitted changes.
    pub dirty: bool,
    /// When the measurement began, in milliseconds since the epoch.
    pub started_ms: u64,
    /// The run under the probe, as measured from outside.
    pub sample: RunSample,
    /// The median of the clean runs, when there were any.
    pub clean_wall_s: Option<f64>,
    /// What the clean runs used besides time.
    pub clean_usage: Option<CleanUsage>,
}

#[cfg(test)]
/// Measures `workload` in `tree`: warm-up runs, `clean_runs` runs without the probe, one run under
/// the probe, and (with `census`) one run that counts calls of the busiest project functions.
///
/// The run folders are `project.layout.run_dir(id)` with `clean-1`.., `profile` and `census`
/// inside. A run that is not ok is Fault `workload-failed`. When no probe reported (the workload
/// is not in a supported language), the profile is still returned, with a note saying so.
pub fn measure(
    project: &Project,
    workload: &Workload,
    tree: &Path,
    graph: Option<&Graph>,
    opts: &MeasureOptions,
    progress: &dyn Progress,
) -> anyhow::Result<Profile> {
    measure_with_observation(project, workload, tree, |_| graph, opts, progress)
}

/// The indexing hook also receives any OS observations from this same sampled run.
pub fn measure_with_observation<'g>(
    project: &Project,
    workload: &Workload,
    tree: &Path,
    index: impl FnOnce(&run::Run) -> Option<&'g Graph>,
    opts: &MeasureOptions,
    progress: &dyn Progress,
) -> anyhow::Result<Profile> {
    progress.step(&format!("measuring {}", crate::run::named(workload)));
    let started_ms = fa_core::now_ms();
    let (id, dir) = fresh_run_dir(project, started_ms)?;
    let (commit, dirty) = if opts.commit { git_state(tree) } else { (None, false) };

    for n in 1..=workload.warmup {
        progress.detail(&format!("warm-up run {n} of {}", workload.warmup));
        run::warm(project, tree, workload, opts.hygiene)?;
    }

    let mut clean = None;
    let mut stdout_checks = std::collections::BTreeMap::new();
    let mut walls: Vec<f64> = Vec::new();
    let mut used: Vec<(RunSample, Option<Io>)> = Vec::new();
    for n in 1..=opts.clean_runs {
        progress.detail(&format!("clean run {n} of {}", opts.clean_runs));
        progress.tick(u64::from(n - 1), u64::from(opts.clean_runs));
        let out = dir.join(format!("clean-{n}"));
        let spec = RunSpec::new(tree, workload, opts.hygiene, &out);
        let result = run::settled(project, &spec, run::TOLD, progress)?;
        if !result.ok {
            return Err(run::workload_failed(&result, workload).into());
        }
        if let Some(output) = result.compared_stdout(workload)? {
            if let Some(previous) = &clean {
                *stdout_checks.entry("baseline".to_owned()).or_insert(true) &= previous == &output;
            } else {
                clean = Some(output);
            }
        }
        walls.push(result.sample.wall_s);
        used.push((result.sample, result.io));
    }
    let clean_wall_s = median(&walls);

    progress.detail("run under the probe");
    let probe = ProbeSpec {
        mode: ProbeMode::Profile,
        io: true,
        alloc: opts.alloc,
        interval_s: opts.interval_s.unwrap_or(ProbeSpec::default().interval_s),
        ..ProbeSpec::default()
    };
    let out = dir.join("profile");
    let mut spec = RunSpec::new(tree, workload, opts.hygiene, &out);
    spec.probe = Some(probe);
    spec.monitor_children = opts.monitor_children;
    let profiled = run::run(project, &spec, progress)?;
    if !profiled.ok {
        return Err(run::workload_failed(&profiled, workload).into());
    }
    let meta = ProfileMeta {
        id,
        workload: workload.name.clone(),
        commit,
        dirty,
        started_ms,
        sample: profiled.sample.clone(),
        clean_wall_s,
        clean_usage: clean_usage(&used),
    };
    let mut problems = profiled.problems.clone();
    if clean.is_some() {
        stdout_checks.insert("profile".to_owned(), profiled.compared_stdout(workload)? == clean);
    }
    let graph = index(&profiled);
    let mut profile = assemble(&profiled.reports, &[], graph, meta.clone());

    if opts.census && opts.census_top > 0 {
        let mut targets = census_targets(&profile, graph, opts.census_top as usize);
        let spare = (opts.census_top as usize).saturating_sub(targets.len());
        let extra = if opts.memory_census && spare > 0 && clean.is_some() && stdout_checks.values().all(|ok| *ok) {
            memory_targets(&profile, &profiled.reports, graph, spare)
        } else {
            Vec::new()
        };
        targets.extend(extra.iter().cloned());
        if !targets.is_empty() {
            progress.detail(&format!("counting the calls of {} functions", targets.len()));
            let probe = ProbeSpec {
                mode: ProbeMode::Census,
                targets,
                interval_s: opts.interval_s.unwrap_or(ProbeSpec::default().interval_s),
                ..ProbeSpec::default()
            };
            let out = dir.join("census");
            let mut spec = RunSpec::new(tree, workload, opts.hygiene, &out);
            spec.probe = Some(probe);
            let counted = run::run(project, &spec, progress)?;
            // Counting changes the program more than sampling does. The profile is good either way.
            if !counted.ok {
                problems
                    .push("Calls were not counted: the command failed while its functions were watched.".to_owned());
            } else if clean.is_some() {
                stdout_checks.insert("census".to_owned(), counted.compared_stdout(workload)? == clean);
            }
            problems.extend(counted.problems.iter().cloned());
            // A different result can mean a different code path. Do not mix
            // counts from that run into the sampled call graph.
            if counted.ok && stdout_checks.values().all(|ok| *ok) {
                profile = assemble(&profiled.reports, &counted.reports, graph, meta);
                include_confirmed_calls(&mut profile, &counted.reports, extra);
            }
        }
    }
    profile.stdout_checks = stdout_checks;
    for problem in problems {
        if !profile.notes.contains(&problem) {
            profile.notes.push(problem);
        }
    }
    progress.done(&format!("{} processes reported", profile.processes));
    Ok(profile)
}

/// A run id that is not in use yet, with its folder, which this call creates: two measurements
/// that start in the same millisecond cannot get the same one, because making the folder is the
/// claim.
fn fresh_run_dir(project: &Project, started_ms: u64) -> anyhow::Result<(String, std::path::PathBuf)> {
    use anyhow::Context as _;
    let mut ms = started_ms;
    loop {
        let id = format!("m{}", base36(ms));
        let dir = project.layout.run_dir(&id);
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
        }
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => ms += 1,
            Err(error) => return Err(error).with_context(|| format!("could not create {}", dir.display())),
        }
    }
}

/// `n` in base 36, lower case.
fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8_lossy(&out).into_owned()
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 { sorted[mid] } else { (sorted[mid - 1] + sorted[mid]) / 2.0 })
}

/// The readings of the clean runs, see [`CleanUsage`]. Nothing when no run gave any.
fn clean_usage(runs: &[(RunSample, Option<Io>)]) -> Option<CleanUsage> {
    let middle = |values: Vec<u64>| {
        let mut sorted = values;
        sorted.sort_unstable();
        let mid = sorted.len() / 2;
        match sorted.len() {
            0 => None,
            n if n % 2 == 1 => Some(sorted[mid]),
            _ => Some(sorted[mid - 1].midpoint(sorted[mid])),
        }
    };
    let cpu: Vec<f64> = runs.iter().filter_map(|(sample, _)| sample.cpu_s).collect();
    let usage = CleanUsage {
        cpu_s: median(&cpu),
        peak_rss_bytes: runs.iter().filter_map(|(sample, _)| sample.peak_rss_bytes).max(),
        read_bytes: middle(runs.iter().filter_map(|(_, io)| io.map(|io| io.read_bytes)).collect()),
        write_bytes: middle(runs.iter().filter_map(|(_, io)| io.map(|io| io.write_bytes)).collect()),
    };
    (usage != CleanUsage::default()).then_some(usage)
}

/// The commit of `tree` and whether it has changes that are not committed (what fast-anything
/// itself keeps under `.fast/` does not count). Neither is known outside a git repository.
fn git_state(tree: &Path) -> (Option<String>, bool) {
    let tree = fa_sys::git::Tree::open(tree);
    let Ok(head) = tree.head() else { return (None, false) };
    let dirty = tree
        .changed_paths(&head)
        .map(|paths| paths.iter().any(|p| p != ".fast" && !p.starts_with(".fast/")))
        .unwrap_or(false);
    (Some(head), dirty)
}

/// The project functions with the most total time that are callable symbols of the graph (all of
/// them when there is no graph), at most `top`.
fn census_targets(profile: &Profile, graph: Option<&Graph>, top: usize) -> Vec<SymbolRef> {
    let lookup = graph.map(GraphLookup::new);
    profile
        .project_functions()
        .into_iter()
        .filter(|f| {
            lookup
                .as_ref()
                .is_none_or(|g| g.find_parts(&f.symbol.file, &f.symbol.name).is_some_and(|(_, sym)| sym.is_callable()))
        })
        .take(top)
        .map(|f| f.symbol.clone())
        .collect()
}

/// A split or collection builder can release all its storage between stack
/// samples. Check a bounded set of such sites in files seen by this workload.
/// A source match is only a request to count calls, never runtime evidence.
fn memory_targets(profile: &Profile, reports: &[ProbeReport], graph: Option<&Graph>, spare: usize) -> Vec<SymbolRef> {
    let Some(graph) = graph else { return Vec::new() };
    let lookup = GraphLookup::new(graph);
    let observed: FxHashSet<Cow<'_, str>> = reports
        .iter()
        .flat_map(|report| {
            let files = report.functions.iter().filter(|f| f.project).map(|f| f.file.as_str());
            let imports = report.imports.iter().filter(|i| i.project).filter_map(|i| i.file.as_deref());
            files.chain(imports).map(norm_path_cow)
        })
        .collect();
    let sampled: FxHashSet<(&str, &str)> = profile
        .functions
        .iter()
        .filter(|f| f.origin == Origin::Project)
        .map(|f| (f.symbol.file.as_str(), f.symbol.name.as_str()))
        .collect();
    let mut ranked = BTreeSet::new();
    for file in graph.files.iter().filter(|f| f.parse_errors == 0 && observed.contains(f.path.as_str())) {
        let name_counts = lookup.file(&file.path).map(|fl| &fl.name_count);
        for symbol in &file.symbols {
            let key = (file.path.as_str(), symbol.name.as_str());
            let unique = name_counts.and_then(|m| m.get(symbol.name.as_str()).copied()).is_some_and(|c| c == 1);
            if !symbol.is_callable() || symbol.line == 0 || !unique || sampled.contains(&key) {
                continue;
            }
            let priority = symbol
                .calls
                .iter()
                .filter_map(|call| match call.callee.rsplit('.').next()? {
                    "split" | "rsplit" => Some(0),
                    "map" | "filter" | "reduce" | "concat" | "sort" | "sorted" | "range" | "list" => Some(1),
                    _ => None,
                })
                .min();
            if let Some(rank) = priority {
                ranked.insert((rank, key, symbol.line));
                if ranked.len() > spare.min(8) {
                    ranked.pop_last();
                }
            }
        }
    }
    ranked.into_iter().map(|(_, (file, name), line)| SymbolRef::new(file, name, line)).collect()
}

/// Count only exact, positive hits from the requested targets. Leave both
/// timing and input diversity unknown. No sample or edge is synthesized.
fn include_confirmed_calls(profile: &mut Profile, reports: &[ProbeReport], targets: Vec<SymbolRef>) {
    if targets.is_empty() {
        return;
    }
    let mut counts: FxHashMap<(Cow<'_, str>, &str, u32), u64> = FxHashMap::default();
    for report in reports {
        for f in &report.functions {
            if f.project
                && let Some(calls) = f.calls
            {
                let entry = counts.entry((norm_path_cow(&f.file), f.name.as_str(), f.line)).or_default();
                *entry = entry.saturating_add(calls);
            }
        }
    }
    let mut existing: FxHashSet<String> =
        profile.functions.iter().filter(|f| f.origin == Origin::Project).map(|f| f.symbol.id()).collect();
    for symbol in targets {
        let count = {
            let key = (Cow::Borrowed(symbol.file.as_str()), symbol.name.as_str(), symbol.line);
            counts.get(&key).copied()
        };
        if count.is_some_and(|c| c > 0) && existing.insert(symbol.id()) {
            profile.functions.push(FunctionStat {
                symbol,
                origin: Origin::Project,
                calls: count,
                ..FunctionStat::default()
            });
        }
    }
}

// ---------------------------------------------------------------------------------- assemble

/// Turns what the probes wrote into one profile. `reports` are the runs under the probe in mode
/// profile (one per process); `census` the reports of a counting run, which only add calls and
/// distinct argument counts.
///
/// - Functions are merged across processes: project code by file and name, everything else by
///   file, line and name; times are summed. A project function the code map does not know under
///   that name takes the name of the symbol that encloses its line, except module-level code
///   (`<module>`), which keeps its own name. A function that took another's name this way adds
///   its own time to it, and nothing else: it was already inside the other's total time, it was
///   not a call of the other, and an edge or a stack frame between the two is not a recursion.
/// - The probes' own cost (the `(probe)` pseudo function) is taken out of functions, stacks and
///   edges, and out of the run's wall time (never below the clean wall time).
/// - Stacks are merged when identical, heaviest first, at most 2,000.
pub fn assemble(reports: &[ProbeReport], census: &[ProbeReport], graph: Option<&Graph>, meta: ProfileMeta) -> Profile {
    let mut merge = Merge::new(graph);
    if let Some(first) = reports.first() {
        merge.functions.reserve(first.functions.len());
        merge.fn_index.reserve(first.functions.len());
        merge.edges.reserve(first.edges.len());
        merge.edge_index.reserve(first.edges.len());
        merge.stacks.reserve(first.stacks.len().min(4096));
        merge.stack_index.reserve(first.stacks.len().min(4096));
    }
    for report in reports {
        merge.report(report);
    }
    for report in census {
        merge.census(report);
    }
    merge.finish(reports, census, meta)
}

#[inline]
fn hash_pair_str(a: &str, b: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write(a.as_bytes());
    h.write_u8(0xff);
    h.write(b.as_bytes());
    h.finish()
}

#[inline]
fn hash_fn_other(file: &str, line: u32, name: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write_u8(1);
    h.write(file.as_bytes());
    h.write_u8(0xff);
    h.write_u32(line);
    h.write(name.as_bytes());
    h.finish()
}

#[inline]
fn hash_io_key(kind: IoKind, key: &str, file: Option<&str>, name: Option<&str>, line: Option<u32>) -> u64 {
    let mut h = FxHasher::default();
    h.write_u8(kind as u8);
    h.write(key.as_bytes());
    match file {
        Some(f) => {
            h.write_u8(1);
            h.write(f.as_bytes());
        }
        None => h.write_u8(0),
    }
    match name {
        Some(n) => {
            h.write_u8(1);
            h.write(n.as_bytes());
        }
        None => h.write_u8(0),
    }
    h.write_u32(line.unwrap_or(u32::MAX));
    h.finish()
}

#[inline]
fn hash_str(s: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write(s.as_bytes());
    h.finish()
}

#[inline]
fn hash_frames(frames: &[u32]) -> u64 {
    let mut h = FxHasher::default();
    h.write_usize(frames.len());
    let mut chunks = frames.chunks_exact(2);
    for pair in &mut chunks {
        h.write_u64(((pair[0] as u64) << 32) | (pair[1] as u64));
    }
    if let Some(&last) = chunks.remainder().first() {
        h.write_u32(last);
    }
    h.finish()
}

#[inline]
fn edge_key(caller: u32, callee: u32) -> u64 {
    ((caller as u64) << 32) | (callee as u64)
}

#[inline]
fn find_project_fn(functions: &[FunctionStat], bucket: IndexSlot, file: &str, name: &str) -> Option<usize> {
    let check = |at: usize| {
        let f = &functions[at];
        f.origin == Origin::Project && f.symbol.file == file && f.symbol.name == name
    };
    match bucket {
        IndexSlot::One(at) => check(at).then_some(at),
        IndexSlot::Many(start) => (start..functions.len()).find(|&at| check(at)),
    }
}

#[inline]
fn find_other_fn(functions: &[FunctionStat], bucket: IndexSlot, file: &str, line: u32, name: &str) -> Option<usize> {
    let check = |at: usize| {
        let f = &functions[at];
        f.origin != Origin::Project && f.symbol.file == file && f.symbol.line == line && f.symbol.name == name
    };
    match bucket {
        IndexSlot::One(at) => check(at).then_some(at),
        IndexSlot::Many(start) => (start..functions.len()).find(|&at| check(at)),
    }
}

#[inline]
fn insert_slot(map: &mut FxHashMap<u64, IndexSlot>, hash: u64, at: usize) {
    match map.entry(fx_u64(hash)) {
        std::collections::hash_map::Entry::Vacant(v) => {
            v.insert(IndexSlot::One(at));
        }
        std::collections::hash_map::Entry::Occupied(mut o) => {
            if let IndexSlot::One(first) = *o.get() {
                *o.get_mut() = IndexSlot::Many(first.min(at));
            }
        }
    }
}

#[derive(Default)]
struct Merge<'g> {
    graph: Option<GraphLookup<'g>>,
    functions: Vec<FunctionStat>,
    fn_index: FxHashMap<u64, IndexSlot>,
    edges: Vec<Edge>,
    edge_index: FxHashMap<u64, usize>,
    stacks: Vec<Stack>,
    stack_index: FxHashMap<u64, IndexSlot>,
    io: Vec<IoGroup>,
    io_index: FxHashMap<u64, IndexSlot>,
    imports: Vec<ImportStat>,
    import_index: FxHashMap<u64, IndexSlot>,
    allocs: Vec<AllocStat>,
    alloc_index: FxHashMap<u64, IndexSlot>,
    tests: Vec<TestStat>,
    test_index: FxHashMap<u64, IndexSlot>,
    /// What the counting run saw: per function, calls and distinct argument sets.
    counted: FxHashMap<usize, (Option<u64>, Option<u64>)>,
    counted_edges: FxHashMap<usize, Option<u64>>,
    /// Reusable per-report scratch buffers for `own_total` / `borrowed_total` (zero alloc per report).
    own_total: Vec<f64>,
    borrowed_total: Vec<f64>,
    total_stamp: Vec<u32>,
    total_gen: u32,
    total_touched: Vec<usize>,
    scratch_frames: Vec<u32>,
    probe_self_s: f64,
}

impl<'g> Merge<'g> {
    fn new(graph: Option<&'g Graph>) -> Self {
        Self { graph: graph.map(GraphLookup::new), ..Self::default() }
    }

    /// The name and definition line the code map gives to a place in a file: its own name when the
    /// map knows it, else the symbol that encloses the line, else what the probe said. Module-level
    /// code is never given another name: the probe puts it at line 1, where a function may start.
    /// The last value tells that the name is another function's.
    fn resolve<'a>(&self, file: &str, name: &'a str, line: u32) -> (Cow<'a, str>, u32, bool)
    where
        'g: 'a,
    {
        let Some(graph) = self.graph.as_ref() else { return (Cow::Borrowed(name), line, false) };
        if let Some((_, known)) = graph.find_parts(file, name) {
            return (Cow::Borrowed(name), known.line, false);
        }
        if name.starts_with("<module") || name == "(module)" {
            return (Cow::Borrowed(name), line, false);
        }
        match graph.enclosing(file, line) {
            Some(symbol) => (Cow::Borrowed(symbol.name.as_str()), symbol.line, true),
            None => (Cow::Borrowed(name), line, false),
        }
    }

    /// The merged index of a probe function, adding it when `add`, and whether it took the name of
    /// the function around it. `None` for the probes' own pseudo function.
    fn function(&mut self, f: &fa_core::protocol::ProbeFunction, add: bool) -> Option<(usize, bool)> {
        if f.file == PROBE_FILE && f.name == PROBE_NAME {
            return None;
        }
        if f.project {
            let file = norm_path_cow(&f.file);
            let (name, line, borrowed) = self.resolve(&file, &f.name, f.line);
            let h = hash_pair_str(&file, &name);
            if let Some(&slot) = self.fn_index.get(&fx_u64(h))
                && let Some(at) = find_project_fn(&self.functions, slot, &file, &name)
            {
                return Some((at, borrowed));
            }
            if !add {
                return None;
            }
            let at = self.functions.len();
            self.functions.push(FunctionStat {
                symbol: SymbolRef { file: file.into_owned(), name: name.into_owned(), line },
                origin: Origin::Project,
                ..FunctionStat::default()
            });
            insert_slot(&mut self.fn_index, h, at);
            Some((at, borrowed))
        } else {
            let h = hash_fn_other(&f.file, f.line, &f.name);
            if let Some(&slot) = self.fn_index.get(&fx_u64(h))
                && let Some(at) = find_other_fn(&self.functions, slot, &f.file, f.line, &f.name)
            {
                return Some((at, false));
            }
            if !add {
                return None;
            }
            let origin = match &f.package {
                Some(package) => Origin::Library(package.clone()),
                None => Origin::Runtime,
            };
            let at = self.functions.len();
            self.functions.push(FunctionStat {
                symbol: SymbolRef { file: f.file.clone(), line: f.line, name: f.name.clone() },
                origin,
                ..FunctionStat::default()
            });
            insert_slot(&mut self.fn_index, h, at);
            Some((at, false))
        }
    }

    fn report(&mut self, report: &ProbeReport) {
        let mut map: Vec<Option<usize>> = Vec::with_capacity(report.functions.len());
        // Per merged function, in this process: its own total time, and the longest total time of
        // the functions that took its name (those were already inside its own).
        self.total_gen = self.total_gen.wrapping_add(1);
        if self.total_gen == 0 {
            self.total_stamp.fill(0);
            self.total_gen = 1;
        }
        let stamp = self.total_gen;
        self.total_touched.clear();
        if self.total_stamp.len() < self.functions.len() + report.functions.len() {
            let target = self.functions.len() + report.functions.len();
            self.total_stamp.resize(target, 0);
            self.own_total.resize(target, 0.0);
            self.borrowed_total.resize(target, 0.0);
        }
        let mut has_probe = false;
        for f in &report.functions {
            if f.file == PROBE_FILE && f.name == PROBE_NAME {
                self.probe_self_s += f.self_s;
                has_probe = true;
            }
            let found = self.function(f, true);
            if let Some((at, borrowed)) = found {
                if at >= self.total_stamp.len() {
                    let new_len = at + 1;
                    self.total_stamp.resize(new_len, 0);
                    self.own_total.resize(new_len, 0.0);
                    self.borrowed_total.resize(new_len, 0.0);
                }
                if self.total_stamp[at] != stamp {
                    self.total_stamp[at] = stamp;
                    self.own_total[at] = 0.0;
                    self.borrowed_total[at] = 0.0;
                    self.total_touched.push(at);
                }
                let stat = &mut self.functions[at];
                stat.self_s += f.self_s;
                for (line, spent) in &f.lines {
                    *stat.lines.entry(*line).or_default() += spent;
                }
                if borrowed {
                    let longest = &mut self.borrowed_total[at];
                    *longest = longest.max(f.total_s);
                } else {
                    self.own_total[at] += f.total_s;
                    stat.distinct_args = distinct_sum(stat.calls, stat.distinct_args, f.calls, f.distinct_args);
                    stat.calls = sum(stat.calls, f.calls);
                }
            }
            map.push(found.map(|(at, _)| at));
        }
        for &at in &self.total_touched {
            let own = self.own_total[at];
            let nested = self.borrowed_total[at];
            self.functions[at].total_s += own.max(nested);
        }
        let lookup = |i: u32| map.get(i as usize).copied().flatten();

        for edge in &report.edges {
            let (Some(caller), Some(callee)) = (lookup(edge.caller), lookup(edge.callee)) else { continue };
            // Two different functions that took one name are not a recursion.
            if caller == callee && edge.caller != edge.callee {
                continue;
            }
            let c = to_u32(caller);
            let k = to_u32(callee);
            let key = edge_key(c, k);
            let at = *self.edge_index.entry(key).or_insert_with(|| {
                self.edges.push(Edge { caller: c, callee: k, total_s: 0.0, calls: None });
                self.edges.len() - 1
            });
            self.edges[at].total_s += edge.total_s;
            self.edges[at].calls = sum(self.edges[at].calls, edge.calls);
        }

        for stack in &report.stacks {
            // Time in the probe's own work is not the program's: the stack goes.
            if has_probe && stack.frames.last().is_some_and(|&f| map.get(f as usize).is_some_and(Option::is_none)) {
                continue;
            }
            self.scratch_frames.clear();
            let mut before: Option<u32> = None;
            for &frame in &stack.frames {
                let Some(at) = lookup(frame) else { continue };
                let mapped = to_u32(at);
                // The same frame twice in a row is a recursion only when the probe said so.
                if self.scratch_frames.last() == Some(&mapped) && before != Some(frame) {
                    before = Some(frame);
                    continue;
                }
                self.scratch_frames.push(mapped);
                before = Some(frame);
            }
            if self.scratch_frames.is_empty() {
                continue;
            }
            let h = hash_frames(&self.scratch_frames);
            let fh = fx_u64(h);
            let existing = self.stack_index.get(&fh).and_then(|&slot| {
                let check = |at: usize| self.stacks[at].frames == self.scratch_frames[..];
                match slot {
                    IndexSlot::One(at) => check(at).then_some(at),
                    IndexSlot::Many(start) => (start..self.stacks.len()).find(|&at| check(at)),
                }
            });
            let at = match existing {
                Some(at) => at,
                None => {
                    let at = self.stacks.len();
                    self.stacks.push(Stack { frames: self.scratch_frames.clone(), self_s: 0.0 });
                    insert_slot(&mut self.stack_index, h, at);
                    at
                }
            };
            self.stacks[at].self_s += stack.self_s;
        }

        for io in &report.io {
            let site = match (&io.site_file, &io.site_name) {
                (Some(file), Some(name)) => {
                    let file = norm_path_cow(file);
                    let (name, line, _) = self.resolve(&file, name, io.site_def_line.unwrap_or(0));
                    Some(SymbolRef { file: file.into_owned(), name: name.into_owned(), line })
                }
                _ => None,
            };
            let h = hash_io_key(
                io.kind,
                &io.key,
                site.as_ref().map(|s| s.file.as_str()),
                site.as_ref().map(|s| s.name.as_str()),
                io.site_line,
            );
            let fh = fx_u64(h);
            let existing = self.io_index.get(&fh).and_then(|&slot| {
                let check = |at: usize| {
                    let g = &self.io[at];
                    g.kind == io.kind
                        && g.key == io.key
                        && g.site.as_ref().map(|s| s.file.as_str()) == site.as_ref().map(|s| s.file.as_str())
                        && g.site.as_ref().map(|s| s.name.as_str()) == site.as_ref().map(|s| s.name.as_str())
                        && g.site_line == io.site_line
                };
                match slot {
                    IndexSlot::One(at) => check(at).then_some(at),
                    IndexSlot::Many(start) => (start..self.io.len()).find(|&at| check(at)),
                }
            });
            let at = match existing {
                Some(at) => at,
                None => {
                    let at = self.io.len();
                    self.io.push(IoGroup {
                        kind: io.kind,
                        key: io.key.clone(),
                        site,
                        site_line: io.site_line,
                        ..IoGroup::default()
                    });
                    insert_slot(&mut self.io_index, h, at);
                    at
                }
            };
            let group = &mut self.io[at];
            let distinct = distinct_sum(Some(group.count), group.distinct, Some(io.count), io.distinct);
            group.count = group.count.saturating_add(io.count);
            group.total_s += io.total_s;
            if group.sample.is_none() {
                group.sample.clone_from(&io.sample);
            }
            // Different processes may have seen the same sets: never more than the calls made.
            group.distinct = distinct.map(|d| d.min(group.count));
            if io.kind == IoKind::Subprocess {
                for &pid in &io.child_pids {
                    if group.child_pids.len() >= 32 {
                        break;
                    }
                    if pid > 0 && !group.child_pids.contains(&pid) {
                        group.child_pids.push(pid);
                    }
                }
            }
        }

        for import in &report.imports {
            let h = hash_str(&import.module);
            let fh = fx_u64(h);
            let existing = self.import_index.get(&fh).and_then(|&slot| {
                let check = |at: usize| self.imports[at].module == import.module;
                match slot {
                    IndexSlot::One(at) => check(at).then_some(at),
                    IndexSlot::Many(start) => (start..self.imports.len()).find(|&at| check(at)),
                }
            });
            let at = match existing {
                Some(at) => at,
                None => {
                    let at = self.imports.len();
                    let origin = if import.project {
                        Origin::Project
                    } else if let Some(package) = &import.package {
                        Origin::Library(package.clone())
                    } else {
                        Origin::Runtime
                    };
                    self.imports.push(ImportStat { module: import.module.clone(), origin, ..ImportStat::default() });
                    insert_slot(&mut self.import_index, h, at);
                    at
                }
            };
            let stat = &mut self.imports[at];
            stat.self_s += import.self_s;
            stat.total_s += import.total_s;
            if stat.imported_by.is_none() {
                stat.imported_by.clone_from(&import.imported_by);
            }
            if stat.file.is_none() && import.project {
                stat.file = import.file.as_deref().map(fa_core::norm_path);
            }
            if stat.site_file.is_none() {
                stat.site_file = import.site_file.as_deref().map(fa_core::norm_path);
                stat.site_line = import.site_line;
            }
        }

        for alloc in &report.allocs {
            let file = norm_path_cow(&alloc.file);
            let (name, line) = if self.graph.as_ref().is_some_and(|g| g.file(&file).is_some()) {
                let (name, line, _) = self.resolve(&file, &alloc.name, alloc.line);
                (name, line)
            } else {
                (Cow::Borrowed(alloc.name.as_str()), alloc.line)
            };
            let h = hash_pair_str(&file, &name);
            let fh = fx_u64(h);
            let existing = self.alloc_index.get(&fh).and_then(|&slot| {
                let check = |at: usize| {
                    let a = &self.allocs[at];
                    a.symbol.file == file && a.symbol.name == name
                };
                match slot {
                    IndexSlot::One(at) => check(at).then_some(at),
                    IndexSlot::Many(start) => (start..self.allocs.len()).find(|&at| check(at)),
                }
            });
            let at = match existing {
                Some(at) => at,
                None => {
                    let at = self.allocs.len();
                    self.allocs.push(AllocStat {
                        symbol: SymbolRef { file: file.into_owned(), name: name.into_owned(), line },
                        ..AllocStat::default()
                    });
                    insert_slot(&mut self.alloc_index, h, at);
                    at
                }
            };
            self.allocs[at].bytes += alloc.bytes;
            self.allocs[at].count += alloc.count;
        }

        for test in &report.tests {
            let h = hash_str(&test.id);
            let fh = fx_u64(h);
            let existing = self.test_index.get(&fh).and_then(|&slot| {
                let check = |at: usize| self.tests[at].id == test.id;
                match slot {
                    IndexSlot::One(at) => check(at).then_some(at),
                    IndexSlot::Many(start) => (start..self.tests.len()).find(|&at| check(at)),
                }
            });
            match existing {
                // The same test twice: the slower one is the honest one.
                Some(at) => {
                    if test.duration_s > self.tests[at].duration_s {
                        self.tests[at] = test.clone();
                    }
                }
                None => {
                    let at = self.tests.len();
                    self.tests.push(test.clone());
                    insert_slot(&mut self.test_index, h, at);
                }
            }
        }
    }

    /// A counting run: only calls and distinct argument sets of functions the profile already has.
    fn census(&mut self, report: &ProbeReport) {
        let mut map: Vec<Option<usize>> = Vec::with_capacity(report.functions.len());
        for f in &report.functions {
            let found = self.function(f, false);
            // The calls of a function that only took another's name are not the other's calls.
            if let Some((at, false)) = found {
                let slot = self.counted.entry(at).or_default();
                // There is no ordering or shared fingerprint set across processes.
                // A second positive contribution invalidates even identical prefixes.
                if f.calls.is_some_and(|n| n > 0) {
                    let stat = &mut self.functions[at];
                    stat.input_prefix = f.input_prefix.filter(|prefix| {
                        f.project
                            && slot.0.unwrap_or(0) == 0
                            && f.line == stat.symbol.line
                            && prefix.valid_for(f.calls, f.distinct_args)
                            && self
                                .graph
                                .as_ref()
                                .and_then(|g| g.file(&stat.symbol.file))
                                .is_none_or(|file| file.name_count.get(f.name.as_str()).copied().unwrap_or(0) == 1)
                    });
                }
                slot.1 = distinct_sum(slot.0, slot.1, f.calls, f.distinct_args);
                slot.0 = sum(slot.0, f.calls);
            }
            map.push(found.map(|(at, _)| at));
        }
        for edge in &report.edges {
            let (Some(Some(caller)), Some(Some(callee))) =
                (map.get(edge.caller as usize), map.get(edge.callee as usize))
            else {
                continue;
            };
            if caller == callee && edge.caller != edge.callee {
                continue;
            }
            if let Some(&at) = self.edge_index.get(&edge_key(to_u32(*caller), to_u32(*callee))) {
                let slot = self.counted_edges.entry(at).or_default();
                *slot = sum(*slot, edge.calls);
            }
        }
    }

    fn finish(mut self, reports: &[ProbeReport], census: &[ProbeReport], meta: ProfileMeta) -> Profile {
        for (at, (calls, distinct)) in &self.counted {
            if calls.is_some() {
                self.functions[*at].calls = *calls;
            }
            if calls.is_some() || distinct.is_some() {
                self.functions[*at].distinct_args = *distinct;
            }
        }
        for (at, calls) in &self.counted_edges {
            if calls.is_some() {
                self.edges[*at].calls = *calls;
            }
        }

        let stack_cmp = |a: &Stack, b: &Stack| b.self_s.total_cmp(&a.self_s).then_with(|| a.frames.cmp(&b.frames));
        if self.stacks.len() > MAX_STACKS {
            self.stacks.select_nth_unstable_by(MAX_STACKS, stack_cmp);
            self.stacks.truncate(MAX_STACKS);
        }
        self.stacks.sort_by(stack_cmp);
        self.io.sort_by(|a, b| b.total_s.total_cmp(&a.total_s));
        self.imports.sort_by(|a, b| b.total_s.total_cmp(&a.total_s));
        self.allocs.sort_by_key(|a| std::cmp::Reverse(a.bytes));

        let mut notes: Vec<String> = Vec::new();
        let mut note = |text: &str| {
            if !notes.iter().any(|n| n == text) {
                notes.push(text.to_string());
            }
        };
        // One program of many loads a function: that the others did not is no news.
        let has_unwatched_note = reports
            .iter()
            .chain(census)
            .any(|r| r.notes.iter().any(|n| n.starts_with("not watched in this process (")));
        let watched: FxHashSet<String> = if has_unwatched_note {
            census
                .iter()
                .flat_map(|r| &r.functions)
                .filter(|f| f.calls.is_some_and(|calls| calls > 0))
                .map(|f| {
                    let mut s = String::with_capacity(f.file.len() + 2 + f.name.len());
                    s.push_str(&f.file);
                    s.push_str("::");
                    s.push_str(&f.name);
                    s
                })
                .collect()
        } else {
            FxHashSet::default()
        };
        for text in reports.iter().chain(census).flat_map(|r| r.notes.iter()) {
            if let Some(text) = without_watched(text, &watched) {
                note(&text);
            }
        }

        // The probes' own work is not the program's: take it out of the run's time.
        let mut sample = meta.sample.clone();
        // Setting a probe up and writing its report happen outside the time it watched. What is left
        // besides is the start of the runtime, which the clean run knows.
        let watched = reports.iter().map(|r| r.watched_s).fold(0.0, f64::max);
        let ran = reports.iter().filter_map(|r| r.ran_s).fold(0.0, f64::max);
        if ran > 0.0 {
            // The runtime starts slower with a probe in it. The clean run bounds that part.
            let real = meta.clean_wall_s.map_or(ran, |clean| ran.min(clean.max(watched)));
            sample.wall_s = sample.wall_s.min(real);
        } else if watched > 0.0
            && let Some(clean) = meta.clean_wall_s
        {
            sample.wall_s = sample.wall_s.min(watched.max(clean));
        }
        if self.probe_self_s > 0.0 {
            // A clean run says little about this one when this one's own length is known.
            let floor = meta.clean_wall_s.filter(|_| ran <= 0.0).map_or(0.0, |clean| clean.min(sample.wall_s));
            sample.wall_s = (sample.wall_s - self.probe_self_s).max(floor).max(0.0);
            if meta.sample.wall_s > 0.0 && self.probe_self_s / meta.sample.wall_s > PROBE_NOTE_SHARE {
                note(&format!(
                    "the probes' own work took {:.0}% of the run; that time is taken out of the run's time",
                    100.0 * self.probe_self_s / meta.sample.wall_s
                ));
            }
        }
        if reports.is_empty() {
            note("no process of a supported language reported, so there are no functions, calls or imports to show");
        }

        let languages: BTreeSet<Language> = reports.iter().map(|r| r.language).collect();
        let interval_s = reports.iter().map(|r| r.interval_s).find(|i| *i > 0.0).unwrap_or(0.0);
        Profile {
            id: meta.id,
            workload: meta.workload,
            commit: meta.commit,
            dirty: meta.dirty,
            started_ms: meta.started_ms,
            languages: languages.into_iter().collect(),
            sample,
            clean_wall_s: meta.clean_wall_s,
            clean_usage: meta.clean_usage,
            stdout_checks: Default::default(),
            interval_s,
            processes: u32::try_from(reports.len()).unwrap_or(u32::MAX),
            functions: self.functions,
            edges: self.edges,
            stacks: self.stacks,
            io: self.io,
            imports: self.imports,
            allocs: self.allocs,
            tests: self.tests,
            notes,
        }
    }
}

/// A process that observed calls but lost its input count makes the combined
/// count unknown. Counting its calls alone would suggest spurious cache hits.
fn distinct_sum(calls: Option<u64>, known: Option<u64>, more: Option<u64>, next: Option<u64>) -> Option<u64> {
    if (calls.unwrap_or(0) > 0 && known.is_none()) || (more.unwrap_or(0) > 0 && next.is_none()) {
        return None;
    }
    sum(known, next)
}

/// Two optional counts added: nothing only when both are nothing.
fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A note about functions one process did not watch, without the ones another process did. `None` when
/// none is left. A list cut short with "and 4 more" stays as it is: the rest of its names are unknown.
fn without_watched<S: std::hash::BuildHasher>(text: &str, watched: &HashSet<String, S>) -> Option<String> {
    let cut_short = |list: &str| list.ends_with(" more");
    let Some((start, list)) = text
        .strip_prefix("not watched in this process (")
        .and_then(|_| text.split_once("): "))
        .filter(|x| !cut_short(x.1))
    else {
        return Some(text.to_string());
    };
    let left: Vec<&str> = list.split(", ").filter(|id| !watched.contains(*id)).collect();
    (!left.is_empty()).then(|| format!("{start}): {}", left.join(", ")))
}

#[cfg(test)]
mod fast_path_tests {
    use super::*;

    #[test]
    fn norm_path_cow_matches_fa_core_norm_path() {
        for input in ["", "pkg/mod.py", "./pkg/mod.py", ".\\pkg\\mod.py", "./.\\a.py", "a\\b\\c.py", "a/./b.py"] {
            assert_eq!(norm_path_cow(input).as_ref(), fa_core::norm_path(input));
        }
        assert!(matches!(norm_path_cow("pkg/mod.py"), Cow::Borrowed("pkg/mod.py")));
        assert!(matches!(norm_path_cow("./pkg/mod.py"), Cow::Borrowed("pkg/mod.py")));
    }

    #[test]
    fn select_nth_unstable_preserves_top_k_stack_ordering_with_ties() {
        let mut stacks: Vec<Stack> =
            (0..4500_u32).map(|i| Stack { frames: vec![i % 17, i], self_s: ((4500 - i) / 3) as f64 * 0.001 }).collect();
        let cmp = |a: &Stack, b: &Stack| b.self_s.total_cmp(&a.self_s).then_with(|| a.frames.cmp(&b.frames));
        let mut full = stacks.clone();
        full.sort_by(cmp);
        full.truncate(MAX_STACKS);

        stacks.select_nth_unstable_by(MAX_STACKS, cmp);
        stacks.truncate(MAX_STACKS);
        stacks.sort_by(cmp);
        assert_eq!(stacks, full);
    }
}

#[cfg(test)]
mod tests;
