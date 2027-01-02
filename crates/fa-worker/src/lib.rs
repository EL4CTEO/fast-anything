//! The part of `fast` that runs project code: one request in, one answer out, in a process of its own that
//! can be stopped as a whole.
mod account;
mod children;
mod collect;
mod context;
mod effects;
mod portable;
mod power;
mod resident;
mod resources;
mod verify;
mod witness;
use anyhow::{Context, Result, bail, ensure};
use fa_core::{
    Cmd, Config, Graph, LangSetup, Language, NoProgress, Progress, ProgressEvent, Project, SymbolRef, Workload,
    traits::{DetectInput, LanguageAdapter},
};
use fa_measure::{profile, run::Hygiene};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    op: String,
    base: PathBuf,
    state: PathBuf,
    candidate: PathBuf,
    argv: Vec<String>,
    workload: Option<String>,
    target: Option<SymbolRef>,
    runtime_target: Option<SymbolRef>,
    additional: Vec<ExtraTarget>,
    /// The files an edit touches, for `changes` and for a comparison of the whole command.
    paths: Vec<String>,
    js_build: Vec<String>,
    js_check: Vec<String>,
    js_imports: Vec<String>,
    js_config: Option<String>,
    js_links: Vec<String>,
    runs: Option<u32>,
    /// Upper bound for an automatic trial with a deadline. An explicit run count wins.
    run_limit: Option<u32>,
    gain: Option<f64>,
    guard_config: Option<String>,
    guard_timeout: Option<u32>,
    diff: String,
    alloc: bool,
    quick: bool,
    /// Sample the profile more often than usual. `scale` asks for it: its smallest sizes are short
    /// runs, and a function seen in two samples cannot be placed on a line.
    dense: bool,
    whole: bool,
    goal: resources::Goal,
    graphics: bool,
    slowdown: Option<f64>,
    profile_command: Vec<String>,
    test: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtraTarget {
    focus: SymbolRef,
    runtime: Option<SymbolRef>,
}

struct Events;
impl Progress for Events {
    fn emit(&self, ev: ProgressEvent) {
        let step = match ev {
            ProgressEvent::Step(s) | ProgressEvent::Detail(s) | ProgressEvent::Warn(s) => s,
            ProgressEvent::Tick { done, total } if total >= 64 && (done == total || done.is_multiple_of(256)) => {
                format!("Mapping sources · {done} / {total}")
            }
            _ => return,
        };
        eprintln!("{}", json!({"step":step}));
    }
}

/// Which functions differ between two private copies, so the app can choose what to repeat.
fn changes(r: &Request) -> Result<Value> {
    let diff = fa_graph::diff_trees(&r.base, &r.candidate, &r.paths)?;
    let functions: Vec<_> = diff
        .functions
        .iter()
        .map(|f| {
            let kind = match f.kind {
                fa_graph::ChangeKind::Added => "added",
                fa_graph::ChangeKind::Removed => "removed",
                fa_graph::ChangeKind::Changed => "changed",
            };
            json!({"id": f.id, "kind": kind})
        })
        .collect();
    Ok(json!({
        "functions": functions,
        "moduleLevel": !diff.module_level.is_empty() || !diff.other_files.is_empty(),
    }))
}

