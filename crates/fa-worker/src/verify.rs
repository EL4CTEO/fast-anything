//! Verify a committed candidate in a disposable checkout. A failed gate stops the clock.
use super::*;
use fa_core::{
    capture::{Case, case_stream},
    proof::Standing,
    protocol::{Pin, ProbeSpec, ReplayMode},
};
use fa_measure::{
    capture::{CaptureOptions, capture},
    run::{self, RunSpec},
};
use fa_proof::{
    compare::{self, Rules},
    session::Session,
    writes::WriteReference,
};
use fa_stats::Side;
use std::{fs, time::Duration};

const SEED: u64 = 831_557;

fn checks(p: &Project, state: &Path, tree: &Path, build: &[String]) -> Result<Vec<String>> {
    let c = &p.config.checks;
    let timeout = c.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
    let native = (!build.is_empty()).then(|| Cmd::Argv(build.to_vec()));
    let mut passed = Vec::new();
    let commands = [
        ("target build", native.as_ref()),
        ("build", c.build.as_ref()),
        ("lint", c.lint.as_ref()),
        ("typecheck", c.typecheck.as_ref()),
        ("test", c.test.as_ref()),
    ];
    for (name, cmd) in commands.into_iter().chain(c.extra.iter().map(|x| (x.name.as_str(), Some(&x.run)))) {
        if let Some(cmd) = cmd {
            Events.detail(name);
            let result = cargo_cache::run_check(p, state, tree, cmd, timeout)?;
            ensure!(result.ok, "{name} failed. {}", result.summary);
            passed.push(name.to_owned());
        }
    }
    Ok(passed)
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
    let key = fa_core::short_hash(&serde_json::to_string(&("capture-v2", &ids))?);
    let dir = p.layout.capture_dir(&key);
    let expected = reference.stdout.as_deref();
    let digest = dir.join("stdout.hash");
    if !dir.join("ready").exists() || (expected.is_some() && !digest.exists()) {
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
        )?;
        fs::write(dir.join("ready"), "1")?;
    }
    if let Some(expected) = expected
        && fs::read_to_string(&digest)? != expected
    {
        // A retry needs fresh observations after an output mismatch.
        fs::remove_file(dir.join("ready"))?;
        bail!("inconclusive replay. Output changed during call recording. Check for variable output and retry.");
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
    evidence["targets"] = Value::Array(detail);
    Ok(evidence)
}

