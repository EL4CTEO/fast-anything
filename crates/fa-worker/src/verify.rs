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

const SEED: u64 = 831_557;

fn checks(p: &Project, tree: &Path, build: &[String]) -> Result<(Vec<String>, Option<TestCount>)> {
    let c = &p.config.checks;
    let timeout = c.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
    let native = (!build.is_empty()).then(|| Cmd::Argv(build.to_vec()));
    let mut passed = Vec::new();
    let mut count = None;
    let commands = [
        ("target build", native.as_ref(), false),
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

fn session(
    p: &Project,
    r: &Request,
    tree: &Path,
    target: &SymbolRef,
    seed: u64,
    build_flags: &std::collections::BTreeMap<String, bool>,
) -> Result<(Session, u32)> {
    let language = Language::from_path(&target.file).context("unsupported runtime")?;
    let mut launch = p.harness(language, tree)?.context("missing replay adapter")?;
    if language != Language::Python {
        launch.env.push(("FAST_HARNESS_BUILD_FLAGS".into(), serde_json::to_string(build_flags)?));
    }
    if language != Language::Python && !r.js_imports.is_empty() {
        let mut flags = Vec::new();
        for loader in &r.js_imports {
            let option = match loader.as_str() {
                "tsx" | "tsx/esm" => "--import",
                "tsx/cjs" | "ts-node/register" | "tsconfig-paths/register" => "--require",
                "ts-node/esm" => "--loader",
                _ => bail!("unsupported Node replay loader {loader}"),
            };
            flags.extend([option.to_owned(), loader.clone()]);
        }
        if r.js_imports.iter().any(|loader| loader.starts_with("tsx")) {
            // Replaying both trees must exercise their current code.
            launch.env.push(("TSX_DISABLE_CACHE".into(), "1".into()));
        }
        flags.extend(launch.args);
        launch.args = flags;
        if let Some(file) = &r.js_config {
            let config = tree.join(file);
            ensure!(
                config.is_file() && config.canonicalize()?.starts_with(tree.canonicalize()?),
                "missing TypeScript project config"
            );
            let path = config.to_string_lossy().to_string();
            launch.env.extend([("TSX_TSCONFIG_PATH".into(), path.clone()), ("TS_NODE_PROJECT".into(), path)]);
        }
    }
    let pin = Pin { clock_ms: 1_718_293_221_000, seed };
    let mut s = Session::start(&launch, &[], pin, None)?;
    let handle = s.load(target).map_err(|e| anyhow::anyhow!("could not replay {} ({e})", target.id()))?;
    Ok((s, handle))
}

// Multiple hot functions can form one optimization. Capture a common workload
// once, then give every function independent controls and a separate verdict.
#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    recorded: usize,
    held_out: usize,
    generated: usize,
    skipped: usize,
    witnesses: usize,
    mutants: usize,
    caught: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    witness_mix: Option<witness::Composition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mutations: Vec<Value>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    build_flags: std::collections::BTreeSet<String>,
}

impl Counts {
    fn include(&mut self, one: &Self) {
        self.recorded += one.recorded;
        self.held_out += one.held_out;
        self.generated += one.generated;
        self.skipped += one.skipped;
        self.witnesses += one.witnesses;
        self.mutants += one.mutants;
        self.caught += one.caught;
        self.build_flags.extend(one.build_flags.iter().cloned());
    }
}

fn replay_scope(
    p: &Project,
    w: &Workload,
    r: &Request,
    targets: &[(&SymbolRef, &SymbolRef)],
    reference: &Observation<'_>,
    seed: u64,
) -> Result<Value> {
    let runtime: Vec<SymbolRef> = targets.iter().map(|(_, live)| (*live).clone()).collect();
    let mut ids = runtime.iter().map(SymbolRef::id).collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    ensure!(ids.len() == targets.len(), "each edited function requires a distinct runtime symbol");
    let key = fa_core::short_hash(&serde_json::to_string(&("capture-v3", &ids, seed))?);
    let dir = p.layout.capture_dir(&key);
    let expected = reference.stdout.as_deref();
    let digest = dir.join("stdout.hash");
    // Only reuse a completed capture with its coverage. A failed or interrupted
    // recording never qualifies a later attempt to skip the recorder.
    let ready = dir.join("ready");
    let metadata = dir.join("capture.json");
    let cached = if ready.is_file()
        && (expected.is_none() || digest.is_file())
        && dir.join("visible.jsonl").is_file()
        && dir.join("held-out.jsonl").is_file()
    {
        fs::read(&metadata).ok().and_then(|bytes| serde_json::from_slice::<CaptureInfo>(&bytes).ok()).filter(|info| {
            info.tests_ok != Some(false)
                && info.tests_ok.is_some() == (p.config.capture.tests && p.config.checks.test.is_some())
                && info.targets.len() == ids.len()
                && ids.iter().all(|id| info.targets.iter().any(|t| t.target == *id))
        })
    } else {
        None
    };
    let fresh = cached.is_none();
    let info = if let Some(info) = cached {
        info
    } else {
        if ready.exists() {
            fs::remove_file(&ready)?;
        }
        if digest.exists() {
            fs::remove_file(&digest)?;
        }
        capture(
            p,
            &CaptureOptions {
                task_id: &key,
                targets: &runtime,
                workload: w,
                tree: &r.base,
                hygiene: Hygiene::copy(),
                seed,
            },
            &Events,
        )?
    };
    let coverage = json!({
        "tests":match info.tests_ok {Some(true)=>"passed", Some(false)=>"failed",None=>"omitted"},
        "targets":info.targets.iter().map(|t|json!({
            "target":t.target, "callsSeen":t.calls_seen, "visible":t.visible, "heldOut":t.held_out,
            "fromTests":t.from_tests,"unusable":t.unusable
        })).collect::<Vec<_>>(),
    });
    if info.tests_ok == Some(false) {
        let mut partial = serde_json::to_value(Counts::default())?;
        partial["capture"] = coverage;
        return Ok(partial);
    }
    if let Some(expected) = expected
        && fs::read_to_string(&digest).as_deref().ok() != Some(expected)
    {
        if ready.exists() {
            fs::remove_file(&ready)?;
        }
        bail!("inconclusive replay. Output changed during call recording. Check for variable output and retry.");
    }
    if fresh {
        fs::write(metadata, serde_json::to_vec(&info)?)?;
        fs::write(ready, "1")?;
    }
    let mut total = Counts::default();
    let mut detail = Vec::new();
    for (source, live) in targets {
        if live.file != source.file {
            Events.step(&format!("Replaying {} through {}", source.id(), live.file));
        }
        let counts = replay(p, r, live, &source.id(), &dir, seed)?;
        total.include(&counts);
        detail.push(json!({"source":source.id(),"runtime":live.id(),"counts":counts}));
    }
    let mut evidence = serde_json::to_value(total)?;
    evidence["capture"] = coverage;
    evidence["targets"] = Value::Array(detail);
    Ok(evidence)
}

// Count wire bytes without allocating a second copy of large arguments.
fn wire_size(value: &impl serde::Serialize) -> Result<usize> {
    #[derive(Default)]
    struct Size(usize);
    impl std::io::Write for Size {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(data.len());
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size::default();
    serde_json::to_writer(&mut size, value)?;
    Ok(size.0)
}

fn replay(p: &Project, r: &Request, target: &SymbolRef, source_id: &str, dir: &Path, seed: u64) -> Result<Counts> {
    let id = target.id();
    let proof = &p.config.proof;
    let rules = Rules::for_target(&p.config.compare, source_id);
    rules.check_ignore()?;
    let timeout = proof.case_timeout.duration();
    let path = dir.join("build-flags.json");
    let flags = if path.is_file() {
        let mut settings: fa_core::protocol::BuildFlags = serde_json::from_slice(&fs::read(path)?)?;
        settings.remove(&id).unwrap_or_default()
    } else {
        Default::default()
    };
    if !flags.is_empty() {
        Events.detail(&format!("Restoring {} recorded build flags", flags.len()));
    }
    // Nothing recorded, or an original that cannot run on its own, says nothing about the edit:
    // both leave the trial unjudged rather than rejected.
    let mut seen = false;
    for file in ["visible.jsonl", "held-out.jsonl"] {
        for case in case_stream(&dir.join(file))? {
            if case?.target == id {
                seen = true;
                break;
            }
        }
    }
    ensure!(
        seen,
        "no replayable calls were recorded for {id}. Choose a function exercised by the workload, \
         or scan with --whole to compare the entire command"
    );
    let (mut original, a) = session(p, r, &r.base, target, seed, &flags).map_err(|e| {
        anyhow::anyhow!("inconclusive replay. The original cannot run on its own, so scan with --whole to compare the entire command. {e}")
    })?;
    let (mut control, b) = session(p, r, &r.base, target, seed, &flags)?;
    let (mut candidate, c) = session(p, r, &r.candidate, target, seed, &flags)?;
    Events.step(&format!("Replaying recorded calls for {id}"));
    // The full recordings stay on disk. Keep only a small, byte-budgeted
    // input pool and a bounded set of reference answers for mutation tests.
    // These limits never skip a recording during the correctness comparison.
    const SEED_BYTES: usize = 4 * 1024 * 1024;
    let mut seed_budget = SEED_BYTES;
    let mut stable = witness::Witnesses::new();
    let mut seeds = Vec::new();
    let mut recorded = 0usize;
    let mut hidden = 0usize;
    let mut generated = 0usize;
    let mut skipped = 0usize;
    let mut check = |case: &Case, number: usize, required: bool| -> Result<bool> {
        ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
        let input = case.input(seed);
        let mode = if case.has_effects() { ReplayMode::Stubbed } else { ReplayMode::Pure };
        let answer = original.call(a, &input, mode, timeout);
        let other = control.call(b, &input, mode, timeout);
        if answer.failure.is_some()
            || !answer.effects_ok
            || !answer.refused.is_empty()
            || !compare::stable(&answer, &other, &rules)
            || answer.effects_unused != other.effects_unused
        {
            ensure!(!required, "unstable or unavailable original during replay on {id} (case {number})");
            return Ok(false);
        }
        let got = candidate.call(c, &input, mode, timeout);
        if let Some(mismatch) = effects::difference(&answer, &got, &rules, &input.effects) {
            bail!("replay mismatch on {id}, case {number} ({:?} at {})", mismatch.kind, mismatch.path);
        }
        ensure!(
            got.effects_ok && got.refused.is_empty() && got.failure.is_none(),
            "replay reached an unexpected effect on {id}"
        );
        if proof.planted_bugs > 0 {
            let bytes = wire_size(&(
                &input,
                &answer.result,
                &answer.raised,
                &answer.args_after,
                &answer.kwargs_after,
                &answer.this_after,
            ))?;
            stable.insert(case, answer.raised.is_some(), bytes, (input, mode, answer));
        }
        Ok(true)
    };
    for file in ["visible.jsonl", "held-out.jsonl"] {
        for case in case_stream(&dir.join(file))? {
            let mut case = case?;
            if case.target != id {
                continue;
            }
            recorded += 1;
            hidden += usize::from(file == "held-out.jsonl");
            if recorded.is_multiple_of(16) {
                Events.detail(&format!("{recorded} recorded calls"));
            }
            check(&case, recorded, true)?;
            if proof.fuzz > 0 && seed_budget > 0 && !case.has_effects() {
                // Only input data is needed to derive additional examples.
                case.result = None;
                case.args_after = None;
                case.kwargs_after = None;
                case.this_after = None;
                case.raised = None;
                let bytes = wire_size(&case)?;
                if seeds.is_empty() || bytes <= seed_budget {
                    seed_budget = seed_budget.saturating_sub(bytes);
                    seeds.push(case);
                }
            }
        }
    }
    let requested = proof.fuzz.min(64);
    if requested > 0 && !seeds.is_empty() {
        Events.step("Checking generated boundary cases");
        for (i, case) in fa_proof::fuzz::generated(&id, &seeds, requested, seed).enumerate() {
            if i.is_multiple_of(8) {
                Events.detail(&format!("Generated cases · {} / {requested}", i + 1));
            }
            if check(&case, recorded + i + 1, false)? { generated += 1 } else { skipped += 1 }
        }
    }
    drop((original, control, candidate, seeds));
    let path = r.base.join(&target.file);
    let text = fs::read_to_string(&path)?;
    let lang = Language::from_path(&target.file).context("unsupported file")?;
    let mutants = fa_graph::plant_bugs(&text, lang, &target.name, proof.planted_bugs.min(3), seed);
    let mut detected = 0;
    let mut inconclusive = 0;
    let mut mutations = Vec::new();
    if !mutants.is_empty() {
        Events.step("Checking sensitivity with planted bugs");
        for mutant in &mutants {
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            fs::write(&path, &mutant.text)?;
            let mut tried = 0;
            let trial = (|| -> Result<Option<(fa_core::capture::CaseOrigin, fa_core::proof::FailureKind)>> {
                let (mut s, h) = session(p, r, &r.base, target, seed, &flags)?;
                for (origin, (input, mode, expected)) in stable.iter() {
                    ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
                    tried += 1;
                    let actual = s.call(h, input, *mode, timeout.min(Duration::from_millis(650)));
                    ensure!(actual.failure.is_none() && actual.refused.is_empty(), "mutation replay was interrupted");
                    if let Some(difference) = effects::difference(expected, &actual, &rules, &input.effects) {
                        return Ok(Some((origin, difference.kind)));
                    }
                }
                Ok(None)
            })();
            fs::write(&path, &text)?;
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            let mut detail = json!({"id":mutant.id,"kind":mutant.kind,"line":mutant.line,"tried":tried});
            detail["status"] = match trial {
                Ok(Some((origin, kind))) => {
                    detected += 1;
                    detail["origin"] = json!(origin);
                    detail["mismatch"] = json!(kind);
                    json!("caught")
                }
                Ok(None) => json!("survived"),
                Err(_) => {
                    inconclusive += 1;
                    json!("inconclusive")
                }
            };
            mutations.push(detail);
        }
        if detected == 0 {
            // Trials that could not complete say nothing about sensitivity; only a
            // completed trial that saw no difference is a missed planted bug.
            if inconclusive == mutants.len() {
                bail!("inconclusive replay. Planted-bug trials could not be completed, so sensitivity is unknown");
            }
            bail!("inconclusive replay. Cases missed every planted bug");
        }
    }
    Ok(Counts {
        recorded,
        held_out: hidden,
        generated,
        skipped,
        witnesses: stable.len(),
        mutants: mutants.len(),
        caught: detected,
        witness_mix: (!mutants.is_empty()).then(|| stable.composition()),
        mutations,
        build_flags: flags.into_keys().collect(),
    })
}

fn sample(p: &Project, w: &Workload, tree: &Path, folder: &Path, watch: bool) -> Result<run::Run> {
    measured_sample(p, w, tree, folder, watch, false)
}

fn measured_sample(
    p: &Project,
    w: &Workload,
    tree: &Path,
    folder: &Path,
    watch: bool,
    graphics: bool,
) -> Result<run::Run> {
    let mut spec = RunSpec::new(tree, w, Hygiene::copy(), folder);
    spec.monitor_gpu = graphics;
    spec.run_state = true;
    spec.save_outputs = true;
    if watch {
        spec.probe = Some(ProbeSpec { writes: true, seed: Some(SEED), ..Default::default() });
    }
    let result = run::run(p, &spec, &NoProgress)?;
    ensure!(!result.sample.timed_out, "workload timed out and was stopped");
    ensure!(result.ok, "workload failed. {} {}", result.problems.join(" "), result.output_end(6));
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
    for i in 1..=runs {
        Events.step(&format!("Measuring resources {i} / {runs}"));
        let x = measured_sample(p, w, &r.base, &root.join(format!("run-{i}")), false, true)?;
        ensure!(
            expected == fingerprint(w, &x)?,
            "the workload result changed between runs. Use repeatable inputs and outputs"
        );
        readings.observe(0, &x);
        direct_gpu.observe(x.processes, x.gpu);
        samples.push(x.sample.wall_s);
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
    if let Some(direct) = direct_gpu.readings() {
        report["directGpu"] = direct;
    }
    Ok(report)
}

fn writes(p: &Project, w: &Workload, r: &Request, root: &Path, expected: &Observation<'_>) -> Result<usize> {
    Events.step("Comparing observed writes");
    let read = |tree: &Path, name: &str| -> Result<Vec<_>> {
        let x = sample(p, w, tree, &root.join(name), true)?;
        ensure!(
            !x.reports.is_empty() && x.reports.iter().all(|s| s.writes_dropped == 0),
            "missing or partial write trace"
        );
        if &fingerprint(w, &x)? != expected {
            if tree == r.candidate {
                // A differing uninstrumented trial is a real mismatch. Otherwise
                // the instrumentation itself may have altered the workload.
                let plain = sample(p, w, tree, &root.join("candidate-check"), false)?;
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
    let a = read(&r.base, "before")?;
    let b = read(&r.candidate, "after")?;
    let delta = WriteReference::new(&[&a]).compare(&b);
    ensure!(delta.same, "outside writes differ ({} original, {} candidate)", a.len(), b.len());
    Ok(a.len())
}

/// A regression test compares complete programs. Let the coordinator interpret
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

fn unstable_reference() -> Value {
    json!({
        "status": "inconclusive",
        "reason": "Baseline output, state or exit status varied between runs. Use a deterministic workload."
    })
}

pub(super) fn run(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    ensure!(
        r.candidate.starts_with(&r.state) && r.candidate.join(".git").exists() && r.base != r.candidate,
        "invalid trial"
    );
    let whole = p.langs.is_empty();
    ensure!(
        r.additional.len() <= 7 && (r.additional.is_empty() || (!whole && r.build.is_empty())),
        "additional functions need a same-language replay trial"
    );
    let mut scope = Vec::new();
    if r.op != "guard" {
        let target = r.target.as_ref().context("missing target")?;
        scope.push((target, r.runtime_target.as_ref().unwrap_or(target)));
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
    if !whole {
        let paths = scope.iter().map(|(source, _)| source.file.clone()).collect::<Vec<_>>();
        let changes = fa_graph::diff_trees(&r.base, &r.candidate, &paths)?;
        for f in &changes.functions {
            ensure!(
                sources.contains(&f.id) || f.kind == fa_graph::ChangeKind::Added,
                "extra changed function {} needs separate verification",
                f.id
            );
        }
        if !r.additional.is_empty() {
            for name in &sources {
                ensure!(
                    changes.functions.iter().any(|f| &f.id == name && f.kind == fa_graph::ChangeKind::Changed),
                    "no code change for {name}. Select only the functions changed in this trial"
                );
            }
        }
    }
    let cfg = &p.config.proof;
    let seed = cfg.seed.unwrap_or(SEED);
    let runs = r.runs.unwrap_or(cfg.runs);
    let gain = if r.op == "guard" { 0.0 } else { r.gain.unwrap_or(cfg.min_gain.0) };
    let slowdown = r.slowdown.unwrap_or(0.05);
    ensure!(slowdown.is_finite() && slowdown >= 0.0, "expected a nonnegative slowdown limit");
    ensure!((3..=100).contains(&runs) && (0.0..1.0).contains(&gain), "expected 3–100 runs and a gain below 100%");
    let root = r.state.join("checks").join(fa_core::now_ms().to_string());
    Events.step("Baseline checks");
    let (_, original_tests) = checks(p, &r.base, &[])?;
    Events.step("Candidate checks");
    let (checks, candidate_tests) = match checks(p, &r.candidate, if r.op == "guard" { &[] } else { &r.build }) {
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
    let reference = sample(p, w, &r.base, &root.join("reference"), false)?;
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
        let evidence = replay_scope(p, w, r, &scope, &expected, seed)?;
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
        let probe = sample(p, w, &r.candidate, &root.join("candidate-check"), false)?;
        if expected != fingerprint(w, &probe)? {
            // Repeat only on disagreement. Variable baseline observations
            // are insufficient evidence of a behavior change in the revision.
            if r.op == "guard" {
                let retry = sample(p, w, &r.base, &root.join("reference-check"), false)?;
                if expected != fingerprint(w, &retry)? {
                    return Ok(unstable_reference());
                }
            }
            return different(r, "candidate");
        }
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
                run::warm(p, tree, w, Hygiene::copy())?;
            }
        }
    }
    let mut times: [Vec<f64>; 3] = Default::default();
    let mut costs = resources::Resources::default();
    let mut memory: [Vec<u64>; 3] = Default::default();
    // A caller that names a run count gets exactly that many. Otherwise a close first reading is
    // extended once, up to proof.max_runs, and judged again on all the runs with the same rules.
    let limit = if r.runs.is_some() || r.op == "guard" { runs } else { cfg.max_runs.clamp(runs, 100) };
    let mut target = runs;
    let mut extended_from = None;
    let (d, ratio, ok, measured) = loop {
        let done = times[0].len();
        let order_seed = if done == 0 { seed } else { seed ^ EXTENSION_SALT };
        let remaining = target - u32::try_from(done)?;
        for (i, side) in fa_stats::interleave_seeded(remaining, true, order_seed).iter().enumerate() {
            let (ix, tree) = match side {
                Side::Base => (0, &r.base),
                Side::Candidate => (1, &r.candidate),
                Side::Control => (2, &r.base),
            };
            let n = 3 * done + i;
            Events.step(&format!("Benchmark {} / {}   ·   {side:?}", n + 1, 3 * target));
            let x =
                measured_sample(p, w, tree, &root.join(format!("run-{n}")), false, r.graphics || r.goal.graphics())?;
            if expected != fingerprint(w, &x)? {
                if r.op == "guard" && ix != 1 {
                    return Ok(unstable_reference());
                }
                return different(r, &format!("{side:?}"));
            }
            times[ix].push(x.sample.wall_s);
            costs.observe(ix, &x);
            if let Some(peak) = x.sample.peak_rss_bytes {
                memory[ix].push(peak);
            }
        }
        let d = fa_stats::decide(&times[0], &times[1], &times[2], gain, seed);
        // Keep the existing per-process Unix growth check for speed trials,
        // even when we cannot attribute memory savings to the whole workload.
        let (ratio, ok) = fa_stats::memory_decide(&memory[0], &memory[1], cfg.max_memory_growth.0);
        let measured = memory[0].len() == times[0].len() && memory[1].len() == times[1].len() && ratio.is_finite();
        if r.goal.resource() || !(target < limit && measured && ok && close_call(&d, gain)) {
            break (d, ratio, ok, measured);
        }
        Events.step(&format!("Benchmark is close after {target} runs per side. Extending to {limit}"));
        extended_from = Some(target);
        target = limit;
    };
    let [base, trial, control] = times;
    let (status, reason) = if r.op == "guard" {
        ("measured", "whole-workload timing complete")
    } else if !measured {
        ("inconclusive", "missing peak memory samples")
    } else if !ok {
        ("rejected", "memory budget exceeded")
    } else if r.goal.resource() {
        costs.verdict(r.goal, &d, slowdown, gain, seed)
    } else if d.judged && d.standing == Standing::Faster {
        ("keep", "gain clears noise and minimum gain")
    } else if d.standing == Standing::Slower {
        ("rejected", "slower than baseline")
    } else {
        ("inconclusive", "gain did not clear noise and minimum gain")
    };
    let ratio = (measured && costs.comparable_memory()).then_some(ratio);
    // A keep can still rest on thin replay evidence: when planted bugs survived,
    // say so in the reason a --json reader sees first, not only in the counts.
    let reason = match replay.as_ref().and_then(planted_note) {
        Some(note) => format!("{reason}; {note}"),
        None => reason.to_string(),
    };
    let mut result = json!({"status":status,"level":if whole{"workload"}else{"replay"},"reason":reason,"checks":checks,"writes":writes,"replay":replay,"observed":observed,
     "timing":{"goal":r.goal,"resources":costs.comparison(gain,seed),"speedup":d.speedup,"low":d.ci_low,"high":d.ci_high,"noise":d.noise,"memoryRatio":ratio,"minGain":gain,
     "before":fa_stats::median(&base),"after":fa_stats::median(&trial),"samples":{"base":base,"trial":trial,"control":control}}});
    if let Some(counts) = counts {
        result["testCounts"] = counts;
    }
    if r.goal.resource() {
        result["timing"]["maxSlowdown"] = json!(slowdown);
    }
    if let Some(first) = extended_from {
        result["timing"]["extendedFrom"] = json!(first);
    }
    Ok(result)
}
/// The thin-evidence note for a replay that caught only some planted bugs, in the
/// same wording fa-proof's verdict uses. `None` when every planted bug was caught
/// or none were planted.
fn planted_note(replay: &Value) -> Option<String> {
    let caught = replay["caught"].as_u64()?;
    let mutants = replay["mutants"].as_u64()?;
    (mutants > 0 && caught < mutants).then(|| {
        format!("the recorded calls caught only {caught} of {mutants} planted bugs: a pass on them proves little")
    })
}
/// Reorders the extra runs of an extended benchmark, so they do not repeat the first schedule.
const EXTENSION_SALT: u64 = 0x9E37_79B9_7F4A_7C15;
/// True when the median speedup is past the bar but its 95% interval is not: the one case where
/// more runs can turn "could not tell" into a win. A reading that leans slower is never extended,
/// because no number of extra runs would let it be kept.
fn close_call(d: &fa_stats::Decision, gain: f64) -> bool {
    d.judged && d.standing == Standing::Same && d.speedup > (1.0 + d.noise).max(1.0 / (1.0 - gain))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn reading(speedup: f64, low: f64, noise: f64, standing: Standing, judged: bool) -> fa_stats::Decision {
        fa_stats::Decision {
            speedup,
            ci_low: low,
            ci_high: speedup + 0.1,
            noise,
            standing,
            more_runs_may_decide: true,
            judged,
            ignored_runs: 0,
        }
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
    #[test]
    fn planted_note_only_when_some_planted_bugs_survive() {
        assert_eq!(
            planted_note(&json!({"caught":1,"mutants":3})).as_deref(),
            Some("the recorded calls caught only 1 of 3 planted bugs: a pass on them proves little")
        );
        assert_eq!(planted_note(&json!({"caught":3,"mutants":3})), None);
        assert_eq!(planted_note(&json!({"caught":0,"mutants":0})), None);
        assert_eq!(planted_note(&json!({})), None);
    }
    #[test]
    fn wire_budget_counts_escaped_json_bytes() {
        let value = json!({"unicode":"È🚀","escaped":"line\nbreak","number":123});
        assert_eq!(wire_size(&value).unwrap(), serde_json::to_vec(&value).unwrap().len());
    }
}
