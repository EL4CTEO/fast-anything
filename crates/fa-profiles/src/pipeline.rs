//! The steps (scan, port, verify, enable, bench, report) shared by the CLI and the MCP server.

use crate::backend::{self, Lang};
use crate::bench::{self, BenchResult};
use crate::hotspot::{self, Hotspot};
use crate::measurement::attribution_notes;
use crate::report::{self, ReportOut};
use crate::state::{Ctx, Port, Verify};
use crate::{agent, show, ui, util};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct ScanOut {
    pub command: Vec<String>,
    pub wall: f64,
    pub hotspots: Vec<Hotspot>,
    pub notes: Vec<String>,
    /// Where what the app printed while it was profiled is kept; None when it printed nothing.
    pub app_output: Option<PathBuf>,
    /// Median time of the app without the profiler, when the scan was calibrated.
    pub unprofiled: Option<f64>,
}

impl ScanOut {
    /// How many times slower the profiled run was than the app on its own.
    pub fn overhead(&self) -> Option<f64> {
        self.unprofiled.filter(|&u| u > 0.0 && self.wall > 0.0).map(|u| self.wall / u)
    }
}

/// Runs of the app without the profiler for  scan --calibrate.
pub const CALIBRATION_RUNS: usize = 3;

/// `duration`: stop the app after that many seconds (a GUI or a server that doesn't exit on its own).
pub fn scan(root: &Path, command: Vec<String>, duration: Option<f64>) -> Result<ScanOut> {
    scan_with(root, command, duration, false, false)
}

/// `calibrate`: also time the app without the profiler, so the profiler's overhead is known (#142).
/// `keep_failed`: rank the profile even if the app exits non-zero (Python), with a note saying so.
pub fn scan_with(
    root: &Path,
    command: Vec<String>,
    duration: Option<f64>,
    calibrate: bool,
    keep_failed: bool,
) -> Result<ScanOut> {
    ensure!(
        !(calibrate && duration.is_some()),
        "--calibrate times the app until it exits, so it can't be used with --duration"
    );
    // a scan writes a new state anyway, so one that can't be read is no reason to stop it
    let mut ctx = Ctx::open_or_reset(root)?;
    let app_output = ctx.fast.join("app.log");
    let _ = fs::remove_file(&app_output);
    let (lang, exe, profile) = crate::measurement::collect(&mut ctx, command, duration, keep_failed)?;
    let command = ctx.state.command.clone();
    let app_output = keep_output(&app_output, &profile.output)?;
    let hotspots = hotspot::rank(profile.functions, profile.wall);
    let mut notes = profile.notes;
    notes.extend(attribution_notes(lang, &hotspots));
    ctx.state.lang = lang;
    ctx.state.runtime = Some(exe);
    ctx.state.base = profile.base;
    ctx.state.wall = profile.wall;
    ctx.state.hotspots = hotspots.clone();
    ctx.state.unprofiled = None;
    ctx.save()?;
    let unprofiled = if calibrate {
        ui::step(format!("timing it {CALIBRATION_RUNS} times without the profiler"));
        let u = bench::unprofiled(&ctx, CALIBRATION_RUNS).context("timing the app without the profiler")?;
        ctx.state.unprofiled = Some(u);
        ctx.save()?;
        Some(u)
    } else {
        None
    };
    Ok(ScanOut { command, wall: profile.wall, hotspots, notes, app_output, unprofiled })
}

/// What  scan --explain  finds without running the app (#136).
#[derive(Serialize)]
pub struct Explain {
    pub command: Vec<String>,
    pub lang: Option<Lang>,
    pub runtime: Option<String>,
    /// Why the scan can't run as given; None when it can.
    pub problem: Option<String>,
    /// An Android module in the project, relative to it ("" for the project itself).
    pub android_module: Option<String>,
    pub notes: Vec<String>,
}

/// What a scan of `command` would profile, and what would stop it, without running the app.
pub fn explain(root: &Path, command: &[String]) -> Result<Explain> {
    ensure!(
        !command.is_empty(),
        "put the command that runs your app after --, e.g.  fast scan --explain -- python app.py"
    );
    let root = util::absolute(root);
    let android = crate::java::android_module(&root).map(|m| crate::util::forward_slashes(&m));
    let mut notes = Vec::new();
    if let Some(m) = &android {
        let module = if m.is_empty() { "this project".to_string() } else { m.clone() };
        notes.push(format!(
            "{module} is an Android module: it runs on ART, which the desktop JVM scan can't profile. Android Studio keeps Kotlin in app/src/main/java; the JVM scan needs a desktop run target (Gradle's application plugin, src/main/kotlin)"
        ));
        notes.push(crate::device::hint(None));
    }
    let (lang, runtime, problem) = match Lang::detect(&command[0]) {
        Err(e) => (None, None, Some(format!("{e:#}"))),
        Ok(lang) => {
            let lang = crate::cfamily::refine(lang, &command[1..]);
            let lang = crate::kotlin::refine(lang, &command[0], &root);
            match lang.resolve(&command[0], &command[1..], &root) {
                Ok(exe) => (Some(lang), Some(exe), None),
                Err(e) => (Some(lang), None, Some(format!("{e:#}"))),
            }
        }
    };
    Ok(Explain { command: command.to_vec(), lang, runtime, problem, android_module: android, notes })
}

/// Keep what the app printed, so a successful scan doesn't swallow it (#142).
fn keep_output(path: &Path, printed: &str) -> Result<Option<PathBuf>> {
    if printed.trim().is_empty() {
        return Ok(None);
    }
    fs::write(path, printed).with_context(|| format!("saving the app's output to {}", path.display()))?;
    Ok(Some(path.to_path_buf()))
}

fn pick<'a>(hotspots: &'a [Hotspot], id: Option<&str>) -> Result<&'a Hotspot> {
    let Some(id) = id else {
        return hotspots
            .iter()
            .find(|h| h.worth_it())
            .context("no function worth porting in the last scan (see  fast status  for why)");
    };
    // overloads share an id: the one worth porting, else one that can be ported, else the first listed
    if let Some(h) = hotspots.iter().filter(|h| h.id == id).min_by_key(|h| h.pick_order()) {
        return Ok(h);
    }
    let hits: Vec<&Hotspot> = hotspots.iter().filter(|h| h.name == id || h.qualname == id).collect();
    let mut ids: Vec<&str> = Vec::new();
    for h in &hits {
        if !ids.contains(&h.id.as_str()) {
            ids.push(&h.id);
        }
    }
    match (hits.iter().copied().min_by_key(|h| h.pick_order()), ids.len()) {
        (Some(h), 1) => Ok(h),
        (None, _) => bail!("{id} wasn't in the last scan; run  fast scan -- ...  again, or check the name"),
        _ => bail!("{id} is ambiguous: {}", ids.join(", ")),
    }
}

