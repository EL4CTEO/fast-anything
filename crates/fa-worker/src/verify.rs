//! Verify a committed candidate in a disposable checkout. A failed gate stops the clock.
use super::*;
use fa_core::{
    capture::{CaptureInfo, Case, case_stream},
    proof::Standing,
    protocol::{Pin, ProbeSpec, ReplayMode},
};
use fa_measure::{
    capture::{CaptureOptions, capture},
    run::{self, RunSpec},
    testcount::{self, TestCount},
};
use fa_proof::{
    compare::{self, Rules},
    session::Session,
    writes::WriteReference,
};
use fa_stats::Side;
use std::{fs, time::Duration};

mod aside;
mod carryover;
mod edit;
mod replay;
#[cfg(test)]
mod replay_recovery;

/// What a verification seeds its draws with when the project pins none. The replay behind `noise`
/// uses the same number for its intervals (see `fa_stats::DEFAULT_SEED`).
const SEED: u64 = fa_stats::DEFAULT_SEED;

/// A number nobody can know in advance, for drawing the order of the timed runs. The standard
/// library keys its hash maps from the system's random source; the clock and the process id are
/// mixed in so two sessions of one process differ too.
fn fresh_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    h.finish()
}

/// The longest one check may run. A build that passed in the scan has as long here.
pub fn check_limit(p: &Project) -> Duration {
    p.config.checks.timeout.map_or(Duration::from_secs(600), |t| t.duration())
}

/// Holds the peak memory of the baseline build, in bytes, for the checks that follow.
const BUILD_MEMORY: &str = "build-memory";

pub fn note_memory(state: &Path, peak: Option<u64>) -> Result<()> {
    if let Some(peak) = peak {
        std::fs::write(state.join(BUILD_MEMORY), peak.to_string())?;
    }
    Ok(())
}

/// Whether two builds like the one in the scan need more than the `free` memory.
fn crowded(state: &Path, free: Option<u64>) -> bool {
    let peak = std::fs::read_to_string(state.join(BUILD_MEMORY)).ok().and_then(|text| text.trim().parse::<u64>().ok());
    peak.zip(free).is_some_and(|(peak, free)| peak.saturating_mul(2) > free)
}

fn checks(p: &Project, tree: &Path) -> Result<(Vec<String>, Option<TestCount>)> {
    let c = &p.config.checks;
    let timeout = check_limit(p);
    let mut passed = Vec::new();
    let mut count = None;
    let commands = [
        ("build", c.build.as_ref(), false),
        ("lint", c.lint.as_ref(), false),
        ("typecheck", c.typecheck.as_ref(), false),
        ("test", c.test.as_ref(), true),
    ];
    for (name, cmd, tests) in commands.into_iter().chain(c.extra.iter().map(|x| (x.name.as_str(), Some(&x.run), false)))
    {
        if let Some(cmd) = cmd {
            Events.detail(name);
            let result = if tests {
                let (outcome, reported) = run::run_counted_tests(p, tree, cmd, timeout)?;
                count = reported;
                outcome
            } else {
                run::run_check(p, tree, cmd, timeout, None)?
            };
            ensure!(result.ok, "{name} failed. {}", result.summary);
            passed.push(name.to_owned());
        }
    }
    Ok((passed, count))
}

fn sample(p: &Project, w: &Workload, tree: &Path, folder: &Path, watch: bool) -> Result<run::Run> {
    measured_sample(p, w, tree, folder, watch, false, None)
}

fn measured_sample(
    p: &Project,
    w: &Workload,
    tree: &Path,
    folder: &Path,
    watch: bool,
    graphics: bool,
    temp: Option<PathBuf>,
) -> Result<run::Run> {
    let mut spec = RunSpec::new(tree, w, Hygiene::copy(), folder);
    spec.temp = temp;
    spec.monitor_gpu = graphics;
    spec.run_state = true;
    spec.save_outputs = true;
    if watch {
        spec.probe = Some(ProbeSpec { writes: true, seed: Some(SEED), ..Default::default() });
    }
    // A run that had to compile modules first is not one like the others, whatever side it is on.
    let result =
        if watch { run::run(p, &spec, &NoProgress)? } else { run::settled(p, &spec, run::COMPARED, &NoProgress)? };
    ensure!(!result.sample.timed_out, "workload timed out and was stopped");
    // The same words the profiler uses: the exit code, the end of the output and what to do first.
    if !result.ok {
        return Err(run::workload_failed(&result, w).into());
    }
    ensure!(result.problems.is_empty(), "incomplete observation. {}", result.problems.join(" "));
    ensure!(result.state.iter().all(|s| s.ok), "a state command failed");
    Ok(result)
}

#[derive(PartialEq, Eq)]
struct Observation<'a> {
    code: Option<i32>,
    stdout: Option<String>,
    outputs: Vec<(&'a str, &'a str)>,
    state: Vec<&'a str>,
}