fn project(r: &Request) -> Result<Project> {
    // Keep the initiating project's commands and proof settings fixed across
    // every historical checkout, even when that revision predates fast.toml.
    let text = if r.op == "guard" {
        Some(r.guard_config.clone().context("missing guard configuration")?)
    } else if r.base.join("fast.toml").is_file() {
        Some(std::fs::read_to_string(r.base.join("fast.toml"))?)
    } else {
        None
    };
    let mut cfg = if let Some(text) = text {
        let mut table = toml::from_str::<toml::Table>(&text)?;
        if let Some(langs) = table
            .get_mut("project")
            .and_then(toml::Value::as_table_mut)
            .and_then(|project| project.get_mut("languages"))
            .and_then(toml::Value::as_array_mut)
        {
            langs.retain(
                |v| !matches!(v.as_str(),Some(name) if !matches!(name,"python"|"javascript"|"typescript"|"rust"|"c"|"cpp"|"csharp"|"go"|"ruby"|"php"|"powershell"|"java"|"r"|"swift"|"kotlin"|"vue"|"svelte"|"dart"|"scala"|"lua"|"gdscript"|"shell"|"blood")),
            );
        }
        Config::parse(&toml::to_string(&table)?)?
    } else {
        Config::default()
    };
    if !r.argv.is_empty() {
        cfg.workloads = vec![Workload::new("adhoc", Cmd::Argv(r.argv.clone()))];
    }
    if !r.test.is_empty() {
        cfg.checks.test = Some(Cmd::Argv(r.test.clone()));
    }
    if r.op == "guard" {
        ensure!(r.whole, "expected a whole-workload guard");
        if !r.argv.is_empty() {
            cfg.budgets.clear();
        }
        if let Some(seconds) = r.guard_timeout {
            ensure!((1..=3600).contains(&seconds), "expected a timeout of 1–3600 seconds");
            let timeout = Some(fa_core::Seconds(f64::from(seconds)));
            cfg.checks.timeout = timeout;
            for workload in &mut cfg.workloads {
                workload.timeout = timeout;
            }
        }
    }
    if !r.js_build.is_empty() && cfg.checks.build.is_none() {
        cfg.checks.build = Some(Cmd::Argv(r.js_build.clone()));
    }
    if !r.js_check.is_empty() && cfg.checks.typecheck.is_none() {
        cfg.checks.typecheck = Some(Cmd::Argv(r.js_check.clone()));
    }
    if let Some(path) = &r.js_config {
        ensure!(relative_path(path), "invalid TypeScript config path");
    }
    for link in &r.js_links {
        ensure!(
            (link == "node_modules" || link.ends_with("/node_modules")) && relative_path(link),
            "invalid dependency directory"
        );
        if !cfg.workspace.link.contains(link) {
            cfg.workspace.link.push(link.clone());
        }
    }
    portable::configure(&mut cfg, r)?;
    if cfg!(windows)
        && let Some(Cmd::Argv(build)) = &cfg.checks.build
        && let Some(build) = portable::with_lines(build)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
    }
    let active = cfg.workload(r.workload.as_deref())?;
    if r.whole
        || !r.profile_command.is_empty()
        || active.profile.is_some()
        || !(portable::deep(active) || portable::launcher(active))
    {
        let godot =
            cfg!(target_os = "linux") && portable::argv(active).first().is_some_and(|p| fa_core::lang::is_godot(p));
        let mut project = Project::new(&r.state, cfg, Vec::new());
        if godot {
            project.godot_data = Some(Arc::new(tempfile::tempdir()?));
        }
        return Ok(project);
    }
    let mut langs = Vec::new();
    let adapters: [Arc<dyn LanguageAdapter>; 2] =
        [Arc::new(fa_lang_python::adapter()), Arc::new(fa_lang_node::adapter())];
    for adapter in adapters {
        if !cfg.project.languages.is_empty() && !cfg.project.languages.iter().any(|l| adapter.languages().contains(l)) {
            continue;
        }
        if let Some(mut detection) = adapter.detect(&r.base)? {
            if cfg.checks.build.is_some() && adapter.name() == "node" {
                // User exclusions remain authoritative. Generated files need
                // to be visible to the probe before we map them to TS.
                detection.exclude.retain(|p| !matches!(p.as_str(), "dist/**" | "build/**"));
            }
            langs.push(LangSetup { adapter, detection });
        }
    }
    let mut p = Project::new(&r.state, cfg, langs);
    p.config.capture.limit = p.config.capture.limit.min(160);
    Ok(p)
}