/// The folder (relative to the project) and the extension name of a port that doesn't exist yet. They are made
/// from the id alone, as they always were, so a hand-written port that names its module `fa_<id>` keeps
/// working. Only when another port already has that folder (compared without case: one folder on Windows and
/// macOS) or that extension name, as `work` and `Work` or `a_b.f` and `a.b_f` do, both get a tag of the exact id
/// so the two ports can't overwrite each other.
fn new_port_names(id: &str, ports: &BTreeMap<String, Port>) -> (String, String) {
    let dir = format!(".fast/ports/{}", id.replace([':', '/', '\\'], "."));
    let ext = format!("fa_{}", util::slug(id));
    let clash =
        ports.values().any(|p| p.id != id && (p.ext == ext || p.crate_dir.to_lowercase() == dir.to_lowercase()));
    if clash {
        let tag = util::tag(id);
        (format!("{dir}-{tag}"), format!("{ext}_{tag}"))
    } else {
        (dir, ext)
    }
}

/// The other port whose bridge files `id` would overwrite: some languages name them from the slug of the id,
/// which folds case and punctuation together.
fn bridge_clash<'a>(ctx: &'a Ctx, id: &str, lang: Lang) -> Option<&'a Port> {
    if !lang.names_bridge_by_slug() {
        return None;
    }
    let slug = util::slug(id);
    ctx.state.ports.values().find(|p| p.id != id && p.lang == lang && util::slug(&p.id) == slug)
}

#[derive(Serialize)]
pub struct PortOut {
    pub id: String,
    pub crate_dir: PathBuf,
    pub lib_rs: PathBuf,
    pub task_md: PathBuf,
    pub recorded: usize,
    pub calls_seen: u64,
    pub skipped: usize,
    pub task: String,
}

pub fn port(root: &Path, id: Option<&str>, samples: usize) -> Result<PortOut> {
    let mut ctx = Ctx::open(root)?;
    let exe = ctx.runtime()?.to_string();
    let lang = ctx.state.lang;
    let hs = pick(&ctx.state.hotspots, id)?.clone();
    if !hs.portable() {
        bail!("{} can't be ported yet: {}", hs.id, hs.blockers.join("; "));
    }
    if let Some(other) = bridge_clash(&ctx, &hs.id, lang) {
        bail!(
            "{} would overwrite the bridge files of {}: {} names them from the id with case and punctuation ignored. Port only one of the two",
            hs.id,
            other.id,
            lang.label()
        );
    }
    let module = hs.module.clone().unwrap_or_default();
    // a port that already exists keeps its names; a new one gets names no other id can share
    let (crate_rel, ext) = match ctx.state.ports.get(&hs.id) {
        Some(p) => (p.crate_dir.clone(), p.ext.clone()),
        None => new_port_names(&hs.id, &ctx.state.ports),
    };
    let dir = ctx.root.join(&crate_rel);
    fs::create_dir_all(&dir)?;

    ui::step(format!("running the app again to record real calls to {}", ui::bold(&hs.id)));
    let app_args = ctx.state.command[1..].to_vec();
    let rec = lang.record(&ctx, &exe, &app_args, &hs, &dir.join("recordings.jsonl"), samples.max(1))?;
    if rec.mutates {
        bail!(
            "{} changes its arguments in place (seen while recording). A Rust port can only return a value, so it would drop those changes. Have the function return the new value instead, then scan again.",
            hs.id
        );
    }
    if rec.kept == 0 {
        let types =
            if rec.unsupported.is_empty() { String::new() } else { format!(" (got: {})", rec.unsupported.join(", ")) };
        bail!(
            "recorded no usable calls to {} out of {}. Arguments and results must be plain data: numbers, strings, bytes, lists, tuples, dicts, sets{types}",
            hs.id,
            rec.calls
        );
    }
    let enabled = ctx.state.ports.get(&hs.id).is_some_and(|p| p.enabled);
    let helpers: Vec<Hotspot> = hs
        .calls
        .iter()
        .filter_map(|name| hotspot::helpers_named(&ctx.state.hotspots, &hs, name).first().copied())
        .cloned()
        .collect();
    let text = fs::read_to_string(ctx.root.join(&hs.file)).unwrap_or_default();
    let sources: Vec<&str> = std::iter::once(&hs).chain(&helpers).map(|h| h.source.as_str()).collect();
    let port = Port {
        id: hs.id.clone(),
        file: hs.file.clone(),
        module,
        func: hs.name.clone(),
        ext,
        crate_dir: crate_rel,
        recorded: rec.kept,
        calls_seen: rec.calls,
        verify: None,
        enabled,
        lang,
        owner: hs.owner.clone(),
        line: hs.line,
        sources: crate::state::verbatim(&text, &sources),
    };
    backend::hold_out(&dir.join("recordings.jsonl"), &ctx.holdout(&port))?;
    let task = lang.scaffold(&ctx, &hs, &helpers, &port)?;
    ctx.state.ports.insert(port.id.clone(), port);
    ctx.save()?;
    Ok(PortOut {
        id: hs.id,
        lib_rs: dir.join("src").join(if lang.c_bridge() { "port.rs" } else { "lib.rs" }),
        task_md: dir.join("TASK.md"),
        crate_dir: dir,
        recorded: rec.kept,
        calls_seen: rec.calls,
        skipped: rec.skipped,
        task,
    })
}