fn fingerprint<'a>(w: &Workload, x: &'a run::Run) -> Result<Observation<'a>> {
    Ok(Observation {
        code: x.sample.exit_code,
        stdout: x.compared_stdout(w)?,
        outputs: x.outputs.iter().map(|o| (o.path.as_str(), o.hash.as_str())).collect(),
        state: x.state.iter().map(|s| s.hash.as_str()).collect(),
    })
}

/// Collect a reference on an isolated checkout. The build, reference run and
/// warmup are outside the measured population. Do not retain program output.
pub(super) fn measure_resources(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let runs = r.runs.unwrap_or(5);
    ensure!((3..=100).contains(&runs), "expected 3–100 runs");
    let root = r.state.join("resources");
    if let Some(cmd) = &p.config.checks.build {
        Events.step("Building the workload");
        let timeout = p.config.checks.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
        let built = run::run_check(p, &r.base, cmd, timeout, None)?;
        ensure!(built.ok, "build failed. {}", built.summary);
    }
    Events.step("Establishing reference output");
    let reference = sample(p, w, &r.base, &root.join("reference"), false)?;
    let expected = fingerprint(w, &reference)?;
    ensure!(
        expected.stdout.as_ref().is_some_and(|s| *s != fa_sys::fs::hash_bytes(b""))
            || !reference.outputs.is_empty()
            || !reference.state.is_empty(),
        "print a deterministic result or declare output files or state in fast.toml"
    );
    ensure!(w.outputs.is_empty() || !reference.outputs.is_empty(), "declared output files are missing");
    for _ in 0..w.warmup {
        run::warm(p, &r.base, w, Hygiene::copy())?;
    }
    let mut readings = resources::Resources::default();
    let mut direct_gpu = resources::DirectGpu::default();
    let mut samples = Vec::new();
    let mut load = Vec::new();
    for i in 1..=runs {
        Events.step(&format!("Measuring resources {i} / {runs}"));
        let x = measured_sample(p, w, &r.base, &root.join(format!("run-{i}")), false, true, None)?;
        ensure!(
            expected == fingerprint(w, &x)?,
            "the workload result changed between runs. Use repeatable inputs and outputs"
        );
        readings.observe(0, &x);
        direct_gpu.observe(x.processes, x.gpu);
        samples.push(x.sample.wall_s);
        load.push(x.load);
    }
    let mut report = json!({
        "runs":runs, "seconds":fa_stats::median(&samples),"samples":samples,
        "metrics":readings.readings(), "outputChecked":true,
        "scope":{
            "memory":if cfg!(windows){"peak committed memory across the Windows process job"}else{"largest individual peak RSS from wait4, omitted when descendants are observed"},
            "resident":if cfg!(windows){Some("peak working set of the direct process only, excluding descendants")}else{None},
            "cpu":if cfg!(windows){"process job CPU time"}else{"CPU time reported by wait4"},
            "gpu":"sampled engine time and dedicated memory for the direct process, omitted when child processes are observed",
            "io":if cfg!(windows) {Some("Windows I/O includes files, pipes, devices and network traffic across the process job.")} else if cfg!(target_os="linux"){Some("Linux I/O is block traffic charged to the process and descendants it waited for.")}else{None}
        }
    });
    // `noise` replays sessions from these, and a verification knows the load of every run.
    if let Some(load) = load.into_iter().collect::<Option<Vec<f64>>>() {
        report["load"] = json!(load);
    }
    if let Some(direct) = direct_gpu.readings() {
        report["directGpu"] = direct;
    }
    Ok(report)
}

fn writes(p: &Project, w: &Workload, r: &Request, root: &Path, expected: &Observation<'_>) -> Result<usize> {
    Events.step("Comparing observed writes");
    let read = |tree: &Path, name: &str, dir: &str| -> Result<Vec<_>> {
        let x = or_changed(r, tree, sample(p, w, tree, &root.join(dir), true))?;
        ensure!(
            !x.reports.is_empty() && x.reports.iter().all(|s| s.writes_dropped == 0),
            "missing or partial write trace"
        );
        if &fingerprint(w, &x)? != expected {
            if tree == r.candidate {
                // A differing uninstrumented trial is a real mismatch. Otherwise
                // the instrumentation itself may have altered the workload.
                let plain = sample(p, w, tree, &root.join(format!("{dir}-check")), false)?;
                ensure!(
                    &fingerprint(w, &plain)? == expected,
                    "candidate output, state or exit status differs from original"
                );
            }
            bail!(
                "inconclusive replay. Output or state changed during the {name} write trace. Check for variable output."
            );
        }
        Ok(x.reports.into_iter().flat_map(|s| s.writes).collect())
    };
    // Each trace runs in its own checkout, so both are taken at once. Two copies of a workload can
    // get in each other's way outside their trees, so a failure or a difference found this way is
    // never the answer: both traces are then taken again, one after the other.
    let both = std::thread::scope(|scope| {
        let after = scope.spawn(|| read(&r.candidate, "after", "after-together"));
        (read(&r.base, "before", "before-together"), after.join())
    });
    let (a, b) = match both {
        (Ok(a), Ok(Ok(b))) if WriteReference::new(&[&a]).compare(&b).same => (a, b),
        _ => (read(&r.base, "before", "before")?, read(&r.candidate, "after", "after")?),
    };
    let delta = WriteReference::new(&[&a]).compare(&b);
    ensure!(delta.same, "outside writes differ ({} original, {} candidate)", a.len(), b.len());
    Ok(a.len())
}