fn relative_path(file: &str) -> bool {
    !file.is_empty()
        && !file.contains('\\')
        && Path::new(file).components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn index_emitted(root: &Path, graph: &mut Graph, reports: &[fa_core::protocol::ProbeReport]) {
    let Some(canonical_root) = root.canonicalize().ok() else { return };
    let mut seen: std::collections::BTreeSet<_> = graph.files.iter().map(|f| f.path.clone()).collect();
    let mut budget = 32 * 1024 * 1024usize;
    for frame in reports.iter().flat_map(|r| &r.functions) {
        let path = &frame.file;
        if !frame.project
            || Language::from_path(path) != Some(Language::JavaScript)
            || !relative_path(path)
            || !seen.insert(path.clone())
        {
            continue;
        }
        let full = root.join(path);
        if !full.canonicalize().is_ok_and(|f| f.starts_with(&canonical_root)) {
            continue;
        }
        let Ok(meta) = full.metadata() else { continue };
        if !meta.is_file() || meta.len() > 2_000_000 || meta.len() > budget as u64 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(full) else { continue };
        budget = budget.saturating_sub(text.len());
        graph.files.push(fa_graph::index_file(path, &text, Language::JavaScript));
    }
}

/// The files of a private copy that are as Git left them, for the code map.
struct FromGit(fa_sys::git::Sealed);
impl fa_graph::Contents for FromGit {
    fn id(&self, path: &str) -> Option<&str> {
        self.0.files.get(path).map(|file| file.blob.as_str())
    }
    fn read(&self, ids: &[&str], each: &mut dyn FnMut(Vec<u8>) -> Result<()>) -> Result<()> {
        self.0.read(ids, each)
    }
}

/// Seconds between samples of a dense profile. The Python probe goes no lower than 0.5 ms, and the
/// timer of Node on Windows gives about 0.56 ms. The scan reports the spacing it really got.
const DENSE_INTERVAL_S: f64 = 0.00025;

fn scan(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let options = fa_graph::IndexOptions {
        include: p.config.project.include.clone(),
        exclude: p.exclude(),
        languages: p.config.project.languages.clone(),
    };
    // The app places each session in its own directory below the
    // project vault and holds its writer lock for this request.
    let home = r.state.parent().unwrap_or(&r.base);
    let map = |scope: fa_graph::Scope<'_>| {
        // A quick map opens a few files. For the whole project, ask Git's pack for the files that
        // nobody touched since the copy was made. A build may have changed some: those are read.
        let known = match scope {
            fa_graph::Scope::Full => fa_sys::git::Sealed::of(&r.base).map(FromGit),
            fa_graph::Scope::Observed(_) => None,
        };
        let known = known.as_ref().map(|known| known as &dyn fa_graph::Contents);
        fa_graph::build_cached_with(&r.base, &options, home, &Events, scope, known)
    };
    let mut index = if r.quick { None } else { Some(Ok(map(fa_graph::Scope::Full)?)) };
    let opts = profile::MeasureOptions {
        clean_runs: 1,
        census: !r.quick,
        memory_census: r.goal == resources::Goal::Memory || r.alloc,
        alloc: r.alloc,
        monitor_children: p.lang(fa_core::Language::Python).is_some(),
        hygiene: Hygiene::copy(),
        // The app made the commit, and nothing here reads it back.
        commit: false,
        interval_s: r.dense.then_some(DENSE_INTERVAL_S),
        ..Default::default()
    };
    let slot = &mut index;
    let mut seen = std::collections::BTreeSet::new();
    let reporting = &mut seen;
    let mut observed = Vec::new();
    let mut reporting_pids = std::collections::BTreeSet::new();
    let native = &mut observed;
    let pids = &mut reporting_pids;
    let m = profile::measure_with_observation(
        p,
        w,
        &r.base,
        move |run| {
            let reports = &run.reports;
            *reporting = children::seen(reports.iter().map(|report| report.argv.as_slice()), &r.base);
            pids.extend(reports.iter().map(|report| report.pid).filter(|&pid| pid != 0));
            native.clone_from(&run.children);
            let (built, _) = slot
                .get_or_insert_with(|| {
                    let mut paths = std::collections::HashSet::new();
                    for report in reports {
                        paths.extend(report.functions.iter().filter(|f| f.project).map(|f| f.file.as_str()));
                        paths.extend(report.io.iter().filter_map(|op| op.site_file.as_deref()));
                        paths.extend(report.allocs.iter().map(|allocation| allocation.file.as_str()));
                    }
                    map(fa_graph::Scope::Observed(&paths))
                })
                .as_mut()
                .ok()?;
            if p.config.checks.build.is_some() {
                index_emitted(&r.base, &mut built.graph, reports);
            }
            Some(&built.graph)
        },
        &opts,
        &Events,
    )?;
    let (index, cache) = index.context("profile did not request a source map")??;
    let report = &index.report;
    Events.detail(&format!(
        "Source map · {} parsed, {} reused, {} removed in {:.3}s",
        report.files_parsed, report.files_reused, report.files_removed, report.seconds
    ));
    Events.step("Analyzing measured costs and dependencies");
    let findings = fa_detect::detect(&DetectInput { profile: &m, graph: &index.graph, config: &p.config });
    let mut issues = Vec::new();
    let mut wait_sites = Vec::new();
    for mut f in findings {
        if matches!(
            f.detector.as_str(),
            "n-plus-one" | "sequential-waits" | "repeated-io" | "polling" | "lock-wait" | "idle-wait"
        ) {
            wait_sites.extend(f.targets.iter().cloned());
        }
        // A live request or statement can contain user data. Counts and durations
        // suffice to rank a change and generate the shared agent response.
        f.evidence.retain(|entry| entry.label != "example" && !entry.label.ends_with(": example"));
        // Detectors supply observations. Cost estimates and target choices belong to the planner.
        let mut strategies: Vec<_> =
            f.plays.iter().filter(|k| **k != fa_core::PlayKind::NativePort).map(|k| k.id()).collect();
        strategies.dedup();
        let portable = f.plays.contains(&fa_core::PlayKind::NativePort);
        issues.push(json!({"id":f.id,"kind":f.detector,"title":f.title,"targets":f.targets,
         "share":f.share,"strategies":strategies,"portable":portable,"locations":f.locations,
         "evidence":f.evidence,"risk":f.risk,"blockers":f.blockers}));
    }
    issues.sort_by(|a, b| b["share"].as_f64().partial_cmp(&a["share"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    let started = children::Children::of(&m, seen, &r.base).with_observation(observed, reporting_pids);
    let (functions, links) = context::describe(&m, &index.graph, r.quick, &wait_sites, &started, &r.base);
    // First, because only the first notes are read.
    let notes: Vec<_> = started.note(m.wall()).into_iter().chain(m.notes.iter().cloned()).collect();
    let mut stacks = m.stacks.clone();
    stacks.sort_by(|a, b| b.self_s.total_cmp(&a.self_s));
    let flame: Vec<_> = stacks
        .iter()
        .take(400)
        .map(|s| {
            let frames: Vec<_> = s
                .frames
                .iter()
                .filter_map(|&i| m.functions.get(i as usize))
                .map(|f| f.symbol.name.as_str())
                .take(60)
                .collect();
            json!([frames, s.self_s])
        })
        .collect();
    let config = &p.config;
    let usage = m.clean_usage.as_ref().map(
        |u| json!({"peakBytes":u.peak_rss_bytes,"cpuSeconds":u.cpu_s,"readBytes":u.read_bytes,"writeBytes":u.write_bytes}),
    );
    Ok(
        json!({"level":"replay","usage":usage,"files":report.files_total,"symbols":report.symbols,"parseErrors":report.parse_errors,"languages":m.languages,
       "index":{"parsed":report.files_parsed,"reused":report.files_reused,"removed":report.files_removed,"seconds":report.seconds,"cache":cache},
       "seconds":m.clean_wall_s,"profileSeconds":m.wall(),"command":w.run.display(),"workload":w.name,
       "probes":m.processes,"notes":notes,"childProcesses":started.evidence(m.wall(), &r.base),
       "quick":r.quick,"interval":m.interval_s,"stdoutChecks":m.stdout_checks,"links":links,"checks":context::checks(config),
       "issues":issues,"hot":functions,"account":account::of(&m, &started),"libraries":account::libraries(&m),"flame":flame,"ports":config.play_enabled(fa_core::PlayKind::NativePort),
       "built":config.checks.build.is_some(),"tests":config.checks.test.is_some(),"runs":config.proof.runs,"gain":config.proof.min_gain.0}),
    )
}

/// The scan the workload allows. Whether a shell or a task runner starts anything we can time is
/// only known after a run: when it does not, the command is measured as a whole.
fn observe(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    if p.langs.is_empty() {
        return portable::scan(p, w, r);
    }
    if portable::deep(w) {
        return scan(p, w, r);
    }
    match scan(p, w, r) {
        Ok(found)
            if found["hot"].as_array().is_some_and(|rows| !rows.is_empty())
                || (found["probes"].as_u64().unwrap_or(0) > 0
                    && found["childProcesses"].as_array().is_some_and(|rows| !rows.is_empty())) =>
        {
            Ok(found)
        }
        _ => {
            // The same build and the same workload configuration apply even
            // when the launcher didn't start a process we could instrument.
            let whole = Project::new(&r.state, p.config.clone(), Vec::new());
            portable::scan(&whole, w, r)
        }
    }
}

fn execute(supervised: bool) -> Result<Value> {
    let mut data = String::new();
    if supervised {
        io::stdin().read_line(&mut data)?;
        // A byte or the end of this private channel means: stop. No signal handler or shell command is
        // needed to end the programs that were started.
        std::thread::Builder::new().name("supervisor".into()).spawn(|| {
            let _ = io::stdin().read_exact(&mut [0u8; 1]);
            fa_sys::proc::cancel_worker();
        })?;
    } else {
        io::stdin().read_to_string(&mut data)?;
    }
    // `power` is arithmetic on the numbers it is sent: no checkout, no project, no program runs.
    if power::wanted(&data) {
        return power::run(&data);
    }
    let r: Request = serde_json::from_str(&data).context("invalid worker request")?;
    if r.op == "version" {
        return Ok(json!({"version":env!("CARGO_PKG_VERSION"),"protocol":2}));
    }
    ensure!(
        r.base.is_absolute() && r.state.is_absolute() && r.base.join(".git").exists() && r.base.starts_with(&r.state),
        "expected a private checkout"
    );
    if r.op == "changes" {
        return changes(&r);
    }
    let mut p = project(&r)?;
    // Beside the folders of the projects, so that Python's own modules are compiled once and for all.
    let shared = r.state.ancestors().nth(2).unwrap_or(&r.state).join(".pyc");
    let _modules = fa_measure::bytecode::Bytecode::new(&shared, &r.state);
    p.bytecode = Some(shared);
    let w = p.config.workload(r.workload.as_deref())?;
    ensure!(
        !r.quick || (r.op == "scan" && !p.langs.is_empty()),
        "--quick requires a Python, JavaScript or TypeScript scan"
    );
    let filters = fa_measure::run::stdout_filter(w)?;
    match r.op.as_str() {
        "scan" => {
            // Build once before choosing a profiler. A launcher fallback must not
            // rerun a build, and all adapters need its time and peak memory.
            let build_seconds = if let Some(command) = &p.config.checks.build {
                Events.step("Building the baseline outside the timer");
                let timeout = if p.langs.is_empty() {
                    verify::check_limit(&p)
                } else {
                    p.config.checks.timeout.map(|s| s.duration()).unwrap_or(std::time::Duration::from_secs(300))
                };
                let done = fa_measure::run::run_check(&p, &r.base, command, timeout, None)?;
                ensure!(done.ok, "baseline build failed. {}", done.summary);
                verify::note_memory(&r.state, done.sample.peak_rss_bytes)?;
                Some(done.sample.wall_s)
            } else {
                None
            };
            // A launcher may need both the instrumented and the portable
            // path. Warm the baseline once, before the first clean sample.
            for n in 1..=w.warmup {
                Events.detail(&format!("warm-up run {n} of {}", w.warmup));
                fa_measure::run::warm(&p, &r.base, w, Hygiene::copy())?;
            }
            let measured = Workload { warmup: 0, ..w.clone() };
            let mut view = observe(&p, &measured, &r)?;
            if let Some(seconds) = build_seconds {
                view["buildSeconds"] = json!(seconds);
            }
            if w.warmup > 0 {
                view["warmup"] = json!(w.warmup);
            }
            if w.stdout == fa_core::config::StdoutMode::Ignore {
                view["stdoutPolicy"] = json!({"mode":"ignore"});
            } else if let Some(filters) = filters {
                view["stdoutPolicy"] = json!({"mode":"filtered","patterns":filters.len()});
            }
            Ok(view)
        }
        "verify" => verify::run(&p, w, &r),
        "resources" => verify::measure_resources(&p, w, &r),
        "guard" => verify::guard(&p, w, &r),
        _ => bail!("unknown worker operation"),
    }
}

/// The hidden first argument that turns `fast` into this program.
pub const ENGINE: &str = "--engine";

/// Answers one request from stdin and returns the exit code. The arguments choose what for:
/// `--supervised` stops when stdin closes, `--profiler` is the profiler of the other languages and
/// `--resident` watches the memory of a running process.
pub fn run(args: &[String]) -> i32 {
    let done = match args.first().map(String::as_str) {
        Some("--resident") => resident::run(&args[1..]).map(|()| None).map_err(Into::into),
        Some("--profiler") => profiler().map(Some),
        mode => execute(mode == Some("--supervised")).map(|answer| Some(answer.to_string())),
    };
    match done {
        Ok(answer) => {
            if let Some(answer) = answer {
                println!("{answer}");
            }
            0
        }
        // These two are not asked in JSON, and whoever started them reads their last words.
        Err(error) if matches!(args.first().map(String::as_str), Some("--resident" | "--profiler")) => {
            eprintln!("Error: {error:#}");
            1
        }
        Err(error) => {
            println!("{}", json!({"error": format!("{error:#}")}));
            1
        }
    }
}

fn profiler() -> Result<String> {
    let argv: Vec<String> = serde_json::from_reader(io::stdin().lock())?;
    Ok(fa_profiles::measure_command(argv)?.to_string())
}