pub fn verify(root: &Path, id: Option<&str>) -> Result<(String, Verify)> {
    let mut ctx = Ctx::open(root)?;
    let id = ctx.resolve_port(id)?;
    let port = ctx.state.ports[&id].clone();
    let source_hash = backend::source_hash(&ctx.crate_dir(&port))?;
    if ctx.stale(&port) {
        ui::warn(format!("{} changed since {id} was recorded: {}", port.file, stale_hint(&id)));
    }
    ui::step(format!("building {} (release)", ui::bold(&port.ext)));
    let v = match backend::build(&ctx, &port)? {
        Err(log) => Verify { built: false, build_log: Some(log), ..Verify::default() },
        Ok(_) => {
            ui::step(format!(
                "replaying {} recorded call{} against the Rust port",
                port.recorded,
                if port.recorded == 1 { "" } else { "s" }
            ));
            let visible = util::count_lines(&ctx.crate_dir(&port).join("recordings.jsonl"));
            let mut v = port.lang.verify(&ctx, &port)?;
            backend::finish_replay(&ctx, &port, visible, &mut v)?;
            v
        }
    };
    let mut v = v;
    v.lang = port.lang;
    v.source_hash = Some(source_hash);
    if !v.ok() && port.enabled {
        port.lang.disable(&ctx, &port)?;
        if let Some(p) = ctx.state.ports.get_mut(&id) {
            p.enabled = false;
        }
        v.switched_off = true;
        // also under --json and MCP: what the app runs just changed
        ui::notice(format!(
            "{id} was enabled; switched it back to {} because it no longer passes. Once verify passes, switch it on again with  fast enable {id}",
            port.lang.label()
        ));
    }
    if let Some(p) = ctx.state.ports.get_mut(&id) {
        p.verify = Some(v.clone());
    }
    ctx.save()?;
    Ok((id, v))
}

/// Verify every port; an enabled one that fails is switched back, as with a single verify.
pub fn verify_all(root: &Path) -> Result<Vec<(String, Verify)>> {
    let ids: Vec<String> = Ctx::open(root)?.state.ports.keys().cloned().collect();
    ensure!(!ids.is_empty(), "nothing ported yet: run  fast port");
    let mut results = Vec::with_capacity(ids.len());
    for id in &ids {
        let (id, v) = verify(root, Some(id))?;
        if !ui::quiet() {
            show::verify(&id, &v);
        }
        results.push((id, v));
    }
    Ok(results)
}

/// What to do about a port whose original changed after it was recorded.
pub fn stale_hint(id: &str) -> String {
    format!(
        "its recorded calls and Rust may be out of date. Run  fast port {id}  to record again, update the Rust, then verify (or --force)"
    )
}

/// When a scan finds nothing worth porting, explain why in plain terms and point
/// at the wins a Rust port cannot give. A tiny top share means the run's time is
/// outside the user's own CPU code — I/O, waiting, or libraries — where a port
/// does nothing. `top_share` is the largest hotspot share (0.0 when none showed up).
pub fn no_candidate_hint(top_share: f64) -> &'static str {
    if top_share < 0.10 {
        "This usually means the app is I/O-bound (waiting on the network, disk or a database) or spends its time inside libraries — a Rust port can't speed that up. Look instead at query and index tuning, caching, batching, and cutting round-trips."
    } else {
        "The hottest functions are either too small to matter or not portable yet (see the ✗ reasons). Nothing here is worth porting right now."
    }
}

/// Warn when verify had no held-out calls to cross-check against. Fewer than 5
/// recorded (non-derived) calls means `backend::hold_out` keeps none back, so
/// verify only replays calls the port's author already saw — a port that merely
/// special-cases those calls would still pass. `recorded` is the non-derived
/// recorded call count; `held_out` is how many verify held back.
pub fn no_holdout_warning(recorded: usize, held_out: usize) -> Option<&'static str> {
    if held_out == 0 && (1..5).contains(&recorded) {
        Some(
            "fewer than 5 recorded calls, so none were held out: verify only replays calls the Rust port already saw. Record more calls (re-run  fast port ) for real cross-validation.",
        )
    } else {
        None
    }
}

/// What to do about a port that's right but slower than the original.
pub fn slower_hint() -> &'static str {
    "calling into Rust costs more than this function's work, so it won't be switched on. Port its caller instead (fewer, bigger calls), or  enable --force"
}

/// Why a port too cheap to time (see Verify::too_cheap) isn't switched on.
pub fn too_cheap_hint(id: &str, v: &Verify) -> String {
    let m = v.micro.unwrap_or_default();
    format!(
        "{id} takes about as long as reading the clock ({} per call in {}, the clock {}), so verify can't tell whether Rust saves anything: {}",
        util::nanos(m.original_ns),
        v.lang.label(),
        util::nanos(m.clock_ns),
        slower_hint()
    )
}

/// Whether the crate is not exactly the one covered by the last verify. Old state without a hash
/// keeps its legacy behavior; re-porting clears verify and therefore always needs a new one.
fn crate_needs_verify(ctx: &Ctx, port: &Port) -> Result<bool> {
    let Some(verify) = &port.verify else { return Ok(true) };
    let Some(expected) = verify.source_hash.as_deref() else { return Ok(false) };
    Ok(backend::source_hash(&ctx.crate_dir(port))? != expected)
}

pub fn enable(root: &Path, id: Option<&str>, force: bool) -> Result<String> {
    let mut ctx = Ctx::open(root)?;
    let id = ctx.resolve_port(id)?;
    let port = ctx.state.ports[&id].clone();
    if ctx.stale(&port) && !force {
        bail!("{} changed since {id} was recorded: {}", port.file, stale_hint(&id));
    }
    let verified = port.verify.as_ref().is_some_and(Verify::ok);
    if !verified && !force {
        bail!("{id} hasn't passed verify yet: run  fast verify {id}  (or --force)");
    }
    if !force && crate_needs_verify(&ctx, &port)? {
        bail!("{id}'s Rust changed since it passed verify: run  fast verify {id}  (or --force)");
    }
    // too cheap to time comes first: a few-ns function measures 1.0x either way, so "slower" is noise
    if let Some(v) = port.verify.as_ref().filter(|v| v.too_cheap() && !force) {
        bail!("{}", too_cheap_hint(&id, v));
    }
    if let Some(m) = port.verify.as_ref().filter(|v| v.slower() && !force).and_then(|v| v.micro) {
        bail!("{id} is {} slower per call in Rust: {}", util::times(1.0 / m.speedup), slower_hint());
    }
    port.lang.enable(&ctx, &port)?;
    if let Some(p) = ctx.state.ports.get_mut(&id) {
        p.enabled = true;
    }
    ctx.save()?;
    Ok(id)
}