/// A regression test compares complete programs. Let the app interpret
/// the same measured interval as a maximum slowdown instead of a minimum gain.
pub(super) fn guard(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    ensure!(r.target.is_none() && r.additional.is_empty(), "guard does not replay individual functions");
    let state = r.state.canonicalize()?;
    for tree in [&r.base, &r.candidate] {
        ensure!(
            tree.parent() == Some(&r.state)
                && tree.canonicalize()?.parent() == Some(&state)
                && !tree.is_symlink()
                && tree.join(".git").is_dir()
                && !tree.join(".git").is_symlink(),
            "expected independent private checkouts"
        );
    }
    ensure!(r.base.canonicalize()? != r.candidate.canonicalize()?, "guard needs two distinct checkouts");
    if let Some(dir) = &w.cwd {
        let dir = fa_core::norm_path(dir.trim());
        ensure!(
            dir.is_empty()
                || dir == "."
                || (relative_path(&dir)
                    && !dir.contains(':')
                    && !dir.split('/').any(|p| p.eq_ignore_ascii_case(".git"))),
            "expected a relative guard workload cwd inside the checkout"
        );
    }
    ensure!(
        w.kind != fa_core::config::WorkloadKind::Server || w.drive.is_some(),
        "guard cannot measure a fixed server duration. Use a drive command or --scenario"
    );
    ensure!(w.warmup <= 100, "guard accepts at most 100 warmup runs");
    for limit in [w.timeout, p.config.checks.timeout].into_iter().flatten() {
        ensure!(limit.0 > 0.0 && limit.0 <= 3600.0, "guard timeout must be positive and at most one hour");
    }
    let mut budgets = p.config.budgets.iter().filter(|b| b.workload == w.name);
    let budget = budgets.next();
    ensure!(budgets.next().is_none(), "choose one budget per workload");
    ensure!(
        budget.is_none_or(|b| b.max_memory.is_none() && b.max_time.is_none()),
        "guard supports max_regression only. Absolute time and memory budgets cannot be enforced"
    );
    let mut result = match run(p, w, r) {
        Ok(value) => value,
        Err(e) if e.to_string().starts_with("incomplete observation.") => {
            json!({"status":"inconclusive","reason":e.to_string()})
        }
        Err(e) => return Err(e),
    };
    result["workload"] = json!(w.name);
    result["command"] = json!(w.run.display());
    result["maxRegression"] = json!(budget.and_then(|b| b.max_regression));
    Ok(result)
}

fn different(r: &Request, side: &str) -> Result<Value> {
    let reason = format!("{side} output, state or exit status differs from original");
    if r.op == "guard" {
        return Ok(json!({"status":"mismatch","reason":reason}));
    }
    bail!(reason)
}

/// The original ran to its end with this command. When the candidate does not, that is a change of the edit.
fn or_changed<T>(r: &Request, tree: &Path, run: Result<T>) -> Result<T> {
    run.map_err(|error| match error.downcast_ref::<fa_core::Fault>() {
        Some(fault)
            if tree == r.candidate && fault.code == "workload-failed" && fault.message.contains("exit code") =>
        {
            anyhow::anyhow!("candidate exit status differs from original: {}", fault.message)
        }
        _ => error,
    })
}

fn unstable_reference() -> Value {
    json!({
        "status": "inconclusive",
        "reason": "Baseline output, state or exit status varied between runs. Use a deterministic workload."
    })
}

// A set of source files is an explicit whole-command scope. Never turn
// a group of selected functions into a weaker file-only comparison.
fn valid_group(r: &Request, whole: bool) -> bool {
    if r.additional.is_empty() {
        return true;
    }
    if r.additional.len() > 7 {
        return false;
    }
    let file = |s: &SymbolRef| s.name == "[workload]" && s.line == 1;
    if whole {
        r.whole
            && r.op == "verify"
            && r.runtime_target.is_none()
            && r.target.as_ref().is_some_and(file)
            && r.additional.iter().all(|a| file(&a.focus) && a.runtime.is_none())
    } else {
        !r.whole && !r.target.as_ref().is_some_and(file) && !r.additional.iter().any(|a| file(&a.focus))
    }
}

// A time estimate caps automatic rounds, including a possible extension. It
// must not turn them into a fixed-count trial or disable early stopping.
fn timing_rounds(r: &Request, cfg: &fa_core::config::ProofConfig) -> Result<(u32, u32)> {
    let runs = r.runs.unwrap_or(cfg.runs);
    ensure!((3..=100).contains(&runs), "expected 3–100 runs");
    if r.runs.is_some() {
        return Ok((runs, runs));
    }
    let limit = cfg.max_runs.clamp(runs, 100).min(r.run_limit.unwrap_or(100).clamp(3, 100));
    Ok((runs.min(limit), limit))
}

