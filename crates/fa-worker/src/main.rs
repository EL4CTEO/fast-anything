//! Private, single-request process interface. Only the coordinator writes user-facing output.
mod cargo_cache;
mod context;
mod portable;
mod verify;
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
    js_build: Vec<String>,
    js_check: Vec<String>,
    js_imports: Vec<String>,
    js_config: Option<String>,
    js_links: Vec<String>,
    runs: Option<u32>,
    gain: Option<f64>,
    diff: String,
    alloc: bool,
    quick: bool,
    whole: bool,
    profile_command: Vec<String>,
    build: Vec<String>,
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

fn project(r: &Request) -> Result<Project> {
    let mut cfg = if r.base.join("fast.toml").is_file() {
        let text = std::fs::read_to_string(r.base.join("fast.toml"))?;
        let mut table = toml::from_str::<toml::Table>(&text)?;
        if let Some(langs) = table
            .get_mut("project")
            .and_then(toml::Value::as_table_mut)
            .and_then(|project| project.get_mut("languages"))
            .and_then(toml::Value::as_array_mut)
        {
            langs.retain(|v| !matches!(v.as_str(),Some(name) if !matches!(name,"python"|"javascript"|"typescript")));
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
    if r.whole || !r.profile_command.is_empty() || !portable::deep(cfg.workload(r.workload.as_deref())?) {
        return Ok(Project::new(&r.state, cfg, Vec::new()));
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

fn scan(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    if let Some(command) = &p.config.checks.build {
        Events.step("Building the baseline before measurement");
        let timeout = p.config.checks.timeout.map(|s| s.duration()).unwrap_or(std::time::Duration::from_secs(300));
        let done = cargo_cache::run_check(p, &r.state, &r.base, command, timeout)?;
        ensure!(done.ok, "baseline build failed. {}", done.summary);
    }
    let options = fa_graph::IndexOptions {
        include: p.config.project.include.clone(),
        exclude: p.exclude(),
        languages: p.config.project.languages.clone(),
    };
    let mut index =
        if r.quick { None } else { Some(Ok(fa_graph::build(&r.base, &options, &Graph::default(), &Events)?)) };
    let opts = profile::MeasureOptions {
        clean_runs: 1,
        census: !r.quick,
        alloc: r.alloc,
        hygiene: Hygiene::copy(),
        ..Default::default()
    };
    let slot = &mut index;
    let m = profile::measure_with_index(
        p,
        w,
        &r.base,
        move |reports| {
            let built = slot
                .get_or_insert_with(|| {
                    let mut paths = std::collections::HashSet::new();
                    for report in reports {
                        paths.extend(report.functions.iter().filter(|f| f.project).map(|f| f.file.as_str()));
                        paths.extend(report.io.iter().filter_map(|op| op.site_file.as_deref()));
                        paths.extend(report.allocs.iter().map(|allocation| allocation.file.as_str()));
                    }
                    fa_graph::build_matching(&r.base, &options, &Graph::default(), &Events, |path| paths.contains(path))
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
    let index = index.context("profile did not request a source map")??;
    Events.step("Analyzing measured costs and dependencies");
    let findings = fa_detect::detect(&DetectInput { profile: &m, graph: &index.graph, config: &p.config });
    let mut issues = Vec::new();
    let mut wait_sites = Vec::new();
    for mut f in findings {
        if matches!(f.detector.as_str(), "n-plus-one" | "sequential-waits" | "repeated-io") {
            wait_sites.extend(f.targets.iter().cloned());
        }
        // A live request or statement can contain user data. Counts and durations
        // suffice to rank a change and generate the shared agent response.
        f.evidence.retain(|entry| entry.label != "example");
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
    let (functions, links) = context::describe(&m, &index.graph, r.quick, &wait_sites);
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
    Ok(
        json!({"level":"replay","files":index.report.files_total,"symbols":index.report.symbols,"parseErrors":index.report.parse_errors,"languages":m.languages,
       "seconds":m.clean_wall_s,"command":w.run.display(),"workload":w.name,"probes":m.processes,"notes":m.notes,
       "quick":r.quick,"stdoutChecks":m.stdout_checks,"links":links,"checks":context::checks(config),
       "issues":issues,"hot":functions,"flame":flame,"ports":config.play_enabled(fa_core::PlayKind::NativePort),
       "built":config.checks.build.is_some(),"tests":config.checks.test.is_some(),"runs":config.proof.runs,"gain":config.proof.min_gain.0}),
    )
}

fn execute() -> Result<Value> {
    let mut data = String::new();
    if std::env::args().nth(1).as_deref() == Some("--supervised") {
        io::stdin().read_line(&mut data)?;
        // A byte or EOF on this private channel means cancellation. No async
        // signal handlers or shell commands are needed to terminate children.
        std::thread::Builder::new().name("supervisor".into()).spawn(|| {
            let _ = io::stdin().read_exact(&mut [0u8; 1]);
            fa_sys::proc::cancel_worker();
        })?;
    } else {
        io::stdin().read_to_string(&mut data)?;
    }
    let r: Request = serde_json::from_str(&data).context("invalid worker request")?;
    if r.op == "version" {
        return Ok(json!({"version":env!("CARGO_PKG_VERSION"),"protocol":2}));
    }
    ensure!(
        r.base.is_absolute() && r.state.is_absolute() && r.base.join(".git").exists() && r.base.starts_with(&r.state),
        "expected a private checkout"
    );
    let p = project(&r)?;
    let w = p.config.workload(r.workload.as_deref())?;
    ensure!(
        !r.quick || (r.op == "scan" && !p.langs.is_empty()),
        "--quick requires a Python, JavaScript or TypeScript scan"
    );
    let filters = fa_measure::run::stdout_filter(w)?;
    match r.op.as_str() {
        "scan" => {
            let mut view = if p.langs.is_empty() { portable::scan(&p, w, &r)? } else { scan(&p, w, &r)? };
            if w.stdout == fa_core::config::StdoutMode::Ignore {
                view["stdoutPolicy"] = json!({"mode":"ignore"});
            } else if let Some(filters) = filters {
                view["stdoutPolicy"] = json!({"mode":"filtered","patterns":filters.len()});
            }
            Ok(view)
        }
        "verify" => verify::run(&p, w, &r),
        _ => bail!("unknown worker operation"),
    }
}

fn main() {
    match execute() {
        Ok(v) => println!("{v}"),
        Err(e) => {
            println!("{}", json!({"error":format!("{e:#}")}));
            std::process::exit(1);
        }
    }
}