fn markers_for_port(port: &Port) -> Vec<(String, String)> {
    let (comment, ids): (&str, Vec<String>) = match port.lang {
        Lang::Python | Lang::Ruby | Lang::R | Lang::PowerShell => ("#", vec![port.id.clone()]),
        Lang::Php | Lang::C | Lang::Cpp | Lang::Cuda => ("//", vec![port.id.clone(), format!("{} bridge", port.id)]),
        Lang::Swift => ("//", vec![port.id.clone(), format!("{} end", port.id), format!("{} bridge", port.id)]),
        _ => ("//", vec![port.id.clone()]),
    };
    ids.iter().map(|id| backend::markers(comment, id)).collect()
}

pub fn disable(root: &Path, id: Option<&str>) -> Result<String> {
    let mut ctx = Ctx::open(root)?;
    let id = ctx.resolve_port(id)?;
    let port = &ctx.state.ports[&id];
    let file = ctx.root.join(&port.file);
    let before = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    for (begin, end) in markers_for_port(port) {
        ensure!(
            before.contains(&begin) == before.contains(&end),
            "the fast-anything block for {id} is incomplete; restore its begin/end markers before disabling"
        );
    }
    port.lang.disable(&ctx, port)?;
    let after = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    for (begin, end) in markers_for_port(port) {
        ensure!(!after.contains(&begin) && !after.contains(&end), "the fast-anything block for {id} wasn't removed");
    }
    if let Some(p) = ctx.state.ports.get_mut(&id) {
        p.enabled = false;
    }
    ctx.save()?;
    Ok(id)
}

/// Switch every enabled port back to the original code; returns their ids.
pub fn disable_all(root: &Path) -> Result<Vec<String>> {
    let ids: Vec<String> = Ctx::open(root)?.state.ports.values().filter(|p| p.enabled).map(|p| p.id.clone()).collect();
    for id in &ids {
        disable(root, Some(id))?;
    }
    Ok(ids)
}

pub fn build_all(root: &Path) -> Result<()> {
    let ctx = Ctx::open(root)?;
    ensure!(!ctx.state.ports.is_empty(), "nothing ported yet");
    let mut failed = 0;
    for port in ctx.state.ports.values() {
        if port.enabled && crate_needs_verify(&ctx, port)? {
            failed += 1;
            ui::error(format!(
                "{} is switched on and its Rust hasn't passed verify in its current state; run  fast verify {}",
                port.id, port.id
            ));
            continue;
        }
        ui::step(format!("building {}", ui::bold(&port.id)));
        match backend::build(&ctx, port)? {
            Ok(path) => ui::ok(format!("{}", path.display())),
            Err(log) => {
                failed += 1;
                ui::error(format!("{} doesn't compile:\n{log}", port.id));
            }
        }
    }
    ensure!(failed == 0, "{failed} port(s) didn't build");
    Ok(())
}

/// Remove the build cache (.fast/target) or reset the entire .fast directory.
pub fn clean(root: &Path, all: bool) -> Result<()> {
    let fast_dir = root.join(".fast");
    if !fast_dir.exists() {
        ui::ok("nothing to clean (.fast folder does not exist)");
        return Ok(());
    }

    if all {
        // without a readable state there's no telling which ports are switched on
        let disabled = if crate::state::unreadable(root) {
            ui::notice(
                ".fast/state.json can't be read, so ports that are switched on can't be switched back: if one was, remove its  >>> fast-anything  block from your source file",
            );
            Vec::new()
        } else {
            disable_all(root)?
        };
        for id in disabled {
            ui::ok(format!("{} is back to the original code", ui::bold(&id)));
        }
        if fast_dir.exists() {
            fs::remove_dir_all(&fast_dir).with_context(|| format!("removing {}", fast_dir.display()))?;
        }
        ui::ok("removed .fast and reset all state");
    } else {
        let target_dir = fast_dir.join("target");
        if target_dir.exists() {
            fs::remove_dir_all(&target_dir).with_context(|| format!("removing {}", target_dir.display()))?;
            ui::ok("removed .fast/target build cache");
        } else {
            ui::ok(".fast/target build cache is already clean");
        }
    }
    Ok(())
}

pub fn bench(root: &Path, runs: usize) -> Result<BenchResult> {
    let mut ctx = Ctx::open(root)?;
    for p in ctx.state.ports.values().filter(|p| p.enabled && ctx.stale(p)) {
        ui::warn(format!("{} changed since {} was recorded: {}", p.file, p.id, stale_hint(&p.id)));
    }
    let result = bench::run(&ctx, runs.max(1))?;
    ctx.state.bench = Some(result.clone());
    ctx.save()?;
    Ok(result)
}

pub fn report(root: &Path, include_android: bool) -> Result<ReportOut> {
    report::write(&Ctx::open(root)?, include_android)
}

/// What the agent gets told after a failed attempt, or a right one that's slower than the original.
pub fn feedback(v: &Verify) -> String {
    if v.ok()
        && let Some(m) = v.micro.filter(|_| v.slower())
    {
        return format!(
            "\n\n## Your last attempt is right but slow\n\n\
             All {} cases match, but a call takes {} in Rust against {} in the original ({} slower).\n\
             Make it faster without changing any result: borrow inputs instead of converting them, \
             no allocation or cloning per call, `with_capacity`, fast paths for common cases.\n{}",
            v.total,
            util::nanos(m.rust_ns),
            util::nanos(m.original_ns),
            util::times(1.0 / m.speedup),
            if v.lang.c_bridge() { "\nFix src/port.rs.\n" } else { "\nFix src/lib.rs.\n" }
        );
    }
    let mut out = String::from("\n\n## Your last attempt failed\n\n");
    if let Some(log) = &v.build_log {
        out.push_str("It doesn't compile:\n\n```\n");
        out.push_str(log);
        out.push_str("\n```\n");
    } else {
        out.push_str(&format!("{} of {} recorded calls came out different:\n\n", v.failed, v.total));
        for f in &v.failures {
            out.push_str(&format!("- `{}` should give `{}`, the port gave `{}`\n", f.call, f.expected, f.got));
        }
        if v.failures.iter().any(|f| f.call.starts_with("(held out) ")) {
            out.push_str(
                "\nCalls marked (held out) aren't in recordings.jsonl: port the logic, not the calls you were shown.\n",
            );
        }
    }
    out.push_str(if v.lang.c_bridge() { "\nFix src/port.rs.\n" } else { "\nFix src/lib.rs.\n" });
    out
}

