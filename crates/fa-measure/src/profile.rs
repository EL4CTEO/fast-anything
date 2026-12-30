//! Measuring: run a workload clean a few times, once under the probe, once more to count calls,
//! and turn what the probes wrote into one [`Profile`].

use crate::run::{self, Hygiene, RunSpec};
use fa_core::graph::{Graph, SymbolRef};
use fa_core::profile::{
    AllocStat, Edge, FunctionStat, ImportStat, IoGroup, IoKind, Origin, Profile, RunSample, Stack, TestStat,
};
use fa_core::protocol::{ProbeMode, ProbeReport, ProbeSpec};
use fa_core::{Language, Progress, Project, Workload};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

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
}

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
    measure_with_index(project, workload, tree, |_| graph, opts, progress)
}

/// The additional indexing hook runs after the sampled run, before resolving
/// anonymous frames and collecting counts. Builds can generate modules that
/// were absent from the source index and not every emitted module is loaded.
pub fn measure_with_index<'g>(
    project: &Project,
    workload: &Workload,
    tree: &Path,
    index: impl FnOnce(&[ProbeReport]) -> Option<&'g Graph>,
    opts: &MeasureOptions,
    progress: &dyn Progress,
) -> anyhow::Result<Profile> {
    measure_with_observation(project, workload, tree, |run| index(&run.reports), opts, progress)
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
    progress.step(&format!("measuring {}", workload.name));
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
    profile
        .project_functions()
        .into_iter()
        .filter(|f| graph.is_none_or(|g| g.find(&f.symbol.id()).is_some_and(|(_, symbol)| symbol.is_callable())))
        .take(top)
        .map(|f| f.symbol.clone())
        .collect()
}