pub(super) fn run(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    ensure!(
        r.candidate.starts_with(&r.state) && r.candidate.join(".git").exists() && r.base != r.candidate,
        "invalid trial"
    );
    let whole = p.langs.is_empty();
    ensure!(valid_group(r, whole), "additional functions need a same-language replay trial");
    let mut scope = Vec::new();
    if r.op != "guard" {
        // Without a function to replay, the edit is the whole difference between the two copies.
        ensure!(whole || r.target.is_some(), "missing target");
        if let Some(target) = &r.target {
            scope.push((target, r.runtime_target.as_ref().unwrap_or(target)));
        }
    }
    for extra in &r.additional {
        scope.push((&extra.focus, extra.runtime.as_ref().unwrap_or(&extra.focus)));
    }
    let mut sources = std::collections::BTreeSet::new();
    for (source, live) in &scope {
        ensure!(sources.insert(source.id()), "duplicate source in trial");
        ensure!(
            relative_path(&source.file)
                && r.base.join(&source.file).canonicalize()?.starts_with(r.base.canonicalize()?)
                && r.candidate.join(&source.file).canonicalize()?.starts_with(r.candidate.canonicalize()?),
            "invalid source path"
        );
        if live.file != source.file {
            ensure!(
                relative_path(&live.file)
                    && Language::from_path(&live.file) == Some(Language::JavaScript)
                    && Language::from_path(&source.file) == Some(Language::TypeScript),
                "invalid emitted target"
            );
        }
    }
    if let Some(hit) = fa_proof::scope::tamper(&r.diff).first() {
        bail!("instrumentation access in {} line {}", hit.file, hit.line)
    }
    let unchanged = edit::check(r, whole, &scope, &sources)?;
    let cfg = &p.config.proof;
    // The interval is always worked out from the same seed: the same runs give the same verdict.
    let seed = cfg.seed.unwrap_or(SEED);
    // The order of the runs is another matter. A count of rounds won is only a test when nobody,
    // the machine included, could know the order beforehand, so each session draws its own. A
    // project that pins proof.seed gets a repeatable order and gives up the proof by rounds.
    let (order_seed, drawn) = cfg.seed.map_or_else(|| (fresh_seed(), true), |fixed| (fixed, false));
    let (runs, limit) = timing_rounds(r, cfg)?;
    let gain = if r.op == "guard" { 0.0 } else { r.gain.unwrap_or(cfg.min_gain.0) };
    let budget = p.config.budgets.iter().find(|b| r.op == "guard" && b.workload == w.name);
    let slowdown = r.slowdown.or(budget.and_then(|b| b.max_regression).map(|limit| limit.0)).unwrap_or(0.05);
    ensure!(slowdown.is_finite() && slowdown >= 0.0, "expected a nonnegative slowdown limit");
    ensure!((0.0..1.0).contains(&gain), "expected a gain below 100%");
    let root = r.state.join("checks").join(fa_core::now_ms().to_string());
    // The two checkouts are independent, so their checks run side by side. A failure there may only
    // come from sharing the machine (a fixed port, a lock file, memory): it counts once it fails
    // again on its own, in the old order. Two builds that do not fit in memory together take turns.
    // Validate the candidate before either checkout starts building in parallel.
    portable::check_trial_cargo(&r.candidate, p.config.checks.build.as_ref(), w)?;
    Events.step("Baseline checks");
    let candidate_checks = || {
        Events.step("Candidate checks");
        checks(p, &r.candidate)
    };
    let (original, candidate) = if crowded(&r.state, fa_sys::memory::free()) {
        (checks(p, &r.base), Ok(candidate_checks()))
    } else {
        std::thread::scope(|scope| {
            let other = scope.spawn(candidate_checks);
            (checks(p, &r.base), other.join())
        })
    };
    let (_, original_tests) = match original {
        Ok(done) => done,
        Err(_) => {
            Events.step("Baseline checks");
            match checks(p, &r.base) {
                Ok(done) => done,
                // It says nothing about the edit: the project as it was does not pass here either.
                Err(e) if r.op == "verify" => {
                    bail!("unstable or unavailable original: without the edit, {e}")
                }
                Err(e) => return Err(e),
            }
        }
    };
    let (checks, candidate_tests) = match candidate {
        Ok(Ok(done)) => done,
        _ => {
            Events.step("Candidate checks");
            match checks(p, &r.candidate) {
                Ok(done) => done,
                // The same command has just passed on the original. A failure here is a change in
                // behavior, not a comparison that could not run. The output stays out of the reason.
                Err(e) if r.op == "guard" && e.to_string().starts_with("test failed.") => {
                    return Ok(json!({
                        "status": "mismatch",
                        "reason": "The test command passes on the original revision and fails on the candidate."
                    }));
                }
                Err(e) => return Err(e),
            }
        }
    };
    let counts = original_tests.map(|before| {
        json!({"runner":before.runner, "before":before.passed,
        "after":candidate_tests.filter(|after|after.runner==before.runner).map(|after|after.passed)})
    });
    if let Some(reason) = testcount::shortfall(original_tests, candidate_tests) {
        let comparable = original_tests.zip(candidate_tests).is_some_and(|(a, b)| a.runner == b.runner);
        let status = if !comparable {
            "inconclusive"
        } else if r.op == "guard" {
            "mismatch"
        } else {
            "rejected"
        };
        return Ok(json!({"status":status,"reason":reason,"checks":checks,"testCounts":counts}));
    }
    if r.op == "guard"
        && let Some(dir) = &w.cwd
    {
        // A build may have just created this folder. Resolve it in both copies
        // before any reset can enter a linked dependency or an outside path.
        let dir = fa_core::norm_path(dir.trim());
        for tree in [&r.base, &r.candidate] {
            ensure!(
                tree.join(&dir).canonicalize()?.starts_with(tree.canonicalize()?),
                "guard workload cwd escapes its checkout"
            );
        }
    }
    Events.step("Establishing clean output");
    let mut aside = aside::Aside::new(r);
    let reference = aside.reference(|temp| {
        let name = if temp.is_some() { "reference" } else { "reference-plain" };
        measured_sample(p, w, &r.base, &root.join(name), false, false, temp)
    })?;
    let expected = fingerprint(w, &reference)?;
    let stdout_mode = match &expected.stdout {
        None => "ignored",
        Some(digest) if digest == &fa_sys::fs::hash_bytes(b"") => "empty",
        Some(_) if !w.ignore_lines.is_empty() => "filtered",
        Some(_) => "exact",
    };
    let observed = json!({"stdout": stdout_mode, "files": expected.outputs.len(), "state": expected.state.len()});
    let (replay, writes) = if whole {
        Events.step("Whole-workload comparison · no call replay");
        (None, None)
    } else {
        for (source, live) in &scope {
            if live.file == source.file {
                continue;
            }
            for tree in [&r.base, &r.candidate] {
                let file = tree.join(&live.file);
                ensure!(
                    file.is_file() && file.canonicalize()?.starts_with(tree.canonicalize()?),
                    "missing compiled module {}. Inspect the build step",
                    live.file
                );
            }
            ensure!(
                fa_sys::fs::hash_file(&r.base.join(&live.file))?
                    != fa_sys::fs::hash_file(&r.candidate.join(&live.file))?,
                "the compiled module {} is unchanged. Check that the build uses the edited source",
                live.file
            );
        }
        let evidence = replay::scope(p, w, r, &scope, &expected, seed)?;
        if evidence["capture"]["tests"] == "failed" {
            return Ok(json!({
                "status":"inconclusive","level":"replay",
                "reason":"Tests did not complete successfully under the recorder. Check the test command and retry.",
                "replay":evidence,"checks":checks,"testCounts":counts,"observed":observed
            }));
        }
        (Some(evidence), Some(writes(p, w, r, &root, &expected)?))
    };
    if whole {
        let stdout = matches!(stdout_mode, "exact" | "filtered");
        ensure!(
            stdout || !reference.outputs.is_empty() || !reference.state.is_empty(),
            "insufficient whole-workload evidence. Print a deterministic result or declare outputs or state in fast.toml"
        );
        ensure!(w.outputs.is_empty() || !reference.outputs.is_empty(), "declared output files are missing");
        let probe = measured_sample(p, w, &r.candidate, &root.join("candidate-check"), false, false, aside.temp(true));
        let probe = match or_changed(r, &r.candidate, probe) {
            Err(error) if r.op == "guard" && error.to_string().starts_with("candidate exit status") => {
                return Ok(json!({"status":"mismatch","reason":error.to_string()}));
            }
            probe => probe?,
        };
        aside.note(true, &probe);
        if expected != fingerprint(w, &probe)? {
            // Repeat only on disagreement. Variable baseline observations
            // are insufficient evidence of a behavior change in the revision.
            let folder = root.join("reference-check");
            let retry = measured_sample(p, w, &r.base, &folder, false, false, aside.temp(false))?;
            if expected != fingerprint(w, &retry)? {
                return Ok(unstable_reference());
            }
            return different(r, "candidate");
        }
    }
    // Checks, replay and observable output still matter for a documentation-only edit.
    // An explicit timing request gets every round, but a timing lottery can never keep it.
    if unchanged && r.runs.is_none() && cfg.early_stop {
        let mut result = json!({
            "status":"inconclusive", "level":if whole {"workload"} else {"replay"},
            "reason":edit::NO_CHANGE, "checks":checks, "writes":writes, "replay":replay, "observed":observed
        });
        if let Some(counts) = counts {
            result["testCounts"] = counts;
        }
        return Ok(result);
    }
    for i in 0..w.warmup {
        for (side, tree) in [("baseline", &r.base), ("candidate", &r.candidate)] {
            if r.op == "guard" {
                let warm = sample(p, w, tree, &root.join(format!("warm-{i}-{side}")), false)?;
                if expected != fingerprint(w, &warm)? {
                    if side == "baseline" {
                        return Ok(unstable_reference());
                    }
                    return different(r, side);
                }
            } else {
                let folder = root.join(format!("warm-{i}-{side}"));
                let mut spec = RunSpec::new(tree, w, Hygiene::copy(), &folder);
                spec.temp = aside.temp(side == "candidate");
                aside.note(side == "candidate", &run::run(p, &spec, &NoProgress)?);
            }
        }
    }
    let mut times: [Vec<f64>; 3] = Default::default();
    // Per-side samples lose the order needed to check the next original run.
    let mut history = Vec::new();
    // The share of the machine other programs used during each run, where the system says.
    let mut load: [Vec<f64>; 3] = Default::default();
    let mut costs = resources::Resources::default();
    let mut memory: [Vec<u64>; 3] = Default::default();
    let mut bytecode = None;
    // A caller that names a run count gets exactly that many. Otherwise a close or promising first
    // reading is extended once, up to proof.max_runs, and judged again on all the runs with the
    // same rules.
    let mut target = runs;
    let mut extended_from = None;
    // Without a fixed run count, the first pass may end as soon as the rounds taken settle the
    // verdict by an exact test. Resource goals judge other readings and always take every round.
    let may_stop_early = drawn && cfg.early_stop && r.runs.is_none() && r.op != "guard" && !r.goal.resource();
    let mut early: Option<(usize, f64)> = None;
    // Whether the rounds the candidate won, not the interval, are what proves the gain.
    let mut by_rounds = false;
    let (d, ratio, ok, measured) = 'timing: loop {
        let done = times[0].len();
        let pass_seed = if done == 0 { order_seed } else { order_seed ^ fa_stats::EXTENSION_SALT };
        let remaining = target - u32::try_from(done)?;
        // Every round in a drawn order of its own: the reason a count of rounds won is a test.
        let order = fa_stats::interleave_shuffled(remaining, pass_seed);
        for (i, side) in order.iter().enumerate() {
            let (ix, tree) = match side {
                Side::Base => (0, &r.base),
                Side::Candidate => (1, &r.candidate),
                Side::Control => (2, &r.base),
            };
            let n = 3 * done + i;
            Events.step(&format!("Benchmark {} / {}   ·   {side:?}", n + 1, 3 * target));
            let graphics = r.graphics || r.goal.graphics();
            let folder = root.join(format!("run-{n}"));
            let x = measured_sample(p, w, tree, &folder, false, graphics, aside.temp(ix == 1));
            let x = or_changed(r, tree, x)?;
            aside.note(ix == 1, &x);
            ensure!(
                *bytecode.get_or_insert(x.bytecode) == x.bytecode,
                "incomplete observation. Python could keep its byte code in some runs and not in others"
            );
            if expected != fingerprint(w, &x)? {
                // The original differs from itself: that says nothing about the edit.
                if ix != 1 {
                    return Ok(unstable_reference());
                }
                return different(r, &format!("{side:?}"));
            }
            times[ix].push(x.sample.wall_s);
            history.push((ix == 1, x.sample.wall_s));
            load[ix].extend(x.load);
            costs.observe(ix, &x);
            if let Some(peak) = x.sample.peak_rss_bytes {
                memory[ix].push(peak);
            }
            let rounds = times[0].len();
            if may_stop_early
                && done == 0
                && i % 3 == 2
                && rounds < target as usize
                // A machine with a rhythm can make an unchanged program look faster.
                && fa_stats::varied_slots(&order[..=i])
                && let Some(settled) = fa_stats::decisive(&times[0], &times[1], &times[2], gain, seed)
                && let (ratio, ok) = fa_stats::memory_decide(&memory[0], &memory[1], cfg.max_memory_growth.0)
                && let measured = memory[0].len() == rounds && memory[1].len() == rounds && ratio.is_finite()
                // A win still has to fit the memory budget on the rounds taken; a loss needs nothing more.
                && (settled.decision.standing == Standing::Slower || (measured && ok))
            {
                Events.step(&format!("Benchmark settled after {rounds} of {target} runs per side"));
                early = Some((rounds, settled.chance));
                break 'timing (settled.decision, ratio, ok, measured);
            }
        }
        let look = fa_stats::look(&times[0], &times[1], &times[2], Some(&load), gain, seed);
        let look = if drawn { look } else { look.interval_only() };
        let d = look.decision;
        // Keep the existing per-process Unix growth check for speed trials,
        // even when we cannot attribute memory savings to the whole workload.
        let (ratio, ok) = fa_stats::memory_decide(&memory[0], &memory[1], cfg.max_memory_growth.0);
        let measured = memory[0].len() == times[0].len() && memory[1].len() == times[1].len() && ratio.is_finite();
        let more = if r.op == "guard" {
            // The question is whether the slowdown is past its limit. More runs help as long as neither
            // answer is proven, on whichever side the median lies.
            !fa_stats::slowdown_settled([&times[0], &times[1], &times[2]], Some(&load), slowdown, drawn, seed)
        } else {
            !r.goal.resource() && measured && ok && look.worth_extending(gain)
        };
        if target >= limit || !more {
            // A resource goal and a guard read the interval only.
            by_rounds = look.by_rounds && !r.goal.resource() && r.op != "guard";
            break (d, ratio, ok, measured);
        }
        Events.step(&format!("Benchmark is close after {target} runs per side. Extending to {limit}"));
        extended_from = Some(target);
        target = limit;
    };
    let rounds_won = (!r.goal.resource() && r.op != "guard")
        .then(|| fa_stats::paired(&times[0], &times[1], &times[2], Some(&load), gain))
        .flatten();
    let rounds = times[0].len();
    let [base, trial, control] = times;
    let (status, reason) = if r.op == "guard" {
        ("measured", "whole-workload timing complete")
    } else if !measured {
        ("inconclusive", "The peak memory could not be read in every run.")
    } else if !ok
        && fa_stats::memory_unsettled(
            &[memory[0].as_slice(), &memory[2]].concat(),
            &memory[1],
            cfg.max_memory_growth.0,
            seed,
        )
    {
        ("inconclusive", "Peak memory varies too much between runs to tell whether it grew.")
    } else if !ok {
        ("rejected", "It needs more memory than before, beyond what is allowed.")
    } else if unchanged {
        ("inconclusive", edit::NO_CHANGE)
    } else if r.goal.resource() {
        costs.verdict(r.goal, &d, slowdown, gain, seed)
    } else if d.judged && d.standing == Standing::Faster {
        ("keep", "The gain is larger than the noise and the smallest gain that counts.")
    } else if by_rounds {
        ("keep", "The new version won enough rounds against the original, by more than the smallest gain that counts.")
    } else if d.standing == Standing::Slower {
        ("rejected", "The new version took longer in these runs.")
    } else {
        ("inconclusive", "The difference is within the noise of this computer, or under the smallest gain that counts.")
    };
    // A win still has to leave the same things beside its result: standard error, files for the
    // next run, work that goes on after the command has ended.
    let objection = if status == "keep" {
        aside.objection(r, w, fa_stats::median(&base) - fa_stats::median(&trial))?
    } else {
        None
    };
    let (status, reason) = objection.as_ref().map_or((status, reason), |(status, why)| (*status, why.as_str()));
    let ratio = (measured && costs.comparable_memory()).then_some(ratio);
    let mut result = json!({"status":status,"level":if whole{"workload"}else{"replay"},"reason":reason,"checks":checks,"writes":writes,"replay":replay,"observed":observed,
     "timing":{"goal":r.goal,"resources":costs.comparison(gain,seed),"speedup":d.speedup,"low":d.ci_low,"high":d.ci_high,"noise":d.noise,"memoryRatio":ratio,"minGain":gain,
     "before":fa_stats::median(&base),"after":fa_stats::median(&trial),"samples":{"base":base,"trial":trial,"control":control}}});
    if status == "keep"
        && let Some(warning) = replay.as_ref().and_then(replay::coverage_warning)
    {
        result["reason"] = json!(format!("{}. {warning}", reason.trim_end_matches('.')));
    }
    if let Some(counts) = counts {
        result["testCounts"] = counts;
    }
    if r.goal.resource() {
        result["timing"]["maxSlowdown"] = json!(slowdown);
        result["timing"]["schedule"] = json!({
            "order": if drawn { "drawn" } else { "fixed" },
            "orderSeed": format!("{order_seed:016x}"),
        });
    }
    if let Some(first) = extended_from {
        result["timing"]["extendedFrom"] = json!(first);
    }
    if drawn
        && status == "keep"
        && !r.goal.resource()
        && r.op != "guard"
        && let Some(window) = carryover::slower_after_candidate(&history)
    {
        result["timing"]["slowerAfterTrial"] = json!(window);
    }
    if r.op == "guard" {
        // The rounds may only be counted in an order nobody could know.
        result["timing"]["drawn"] = json!(drawn);
        if load.iter().all(|side| side.len() == rounds) {
            result["timing"]["load"] = json!({"base":load[0],"trial":load[1],"control":load[2]});
        }
    }
    if let Some(p) = rounds_won {
        // "proves" only when the rounds are what kept the change: a memory limit can still reject it.
        result["timing"]["paired"] = json!({"rounds":p.rounds,"wins":p.wins,"chance":p.chance,"level":fa_stats::PAIRED_LEVEL,
            "low":p.low,"high":p.high,"proves":by_rounds && status == "keep","order":if drawn {"drawn"} else {"fixed"},"orderSeed":format!("{order_seed:016x}")});
        // Only where the times were read at the same load: what the count was made from.
        if p.slope > 0.0 {
            let [base, trial, control] = load;
            result["timing"]["paired"]["load"] =
                json!({"slope":p.slope,"agrees":p.agrees,"base":base,"trial":trial,"control":control});
        }
    }
    if let Some((rounds, chance)) = early {
        result["timing"]["settled"] =
            json!({"after":rounds,"planned":target,"test":"exact-permutation","chance":chance});
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deadline_only_limits_automatic_rounds() {
        let cfg = fa_core::config::ProofConfig { runs: 7, max_runs: 21, ..Default::default() };
        let mut r = Request::default();
        assert_eq!(timing_rounds(&r, &cfg).unwrap(), (7, 21));
        for (limit, expected) in [(0, (3, 3)), (4, (4, 4)), (12, (7, 12)), (100, (7, 21))] {
            r.run_limit = Some(limit);
            assert_eq!(timing_rounds(&r, &cfg).unwrap(), expected);
        }
        r.run_limit = Some(3);
        r.runs = Some(13);
        assert_eq!(timing_rounds(&r, &cfg).unwrap(), (13, 13));
        r.runs = Some(101);
        assert!(timing_rounds(&r, &cfg).is_err());
    }

    #[test]
    fn a_file_group_needs_explicit_whole_scope_and_cannot_mix_in_a_replay_target() {
        let file = |path: &str| SymbolRef { file: path.into(), name: "[workload]".into(), line: 1 };
        let mut r = Request {
            op: "verify".into(),
            target: Some(file("src/input.rs")),
            additional: vec![crate::ExtraTarget { focus: file("src/lexer.rs"), runtime: None }],
            ..Default::default()
        };
        assert!(!valid_group(&r, true));
        assert!(!valid_group(&r, false));
        r.whole = true;
        assert!(valid_group(&r, true));
        assert!(!valid_group(&r, false));
        r.additional[0].runtime = Some(file("src/custom.rs"));
        assert!(!valid_group(&r, true));
        r.additional[0].runtime = None;
        r.additional[0].focus.name = "lex".into();
        assert!(!valid_group(&r, true));
        r.target.as_mut().unwrap().name = "read".into();
        assert!(!valid_group(&r, true));
        r.whole = false;
        assert!(valid_group(&r, false));
    }

    #[test]
    fn decimal_percentages_survive_the_app_boundary() {
        // JSON.stringify({ gain: 1.1 / 100, slowdown: 2.2 / 100 }).
        // The app binds both proofs to the exact requested limits.
        let r: Request =
            serde_json::from_str(r#"{"gain":0.011000000000000001,"slowdown":0.022000000000000002}"#).unwrap();
        assert_eq!(r.gain, Some(1.1 / 100.0));
        assert_eq!(r.slowdown, Some(2.2 / 100.0));
    }

    #[test]
    fn builds_that_do_not_fit_together_take_turns() {
        let state = tempfile::tempdir().unwrap();
        // Nothing is known about the build, or about the machine.
        assert!(!crowded(state.path(), Some(1)));
        note_memory(state.path(), None).unwrap();
        assert!(!crowded(state.path(), Some(1)));
        note_memory(state.path(), Some(5 << 30)).unwrap();
        assert!(!crowded(state.path(), None));
        assert!(crowded(state.path(), Some(9 << 30)) && !crowded(state.path(), Some(10 << 30)));
    }

    fn reading(speedup: f64, low: f64, noise: f64, standing: Standing, judged: bool) -> fa_stats::Look {
        let decision = fa_stats::Decision {
            speedup,
            ci_low: low,
            ci_high: speedup + 0.1,
            noise,
            standing,
            more_runs_may_decide: true,
            judged,
            ignored_runs: 0,
        };
        fa_stats::Look { decision, paired: None, standing, by_rounds: false }
    }
    fn close_call(look: &fa_stats::Look, gain: f64) -> bool {
        look.worth_extending(gain)
    }
    #[test]
    fn only_a_median_past_the_bar_with_an_interval_short_of_it_is_extended() {
        // 7.4% noise and a 3% gain: the bar is the noise, 1.074
        assert!(close_call(&reading(1.12, 1.06, 0.074, Standing::Same, true), 0.03));
        // the gain is the higher bar here: 1 / (1 - 0.2) = 1.25
        assert!(!close_call(&reading(1.12, 1.06, 0.074, Standing::Same, true), 0.2));
        assert!(close_call(&reading(1.3, 1.1, 0.074, Standing::Same, true), 0.2));
        // inside the noise, leaning slower, already decided or never judged: nothing to gain
        assert!(!close_call(&reading(1.05, 0.98, 0.074, Standing::Same, true), 0.03));
        assert!(!close_call(&reading(0.8, 0.7, 0.074, Standing::Same, true), 0.03));
        assert!(!close_call(&reading(1.5, 1.4, 0.074, Standing::Faster, true), 0.03));
        assert!(!close_call(&reading(0.5, 0.4, 0.074, Standing::Slower, true), 0.03));
        assert!(!close_call(&reading(1.5, 0.0, 0.0, Standing::Same, false), 0.03));
    }
}