pub fn agent_port(root: &Path, id: &str, agent_spec: &str, attempts: usize) -> Result<Verify> {
    let attempts = attempts.max(1);
    let mut last: Option<Verify> = None;
    // A port that's right but slower goes back to the agent to speed up; if no later attempt is both
    // right and faster, its sources are put back. One too cheap to time can't be shown faster.
    let mut right: Option<(Verify, Snapshot)> = None;
    for attempt in 1..=attempts {
        let ctx = Ctx::open(root)?;
        let port = ctx.state.ports.get(id).with_context(|| format!("{id} isn't ported"))?.clone();
        let dir = ctx.crate_dir(&port);
        let mut prompt = fs::read_to_string(dir.join("TASK.md")).context("reading TASK.md")?;
        if let Some(v) = &last {
            prompt.push_str(&feedback(v));
        }
        ui::step(format!("{} is writing the Rust port (attempt {attempt}/{attempts})", ui::bold(agent_spec)));
        agent::run(agent_spec, &dir, &prompt, &dir.join("agent.log"))?;
        let (_, v) = verify(root, Some(id))?;
        if !ui::quiet() {
            show::verify(id, &v);
        }
        if v.ok() && (!v.slower() || v.too_cheap()) {
            return Ok(v);
        }
        if v.ok() && right.as_ref().is_none_or(|(best, _)| speedup(&v) > speedup(best)) {
            right = Some((v.clone(), snapshot(&dir)?));
        }
        last = Some(v);
    }
    if let Some((best, files)) = right
        && last.as_ref().is_none_or(|v| !v.ok() || speedup(v) < speedup(&best))
    {
        ui::step(format!("putting back the right attempt of {id} ({} per call)", util::times(speedup(&best))));
        let ctx = Ctx::open(root)?;
        let port = ctx.state.ports.get(id).with_context(|| format!("{id} isn't ported"))?;
        restore_snapshot(&ctx.crate_dir(port), &files)?;
        let (_, v) = verify(root, Some(id))?;
        return Ok(v);
    }
    Ok(last.unwrap_or_default())
}

fn speedup(v: &Verify) -> f64 {
    v.micro.map(|m| m.speedup).unwrap_or(0.0)
}

/// Cargo inputs for one attempt; recordings, TASK.md and agent.log are deliberately excluded.
type Snapshot = Vec<(PathBuf, Vec<u8>)>;

fn snapshot_files(dir: &Path, out: &mut Snapshot) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            snapshot_files(&path, out)?;
        } else {
            out.push((path.clone(), fs::read(&path)?));
        }
    }
    Ok(())
}

fn snapshot(dir: &Path) -> Result<Snapshot> {
    let mut out = vec![];
    for name in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        let path = dir.join(name);
        if path.is_file() {
            out.push((path.clone(), fs::read(path)?));
        }
    }
    let src = dir.join("src");
    if src.is_dir() {
        snapshot_files(&src, &mut out)?;
    }
    Ok(out)
}

fn restore_snapshot(dir: &Path, files: &Snapshot) -> Result<()> {
    for name in ["Cargo.lock", "build.rs"] {
        let path = dir.join(name);
        if !files.iter().any(|(saved, _)| saved == &path) {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
            }
        }
    }
    let src = dir.join("src");
    if src.exists() {
        fs::remove_dir_all(&src)?;
    }
    for (path, bytes) in files {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
    }
    Ok(())
}

/// The ids  go  ports: the first `top` functions worth it, each id once (overloads share one, and a port is
/// one function).
fn top_picks(hotspots: &[Hotspot], top: usize) -> Vec<String> {
    let mut picks: Vec<String> = Vec::new();
    for h in hotspots.iter().filter(|h| h.worth_it()) {
        if picks.len() < top.max(1) && !picks.contains(&h.id) {
            picks.push(h.id.clone());
        }
    }
    picks
}