/// A split or collection builder can release all its storage between stack
/// samples. Check a bounded set of such sites in files seen by this workload.
/// A source match is only a request to count calls, never runtime evidence.
fn memory_targets(profile: &Profile, reports: &[ProbeReport], graph: Option<&Graph>, spare: usize) -> Vec<SymbolRef> {
    let Some(graph) = graph else { return Vec::new() };
    let observed: HashSet<_> = reports
        .iter()
        .flat_map(|report| {
            let files = report.functions.iter().filter(|f| f.project).map(|f| f.file.as_str());
            let imports = report.imports.iter().filter(|i| i.project).filter_map(|i| i.file.as_deref());
            files.chain(imports).map(fa_core::norm_path)
        })
        .collect();
    let sampled: HashSet<_> = profile
        .functions
        .iter()
        .filter(|f| f.origin == Origin::Project)
        .map(|f| (f.symbol.file.as_str(), f.symbol.name.as_str()))
        .collect();
    let mut ranked = BTreeSet::new();
    for file in graph.files.iter().filter(|f| f.parse_errors == 0 && observed.contains(&f.path)) {
        let mut names = HashMap::new();
        for symbol in &file.symbols {
            *names.entry(symbol.name.as_str()).or_insert(0_u32) += 1;
        }
        for symbol in &file.symbols {
            let key = (file.path.as_str(), symbol.name.as_str());
            if !symbol.is_callable() || symbol.line == 0 || names[key.1] != 1 || sampled.contains(&key) {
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
    for symbol in targets {
        let count = reports
            .iter()
            .flat_map(|r| &r.functions)
            .filter(|f| {
                f.project
                    && f.name == symbol.name
                    && f.line == symbol.line
                    && fa_core::norm_path(&f.file) == symbol.file
            })
            .filter_map(|f| f.calls)
            .fold(0_u64, u64::saturating_add);
        if count > 0 && profile.function(&symbol.id()).is_none() {
            profile.functions.push(FunctionStat {
                symbol,
                origin: Origin::Project,
                calls: Some(count),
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
    let mut merge = Merge { graph, ..Merge::default() };
    for report in reports {
        merge.report(report);
    }
    for report in census {
        merge.census(report);
    }
    merge.finish(reports, census, meta)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum FnKey {
    /// Project code: file and name.
    Project(String, String),
    /// Anything else: file, line and name.
    Other(String, u32, String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct IoKey {
    kind: IoKind,
    key: String,
    file: Option<String>,
    name: Option<String>,
    line: Option<u32>,
}

#[derive(Default)]
struct Merge<'g> {
    graph: Option<&'g Graph>,
    functions: Vec<FunctionStat>,
    index: HashMap<FnKey, usize>,
    edges: Vec<Edge>,
    edge_index: HashMap<(u32, u32), usize>,
    stacks: Vec<Stack>,
    stack_index: HashMap<Vec<u32>, usize>,
    io: Vec<IoGroup>,
    io_index: HashMap<IoKey, usize>,
    imports: Vec<ImportStat>,
    import_index: HashMap<String, usize>,
    allocs: Vec<AllocStat>,
    alloc_index: HashMap<(String, String), usize>,
    tests: Vec<TestStat>,
    test_index: HashMap<String, usize>,
    /// What the counting run saw: per function, calls and distinct argument sets.
    counted: HashMap<usize, (Option<u64>, Option<u64>)>,
    counted_edges: HashMap<usize, Option<u64>>,
    probe_self_s: f64,
}

impl Merge<'_> {
    /// The name and definition line the code map gives to a place in a file: its own name when the
    /// map knows it, else the symbol that encloses the line, else what the probe said. Module-level
    /// code is never given another name: the probe puts it at line 1, where a function may start.
    /// The last value tells that the name is another function's.
    fn resolve(&self, file: &str, name: &str, line: u32) -> (String, u32, bool) {
        let Some(graph) = self.graph else { return (name.to_string(), line, false) };
        if let Some(known) = graph.file(file).and_then(|f| f.symbols.iter().find(|s| s.name == name)) {
            return (name.to_string(), known.line, false);
        }
        if name.starts_with("<module") || name == "(module)" {
            return (name.to_string(), line, false);
        }
        match graph.enclosing(file, line) {
            Some(symbol) => (symbol.name.clone(), symbol.line, true),
            None => (name.to_string(), line, false),
        }
    }

    /// The merged index of a probe function, adding it when `add`, and whether it took the name of
    /// the function around it. `None` for the probes' own pseudo function.
    fn function(&mut self, f: &fa_core::protocol::ProbeFunction, add: bool) -> Option<(usize, bool)> {
        if f.file == PROBE_FILE && f.name == PROBE_NAME {
            return None;
        }
        let mut borrowed = false;
        let (key, symbol, origin) = if f.project {
            let file = fa_core::norm_path(&f.file);
            let (name, line, renamed) = self.resolve(&file, &f.name, f.line);
            borrowed = renamed;
            (FnKey::Project(file.clone(), name.clone()), SymbolRef { file, name, line }, Origin::Project)
        } else {
            let origin = match &f.package {
                Some(package) => Origin::Library(package.clone()),
                None => Origin::Runtime,
            };
            (
                FnKey::Other(f.file.clone(), f.line, f.name.clone()),
                SymbolRef { file: f.file.clone(), name: f.name.clone(), line: f.line },
                origin,
            )
        };
        if let Some(&at) = self.index.get(&key) {
            return Some((at, borrowed));
        }
        if !add {
            return None;
        }
        let at = self.functions.len();
        self.functions.push(FunctionStat { symbol, origin, ..FunctionStat::default() });
        self.index.insert(key, at);
        Some((at, borrowed))
    }

    fn report(&mut self, report: &ProbeReport) {
        let mut map: Vec<Option<usize>> = Vec::with_capacity(report.functions.len());
        // Per merged function, in this process: its own total time, and the longest total time of
        // the functions that took its name (those were already inside its own).
        let mut own_total: HashMap<usize, f64> = HashMap::new();
        let mut borrowed_total: HashMap<usize, f64> = HashMap::new();
        for f in &report.functions {
            if f.file == PROBE_FILE && f.name == PROBE_NAME {
                self.probe_self_s += f.self_s;
            }
            let found = self.function(f, true);
            if let Some((at, borrowed)) = found {
                let stat = &mut self.functions[at];
                stat.self_s += f.self_s;
                for (line, spent) in &f.lines {
                    *stat.lines.entry(*line).or_default() += spent;
                }
                if borrowed {
                    let longest = borrowed_total.entry(at).or_default();
                    *longest = longest.max(f.total_s);
                } else {
                    *own_total.entry(at).or_default() += f.total_s;
                    stat.distinct_args = distinct_sum(stat.calls, stat.distinct_args, f.calls, f.distinct_args);
                    stat.calls = sum(stat.calls, f.calls);
                }
            }
            map.push(found.map(|(at, _)| at));
        }
        for at in own_total.keys().chain(borrowed_total.keys()).copied().collect::<BTreeSet<usize>>() {
            let own = own_total.get(&at).copied().unwrap_or(0.0);
            let nested = borrowed_total.get(&at).copied().unwrap_or(0.0);
            self.functions[at].total_s += own.max(nested);
        }
        let lookup = |i: u32| map.get(i as usize).copied().flatten();

        for edge in &report.edges {
            let (Some(caller), Some(callee)) = (lookup(edge.caller), lookup(edge.callee)) else { continue };
            // Two different functions that took one name are not a recursion.
            if caller == callee && edge.caller != edge.callee {
                continue;
            }
            let key = (to_u32(caller), to_u32(callee));
            let at = *self.edge_index.entry(key).or_insert_with(|| {
                self.edges.push(Edge { caller: key.0, callee: key.1, total_s: 0.0, calls: None });
                self.edges.len() - 1
            });
            self.edges[at].total_s += edge.total_s;
            self.edges[at].calls = sum(self.edges[at].calls, edge.calls);
        }

        for stack in &report.stacks {
            // Time in the probe's own work is not the program's: the stack goes.
            let leaf_is_probe = stack.frames.last().is_some_and(|&f| map.get(f as usize).is_some_and(Option::is_none));
            if leaf_is_probe {
                continue;
            }
            let mut frames: Vec<u32> = Vec::with_capacity(stack.frames.len());
            let mut before: Option<u32> = None;
            for &frame in &stack.frames {
                let Some(at) = lookup(frame) else { continue };
                // The same frame twice in a row is a recursion only when the probe said so.
                if frames.last() == Some(&to_u32(at)) && before != Some(frame) {
                    before = Some(frame);
                    continue;
                }
                frames.push(to_u32(at));
                before = Some(frame);
            }
            if frames.is_empty() {
                continue;
            }
            let at = *self.stack_index.entry(frames.clone()).or_insert_with(|| {
                self.stacks.push(Stack { frames, self_s: 0.0 });
                self.stacks.len() - 1
            });
            self.stacks[at].self_s += stack.self_s;
        }

        for io in &report.io {
            let site = match (&io.site_file, &io.site_name) {
                (Some(file), Some(name)) => {
                    let file = fa_core::norm_path(file);
                    let (name, line, _) = self.resolve(&file, name, io.site_def_line.unwrap_or(0));
                    Some(SymbolRef { file, name, line })
                }
                _ => None,
            };
            let key = IoKey {
                kind: io.kind,
                key: io.key.clone(),
                file: site.as_ref().map(|s| s.file.clone()),
                name: site.as_ref().map(|s| s.name.clone()),
                line: io.site_line,
            };
            let at = *self.io_index.entry(key).or_insert_with(|| {
                self.io.push(IoGroup {
                    kind: io.kind,
                    key: io.key.clone(),
                    site,
                    site_line: io.site_line,
                    ..IoGroup::default()
                });
                self.io.len() - 1
            });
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
            let at = *self.import_index.entry(import.module.clone()).or_insert_with(|| {
                let origin = if import.project {
                    Origin::Project
                } else if let Some(package) = &import.package {
                    Origin::Library(package.clone())
                } else {
                    Origin::Runtime
                };
                self.imports.push(ImportStat { module: import.module.clone(), origin, ..ImportStat::default() });
                self.imports.len() - 1
            });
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
            let file = fa_core::norm_path(&alloc.file);
            let (name, line) = if self.graph.is_some_and(|g| g.file(&file).is_some()) {
                let (name, line, _) = self.resolve(&file, &alloc.name, alloc.line);
                (name, line)
            } else {
                (alloc.name.clone(), alloc.line)
            };
            let at = *self.alloc_index.entry((file.clone(), name.clone())).or_insert_with(|| {
                self.allocs.push(AllocStat { symbol: SymbolRef { file, name, line }, ..AllocStat::default() });
                self.allocs.len() - 1
            });
            self.allocs[at].bytes += alloc.bytes;
            self.allocs[at].count += alloc.count;
        }

        for test in &report.tests {
            match self.test_index.get(&test.id) {
                // The same test twice: the slower one is the honest one.
                Some(&at) => {
                    if test.duration_s > self.tests[at].duration_s {
                        self.tests[at] = test.clone();
                    }
                }
                None => {
                    self.test_index.insert(test.id.clone(), self.tests.len());
                    self.tests.push(test.clone());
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
                                .and_then(|g| g.file(&stat.symbol.file))
                                .is_none_or(|file| file.symbols.iter().filter(|s| s.name == f.name).count() == 1)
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
            if let Some(&at) = self.edge_index.get(&(to_u32(*caller), to_u32(*callee))) {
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

        self.stacks.sort_by(|a, b| b.self_s.total_cmp(&a.self_s).then_with(|| a.frames.cmp(&b.frames)));
        self.stacks.truncate(MAX_STACKS);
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
        let watched: std::collections::HashSet<String> = census
            .iter()
            .flat_map(|r| &r.functions)
            .filter(|f| f.calls.is_some_and(|calls| calls > 0))
            .map(|f| format!("{}::{}", f.file, f.name))
            .collect();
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
            sample.wall_s = sample.wall_s.min(ran);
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
fn without_watched(text: &str, watched: &std::collections::HashSet<String>) -> Option<String> {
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
mod tests;