// Evaluate small counterexamples first. Inverting one predicate can turn a
// linear-size output into a cartesian product. A crash or timeout is never
// evidence of a caught bug, and must not hide a small distinguishing case.
fn retain_witness<T>(pool: &mut Vec<(usize, T)>, bytes: usize, item: T, budget: usize) {
    const LIMIT: usize = 40;
    let pos = pool.partition_point(|(n, _)| *n <= bytes);
    if pos >= LIMIT {
        return;
    }
    pool.insert(pos, (bytes, item));
    let mut remaining = budget;
    let mut keep = 0;
    for (size, _) in pool.iter().take(LIMIT) {
        if keep > 0 && *size > remaining {
            break;
        }
        remaining = remaining.saturating_sub(*size);
        keep += 1;
    }
    pool.truncate(keep);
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
    let (mut original, a) = session(p, r, &r.base, target, seed, &flags)?;
    let (mut control, b) = session(p, r, &r.base, target, seed, &flags)?;
    let (mut candidate, c) = session(p, r, &r.candidate, target, seed, &flags)?;
    Events.step(&format!("Replaying recorded calls for {id}"));
    // The full recordings stay on disk. Keep only a small, byte-budgeted
    // input pool and a bounded set of reference answers for mutation tests.
    // These limits never skip a recording during the correctness comparison.
    const SEED_BYTES: usize = 4 * 1024 * 1024;
    const WITNESS_BYTES: usize = 2 * 1024 * 1024;
    let mut seed_budget = SEED_BYTES;
    let mut stable = Vec::new();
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
        {
            ensure!(!required, "unstable or unavailable original during replay on {id} (case {number})");
            return Ok(false);
        }
        let got = candidate.call(c, &input, mode, timeout);
        if let Some(mismatch) = compare::compare(&answer, &got, &rules) {
            bail!("replay mismatch on {id}, case {number} ({:?} at {})", mismatch.kind, mismatch.path);
        }
        ensure!(
            got.effects_ok && got.refused.is_empty() && got.failure.is_none(),
            "replay reached an unexpected effect on {id}"
        );
        if proof.planted_bugs > 0 {
            let bytes = wire_size(&(&input, &answer.result, &answer.raised, &answer.args_after, &answer.this_after))?;
            retain_witness(&mut stable, bytes, (input, mode, answer), WITNESS_BYTES);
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
    ensure!(recorded > 0, "no replayable calls were recorded for {id}. Choose a function exercised by the workload");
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
    if !mutants.is_empty() {
        Events.step("Checking sensitivity with planted bugs");
        for mutant in &mutants {
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            fs::write(&path, &mutant.text)?;
            let trial = (|| -> Result<bool> {
                let (mut s, h) = session(p, r, &r.base, target, seed, &flags)?;
                for (_, (input, mode, expected)) in &stable {
                    let actual = s.call(h, input, *mode, timeout.min(Duration::from_millis(650)));
                    if actual.failure.is_some() {
                        break;
                    }
                    if compare::compare(expected, &actual, &rules).is_some() {
                        return Ok(true);
                    }
                }
                Ok(false)
            })();
            fs::write(&path, &text)?;
            if trial.unwrap_or(false) {
                detected += 1
            }
        }
        ensure!(detected > 0, "inconclusive replay. Cases missed every planted bug");
    }
    Ok(Counts {
        recorded,
        held_out: hidden,
        generated,
        skipped,
        witnesses: stable.len(),
        mutants: mutants.len(),
        caught: detected,
        build_flags: flags.into_keys().collect(),
    })
}

fn sample(p: &Project, w: &Workload, tree: &Path, folder: &Path, watch: bool) -> Result<run::Run> {
    let mut spec = RunSpec::new(tree, w, Hygiene::copy(), folder);
    spec.run_state = true;
    spec.save_outputs = true;
    if watch {
        spec.probe = Some(ProbeSpec { writes: true, seed: Some(SEED), ..Default::default() });
    }
    let result = run::run(p, &spec, &NoProgress)?;
    ensure!(result.ok, "workload failed. {}", result.output_end(6));
    ensure!(result.state.iter().all(|s| s.ok), "a state command failed");
    ensure!(result.problems.is_empty(), "incomplete observation. {}", result.problems.join(" "));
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

pub(super) fn run(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let target = r.target.as_ref().context("missing target")?;
    ensure!(
        r.candidate.starts_with(&r.state) && r.candidate.join(".git").exists() && r.base != r.candidate,
        "invalid trial"
    );
    let whole = p.langs.is_empty();
    ensure!(
        r.additional.len() <= 7 && (r.additional.is_empty() || (!whole && r.build.is_empty())),
        "additional functions need a same-language replay trial"
    );
    let mut scope = vec![(target, r.runtime_target.as_ref().unwrap_or(target))];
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
    let gain = r.gain.unwrap_or(cfg.min_gain.0);
    ensure!((3..=100).contains(&runs) && (0.0..1.0).contains(&gain), "expected 3–100 runs and a gain below 100%");
    let root = r.state.join("checks").join(fa_core::now_ms().to_string());
    Events.step("Baseline checks");
    checks(p, &r.state, &r.base, &[])?;
    Events.step("Candidate checks");
    let checks = checks(p, &r.state, &r.candidate, &r.build)?;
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
        (Some(replay_scope(p, w, r, &scope, &expected, seed)?), Some(writes(p, w, r, &root, &expected)?))
    };
    if whole {
        let stdout = matches!(stdout_mode, "exact" | "filtered");
        ensure!(
            stdout || !reference.outputs.is_empty() || !reference.state.is_empty(),
            "insufficient whole-workload evidence. Print a deterministic result or declare outputs or state in fast.toml"
        );
        ensure!(w.outputs.is_empty() || !reference.outputs.is_empty(), "declared output files are missing");
        let probe = sample(p, w, &r.candidate, &root.join("candidate-check"), false)?;
        ensure!(expected == fingerprint(w, &probe)?, "candidate output, state or exit status differs from original");
    }
    for _ in 0..w.warmup {
        for tree in [&r.base, &r.candidate] {
            run::warm(p, tree, w, Hygiene::copy())?;
        }
    }
    let mut times: [Vec<f64>; 3] = Default::default();
    let mut memory: [Vec<u64>; 3] = Default::default();
    // A caller that names a run count gets exactly that many. Otherwise a close first reading is
    // extended once, up to proof.max_runs, and judged again on all the runs with the same rules.
    let limit = if r.runs.is_some() { runs } else { cfg.max_runs.clamp(runs, 100) };
    let mut target = runs;
    let mut extended_from = None;
    let (d, ratio, ok, measured) = loop {
        let done = times[0].len();
        let order_seed = if done == 0 { seed } else { seed ^ EXTENSION_SALT };
        for (i, side) in fa_stats::interleave_seeded(target - done as u32, true, order_seed).iter().enumerate() {
            let (ix, tree) = match side {
                Side::Base => (0, &r.base),
                Side::Candidate => (1, &r.candidate),
                Side::Control => (2, &r.base),
            };
            let n = 3 * done + i;
            Events.step(&format!("Benchmark {} / {}   ·   {side:?}", n + 1, 3 * target));
            let x = sample(p, w, tree, &root.join(format!("run-{n}")), false)?;
            ensure!(expected == fingerprint(w, &x)?, "{side:?} output, state or exit status differs from original");
            times[ix].push(x.sample.wall_s);
            if let Some(peak) = x.sample.peak_rss_bytes {
                memory[ix].push(peak);
            }
        }
        let d = fa_stats::decide(&times[0], &times[1], &times[2], gain, seed);
        let (ratio, ok) = fa_stats::memory_decide(&memory[0], &memory[1], cfg.max_memory_growth.0);
        let measured = memory[0].len() == times[0].len() && memory[1].len() == times[1].len() && ratio.is_finite();
        if !(target < limit && measured && ok && close_call(&d, gain)) {
            break (d, ratio, ok, measured);
        }
        Events.step(&format!("Benchmark is close after {target} runs per side. Extending to {limit}"));
        extended_from = Some(target);
        target = limit;
    };
    let [base, trial, control] = times;
    let (status, reason) = if !measured {
        ("inconclusive", "missing peak memory samples")
    } else if !ok {
        ("rejected", "memory budget exceeded")
    } else if d.judged && d.standing == Standing::Faster {
        ("keep", "gain clears noise and minimum gain")
    } else if d.standing == Standing::Slower {
        ("rejected", "slower than baseline")
    } else {
        ("inconclusive", "gain did not clear noise and minimum gain")
    };
    let mut result = json!({"status":status,"level":if whole{"workload"}else{"replay"},"reason":reason,"checks":checks,"writes":writes,"replay":replay,"observed":observed,
     "timing":{"speedup":d.speedup,"low":d.ci_low,"high":d.ci_high,"noise":d.noise,"memoryRatio":ratio,"minGain":gain,
     "before":fa_stats::median(&base),"after":fa_stats::median(&trial),"samples":{"base":base,"trial":trial,"control":control}}});
    if let Some(first) = extended_from {
        result["timing"]["extendedFrom"] = json!(first);
    }
    Ok(result)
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
    fn small_witnesses_survive_a_large_recording_and_keep_a_hard_count_limit() {
        let mut pool = vec![];
        retain_witness(&mut pool, 300, "large", 100);
        assert_eq!(pool.len(), 1);
        for n in [70, 20, 50, 5] {
            retain_witness(&mut pool, n, "small", 100);
        }
        assert_eq!(pool, vec![(5, "small"), (20, "small"), (50, "small")]);
        for _ in 0..100 {
            retain_witness(&mut pool, 1, "edge", 100);
        }
        assert_eq!(pool.len(), 40);
        let value = json!({"unicode":"È🚀","escaped":"line\nbreak","number":123});
        assert_eq!(wire_size(&value).unwrap(), serde_json::to_vec(&value).unwrap().len());
    }
}