pub fn go(
    root: &Path,
    command: Vec<String>,
    agent_spec: Option<&str>,
    top: usize,
    attempts: usize,
    runs: usize,
    samples: usize,
) -> Result<()> {
    let scanned = scan(root, command, None)?;
    show::scan(&scanned);
    let picks = top_picks(&scanned.hotspots, top);
    ensure!(
        !picks.is_empty(),
        "nothing worth porting: no portable function takes {}% or more of the run",
        hotspot::WORTH_IT * 100.0
    );

    let Some(agent_spec) = agent_spec else {
        for id in &picks {
            show::port(&port(root, Some(id), samples)?, false);
        }
        ui::line("");
        ui::line(format!(
            "  Now write the Rust: hand each TASK.md to your coding agent (or pass {}), then:",
            ui::bold("--agent claude")
        ));
        for id in &picks {
            show::next(&format!("fast verify {id} && fast enable {id}"));
        }
        show::next("fast bench");
        return Ok(());
    };

    let mut enabled = 0;
    for id in &picks {
        show::port(&port(root, Some(id), samples)?, false);
        let v = agent_port(root, id, agent_spec, attempts)?;
        if v.ok() && v.too_cheap() {
            ui::warn(too_cheap_hint(id, &v));
        } else if v.ok() && v.slower() {
            ui::warn(format!("{id}: right, but slower in Rust per call; {}", slower_hint()));
        } else if v.ok() {
            enable(root, Some(id), false)?;
            ui::ok(format!("{} now runs in Rust", ui::bold(id)));
            enabled += 1;
        } else {
            ui::warn(format!(
                "{id}: not right after {attempts} attempts; fix src/lib.rs by hand (see TASK.md), then  fast verify {id}"
            ));
        }
    }
    ensure!(enabled > 0, "no port both passed verification and ran faster");
    show::bench(&bench(root, runs)?);
    show::report(&report(root, false)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Micro;

    fn overload(line: u32, cumtime: f64, tottime: f64) -> Hotspot {
        let ranked = hotspot::rank(
            vec![Hotspot {
                id: String::new(),
                name: "work".into(),
                qualname: "work".into(),
                module: Some("App".into()),
                file: "App.java".into(),
                line,
                cumtime,
                tottime,
                portability: 1.0,
                ..Hotspot::default()
            }],
            10.0,
        );
        ranked.into_iter().next().unwrap()
    }

    #[test]
    fn overloads_port_the_one_worth_porting_whatever_the_order() {
        // work(int n) delegates to work(int n, int mod), which has the loop: same id, delegator listed first
        let (delegator, hot) = (overload(2, 9.9, 0.0), overload(6, 9.5, 9.5));
        assert_eq!(delegator.id, hot.id);
        assert!(!delegator.worth_it() && hot.worth_it());
        // state saved before overloads were put in order
        let old = vec![delegator.clone(), hot.clone()];
        assert_eq!(pick(&old, Some("App.work")).unwrap().line, 6);
        assert_eq!(pick(&old, Some("work")).unwrap().line, 6, "the bare name too");
        assert_eq!(pick(&old, None).unwrap().line, 6);
        assert_eq!(pick(&[hot.clone(), delegator.clone()], Some("App.work")).unwrap().line, 6);
        // none worth porting: the first one that can be ported
        let (small, smaller) = (overload(2, 0.1, 0.1), overload(6, 0.05, 0.05));
        assert_eq!(pick(&[small, smaller], Some("App.work")).unwrap().line, 2);
        // a blocked one never wins over a portable one
        let blocked = Hotspot { blockers: vec!["does I/O: print".into()], ..overload(2, 9.9, 9.9) };
        assert_eq!(pick(&[blocked, hot], Some("App.work")).unwrap().line, 6);
        // different ids are still ambiguous, and an unknown name still isn't there
        let other = Hotspot { id: "App.other.work".into(), qualname: "other.work".into(), ..overload(9, 1.0, 1.0) };
        let err = pick(&[delegator, other], Some("work")).unwrap_err().to_string();
        assert!(err.contains("ambiguous") && err.contains("App.work") && err.contains("App.other.work"), "{err}");
        assert!(pick(&[], Some("nope")).unwrap_err().to_string().contains("wasn't in the last scan"));
    }

    #[test]
    fn go_ports_each_id_once_even_when_overloads_are_both_hot() {
        let (a, b) = (overload(2, 9.5, 9.5), overload(6, 9.0, 9.0));
        let other = Hotspot { id: "App.other".into(), ..overload(9, 8.0, 8.0) };
        assert!(a.worth_it() && b.worth_it());
        let ranked = [a, b, other];
        assert_eq!(top_picks(&ranked, 2), ["App.work", "App.other"]);
        assert_eq!(top_picks(&ranked, 1), ["App.work"]);
        assert_eq!(top_picks(&ranked, 0), ["App.work"], "at least one");
        assert!(top_picks(&[], 3).is_empty());
    }

    #[test]
    fn ports_of_ids_that_slug_alike_get_their_own_folder_and_extension() {
        let ids = ["app.py:work", "app.py:Work", "a_b.f", "a.b_f", "m.f-1", "m.f_1"];
        // each id is ported in turn, as `port` does, so every one sees the ports made before it
        let (root, port) = project("names");
        let mut ports = BTreeMap::new();
        let mut names: Vec<(String, String)> = Vec::new();
        for id in ids {
            let (dir, ext) = new_port_names(id, &ports);
            ports.insert(
                id.to_string(),
                Port { id: id.into(), crate_dir: dir.clone(), ext: ext.clone(), ..port.clone() },
            );
            names.push((dir, ext));
        }
        let _ = fs::remove_dir_all(root);
        for (i, (dir, ext)) in names.iter().enumerate() {
            assert!(dir.starts_with(".fast/ports/") && !dir.contains(':'), "{dir}");
            assert!(
                ext.starts_with("fa_")
                    && ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            );
            for (other_dir, other_ext) in &names[i + 1..] {
                // a case-insensitive file system sees lower case only
                assert_ne!(dir.to_lowercase(), other_dir.to_lowercase());
                assert_ne!(ext, other_ext);
            }
        }
        assert_eq!(new_port_names("app.py:work", &BTreeMap::new()), new_port_names("app.py:work", &ports));
        // with nothing in the way a name is the plain one, so a hand-written port can still call its module that
        assert_eq!(
            new_port_names("fuzzy.find_duplicates", &BTreeMap::new()),
            (".fast/ports/fuzzy.find_duplicates".to_string(), "fa_fuzzy_find_duplicates".to_string())
        );
    }

    #[test]
    fn bridge_files_named_from_the_slug_are_not_shared_between_ports() {
        let (root, port) = project("clash");
        let mut ctx = Ctx::open(&root).unwrap();
        let java = |id: &str| Port { id: id.into(), lang: Lang::Java, ..port.clone() };
        ctx.state.ports.insert("App.Sum".into(), java("App.Sum"));
        assert_eq!(bridge_clash(&ctx, "App.sum", Lang::Java).map(|p| p.id.as_str()), Some("App.Sum"));
        assert!(bridge_clash(&ctx, "App.Sum", Lang::Java).is_none(), "porting it again is fine");
        assert!(bridge_clash(&ctx, "App.total", Lang::Java).is_none());
        assert!(bridge_clash(&ctx, "App.sum", Lang::Kotlin).is_none(), "another language, another bridge");
        // a language whose bridge is named after the (tagged) extension has no clash
        ctx.state.ports.insert("app.py:work".into(), Port { lang: Lang::Python, ..port.clone() });
        assert!(bridge_clash(&ctx, "app.py:Work", Lang::Python).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn scan_notes_say_what_the_ranking_cant() {
        let h = |share: f64, ncalls: u64| Hotspot { share, ncalls, ..Hotspot::default() };
        assert!(attribution_notes(Lang::Go, &[]).is_empty());
        assert!(attribution_notes(Lang::Python, &[h(0.99, 1), h(0.6, 1_000)]).is_empty(), "cProfile counts calls");
        assert!(attribution_notes(Lang::Cpp, &[h(0.84, 0), h(0.83, 0)]).is_empty(), "measured zeros");
        let sampled = attribution_notes(Lang::CSharp, &[h(0.84, 0), h(0.83, 0)]);
        assert_eq!(sampled.len(), 1);
        assert!(sampled[0].contains("no call counts"), "{sampled:?}");
        let low = attribution_notes(Lang::Go, &[h(0.203, 0), h(0.1, 0)]);
        assert!(low.len() == 2 && low[1].starts_with("your biggest function takes only 20% of the run"), "{low:?}");
    }

    #[test]
    fn explain_names_an_android_module_without_running_anything() {
        let dir = std::env::temp_dir().join(format!("fa-explain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("app/src/main")).unwrap();
        fs::write(dir.join("app/build.gradle.kts"), r#"plugins { id("com.android.application") }"#).unwrap();
        let e = explain(&dir, &["./gradlew".into(), "run".into()]).unwrap();
        assert_eq!(e.android_module.as_deref(), Some("app"));
        assert!(e.notes[0].contains("app/src/main/java") && e.notes[1].contains("scan --android"), "{:?}", e.notes);
        let unknown = explain(&dir, &["nosuchtool-fa".into()]).unwrap();
        assert!(unknown.lang.is_none() && unknown.problem.is_some());
        assert!(!dir.join(".fast").exists(), "explain writes nothing");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_apps_output_is_kept_when_it_printed_something() {
        let dir = std::env::temp_dir().join(format!("fa-app-log-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("app.log");
        assert_eq!(keep_output(&log, "  \n").unwrap(), None);
        assert!(!log.exists());
        assert_eq!(keep_output(&log, "done: 42\n").unwrap(), Some(log.clone()));
        assert_eq!(fs::read_to_string(&log).unwrap(), "done: 42\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn slow_but_right_gets_asked_for_speed() {
        let v = Verify {
            built: true,
            total: 10,
            passed: 10,
            micro: Some(Micro { original_ns: 1000.0, rust_ns: 4000.0, speedup: 0.25, clock_ns: 20.0 }),
            ..Verify::default()
        };
        let text = feedback(&v);
        assert!(
            text.contains("right but slow") && text.contains("All 10 cases match") && text.contains("4.0× slower"),
            "{text}"
        );
        let wrong = Verify { failed: 1, ..v };
        assert!(feedback(&wrong).contains("failed"));
    }

    #[test]
    fn feedback_never_shows_a_held_out_call() {
        let failure = |case: usize, value: &str| crate::state::Failure {
            case,
            call: format!("f({value}, \"secret-{value}\")"),
            expected: format!("{value}.25"),
            got: format!("{value}.5"),
        };
        let mut v = Verify {
            built: true,
            total: 600,
            held_out: 100,
            failed: 2,
            failures: vec![failure(7, "31"), failure(450, "8675309")],
            ..Verify::default()
        };
        backend::redact_held_out(&mut v, "f", 400);
        let text = feedback(&v);
        assert!(text.contains("`(held out) f(…)`") && text.contains("port the logic"), "{text}");
        assert!(!text.contains("8675309"), "{text}");
        assert!(text.contains("f(31, \"secret-31\")") && text.contains("31.25"), "{text}");
    }

    fn project(name: &str) -> (PathBuf, Port) {
        let root = std::env::temp_dir().join(format!("fa-pipeline-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let crate_dir = ".fast/ports/demo";
        fs::create_dir_all(root.join(crate_dir).join("src")).unwrap();
        fs::write(root.join(crate_dir).join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n")
            .unwrap();
        fs::write(root.join(crate_dir).join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        fs::write(root.join("app.py"), "def f():\n    pass\n").unwrap();
        let port = Port {
            id: "demo".into(),
            file: "app.py".into(),
            module: "app".into(),
            func: "f".into(),
            ext: "fa_demo".into(),
            crate_dir: crate_dir.into(),
            recorded: 1,
            calls_seen: 1,
            verify: None,
            enabled: false,
            lang: Lang::Python,
            owner: None,
            line: 1,
            sources: vec![],
        };
        (root, port)
    }

    #[test]
    fn enable_requires_the_crate_that_passed_verify() {
        let (root, mut port) = project("enable-hash");
        let hash = backend::source_hash(&root.join(&port.crate_dir)).unwrap();
        fs::write(root.join(&port.crate_dir).join("src/lib.rs"), "pub fn f() { panic!() }\n").unwrap();
        port.verify = Some(Verify { built: true, total: 1, passed: 1, source_hash: Some(hash), ..Verify::default() });
        let mut ctx = Ctx::open(&root).unwrap();
        ctx.state.ports.insert(port.id.clone(), port);
        ctx.save().unwrap();

        let err = enable(&root, Some("demo"), false).unwrap_err();
        assert!(err.to_string().contains("Rust changed since it passed verify"), "{err}");
        assert!(!Ctx::open(&root).unwrap().state.ports["demo"].enabled);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn live_build_guard_covers_missing_changed_and_legacy_verify() {
        let (root, mut port) = project("build-hash");
        let ctx = Ctx::open(&root).unwrap();
        assert!(crate_needs_verify(&ctx, &port).unwrap());

        port.verify = Some(Verify::default());
        assert!(!crate_needs_verify(&ctx, &port).unwrap(), "legacy verify without a hash keeps working");

        let hash = backend::source_hash(&root.join(&port.crate_dir)).unwrap();
        port.verify = Some(Verify { source_hash: Some(hash), ..Verify::default() });
        assert!(!crate_needs_verify(&ctx, &port).unwrap());
        fs::write(root.join(&port.crate_dir).join("Cargo.toml"), "not a valid manifest\n").unwrap();
        assert!(crate_needs_verify(&ctx, &port).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn snapshot_restores_crate_inputs_without_touching_run_artifacts() {
        let dir = std::env::temp_dir().join(format!("fa-agent-snapshot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("Cargo.toml"), "best manifest\n").unwrap();
        fs::write(dir.join("Cargo.lock"), "best lock\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "best lib\n").unwrap();
        fs::write(dir.join("src/nested/helper.rs"), "best helper\n").unwrap();
        for name in ["TASK.md", "recordings.jsonl", "agent.log"] {
            fs::write(dir.join(name), "before\n").unwrap();
        }
        let saved = snapshot(&dir).unwrap();

        fs::write(dir.join("Cargo.toml"), "later manifest\n").unwrap();
        fs::write(dir.join("Cargo.lock"), "later lock\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "later lib\n").unwrap();
        fs::write(dir.join("src/extra.rs"), "later extra\n").unwrap();
        fs::write(dir.join("build.rs"), "later build script\n").unwrap();
        fs::remove_file(dir.join("src/nested/helper.rs")).unwrap();
        for name in ["TASK.md", "recordings.jsonl", "agent.log"] {
            fs::write(dir.join(name), "later evidence\n").unwrap();
        }

        restore_snapshot(&dir, &saved).unwrap();
        assert_eq!(fs::read_to_string(dir.join("Cargo.toml")).unwrap(), "best manifest\n");
        assert_eq!(fs::read_to_string(dir.join("Cargo.lock")).unwrap(), "best lock\n");
        assert_eq!(fs::read_to_string(dir.join("src/lib.rs")).unwrap(), "best lib\n");
        assert_eq!(fs::read_to_string(dir.join("src/nested/helper.rs")).unwrap(), "best helper\n");
        assert!(!dir.join("src/extra.rs").exists());
        assert!(!dir.join("build.rs").exists());
        for name in ["TASK.md", "recordings.jsonl", "agent.log"] {
            assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), "later evidence\n");
        }
        let _ = fs::remove_dir_all(dir);
    }

    fn enabled_project(name: &str, text: &str) -> (PathBuf, String) {
        let root = std::env::temp_dir().join(format!("fa-disable-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("app.py"), text).unwrap();
        let port = Port {
            id: "demo".into(),
            file: "app.py".into(),
            module: "app".into(),
            func: "f".into(),
            ext: "fa_demo".into(),
            crate_dir: ".fast/ports/demo".into(),
            recorded: 1,
            calls_seen: 1,
            verify: None,
            enabled: true,
            lang: Lang::Python,
            owner: None,
            line: 1,
            sources: vec![],
        };
        let id = port.id.clone();
        let mut ctx = Ctx::open(&root).unwrap();
        ctx.state.ports.insert(port.id.clone(), port);
        ctx.save().unwrap();
        (root, id)
    }

    #[test]
    fn disable_rejects_damaged_blocks_without_changing_state() {
        let (begin, end) = backend::markers("#", "demo");
        for (name, text) in [("missing-end", format!("{begin}\nf = rust\n")), ("missing-begin", format!("{end}\n"))] {
            let (root, id) = enabled_project(name, &text);
            let err = disable(&root, Some(&id)).unwrap_err();
            assert!(err.to_string().contains("incomplete"), "{err}");
            assert_eq!(fs::read_to_string(root.join("app.py")).unwrap(), text);
            assert!(Ctx::open(&root).unwrap().state.ports[&id].enabled);
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_failed_verify_says_it_switched_the_port_off() {
        let (begin, end) = backend::markers("#", "demo");
        let original = "def f():\n    pass\n";
        let (root, id) = enabled_project("verify-off", &format!("{original}\n{begin}\nf = rust\n{end}\n"));
        let crate_dir = root.join(".fast/ports/demo");
        fs::create_dir_all(crate_dir.join("src")).unwrap();
        fs::write(crate_dir.join("Cargo.toml"), "not a valid manifest\n").unwrap();
        let mut ctx = Ctx::open(&root).unwrap();
        // any program will do: the build fails before the app's runtime is used
        ctx.state.runtime = Some("python".into());
        ctx.state.command = vec!["python".into(), "app.py".into()];
        ctx.save().unwrap();

        let (_, v) = verify(&root, Some(&id)).unwrap();
        assert!(!v.ok() && v.switched_off);
        assert_eq!(fs::read_to_string(root.join("app.py")).unwrap(), original);
        assert!(!Ctx::open(&root).unwrap().state.ports[&id].enabled);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn disable_removes_a_complete_block() {
        let (begin, end) = backend::markers("#", "demo");
        let original = "def f():\n    pass\n";
        let text = format!("{original}\n{begin}\nf = rust\n{end}\n");
        let (root, id) = enabled_project("complete", &text);
        disable(&root, Some(&id)).unwrap();
        assert_eq!(fs::read_to_string(root.join("app.py")).unwrap(), original);
        assert!(!Ctx::open(&root).unwrap().state.ports[&id].enabled);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clean_removes_target_cache() {
        let root = std::env::temp_dir().join(format!("fa-clean-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let fast_dir = root.join(".fast");
        let target_dir = fast_dir.join("target/release");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("artifact"), "bytes").unwrap();
        fs::write(fast_dir.join("state.json"), "{}").unwrap();

        assert!(target_dir.exists());
        clean(&root, false).unwrap();
        assert!(!target_dir.exists());
        assert!(fast_dir.exists());

        // Calling clean again when target is already gone is a harmless no-op
        clean(&root, false).unwrap();
        assert!(!target_dir.exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clean_all_disables_ports_and_removes_fast_dir() {
        let (begin, end) = backend::markers("#", "demo");
        let original = "def f():\n    pass\n";
        let text = format!("{original}\n{begin}\nf = rust\n{end}\n");
        let (root, _id) = enabled_project("clean-all", &text);
        let target_dir = root.join(".fast/target");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("dummy.o"), "dummy").unwrap();

        clean(&root, true).unwrap();
        assert_eq!(fs::read_to_string(root.join("app.py")).unwrap(), original);
        assert!(!root.join(".fast").exists());

        // Calling clean on a non-existent .fast folder is a harmless no-op
        clean(&root, true).unwrap();
        assert!(!root.join(".fast").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clean_all_resets_a_project_whose_state_cant_be_read() {
        let root = std::env::temp_dir().join(format!("fa-pipeline-clean-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".fast/ports")).unwrap();
        fs::write(root.join(".fast/state.json"), "{ \"version\": 1, ").unwrap();
        assert!(Ctx::open(&root).is_err());
        clean(&root, true).unwrap();
        assert!(!root.join(".fast").exists(), "the documented reset works");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clean_all_aborts_if_disable_fails_preserving_fast_dir() {
        let (begin, _end) = backend::markers("#", "demo");
        let text = format!("{begin}\nf = rust\n");
        let (root, id) = enabled_project("damaged-clean", &text);

        let res = clean(&root, true);
        assert!(res.is_err(), "clean --all must abort when disable fails");
        assert!(root.join(".fast").exists(), ".fast must not be deleted if disable fails");
        assert!(Ctx::open(&root).unwrap().state.ports[&id].enabled);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_candidate_hint_flags_io_bound_when_top_share_is_tiny() {
        assert!(no_candidate_hint(0.0).contains("I/O-bound"));
        assert!(no_candidate_hint(0.05).contains("I/O-bound"));
        assert!(!no_candidate_hint(0.40).contains("I/O-bound"));
    }

    #[test]
    fn no_holdout_warning_only_fires_under_five_calls_without_holdout() {
        assert!(no_holdout_warning(1, 0).is_some());
        assert!(no_holdout_warning(4, 0).is_some());
        assert!(no_holdout_warning(5, 0).is_none(), "5+ calls hold some out");
        assert!(no_holdout_warning(3, 1).is_none(), "a hold-out happened");
        assert!(no_holdout_warning(0, 0).is_none(), "nothing recorded");
    }
}
