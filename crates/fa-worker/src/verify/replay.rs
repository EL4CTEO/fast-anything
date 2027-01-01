//! Replay recorded and generated calls against the original, its control and the candidate.
//!
//! Three long-lived processes answer the same calls in the same order. A function may keep state
//! between calls, so an answer only counts while all three have seen the same calls: when one
//! process is lost, none of the three can go on alone.
use super::*;
use fa_core::{capture::CaseOrigin, protocol::CaseInput};
use fa_proof::compare::Answer;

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
pub(super) struct Counts {
    pub(super) recorded: usize,
    pub(super) held_out: usize,
    pub(super) generated: usize,
    pub(super) skipped: usize,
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

pub(super) fn scope(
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

/// How many generated inputs may cost the original its process before no more are tried. Each one
/// takes up to the whole time limit of a call, and proves nothing.
const LOST_LIMIT: usize = 3;

/// How many recorded inputs are asked again after the recording.
const ASKED_AGAIN: usize = 3;

/// One long-lived process and the function loaded in it.
struct Peer {
    session: Session,
    handle: u32,
}

impl Peer {
    fn ask(&mut self, input: &CaseInput, mode: ReplayMode, timeout: Duration) -> Answer {
        self.session.call(self.handle, input, mode, timeout)
    }
}

/// The original, a second copy of it (the control) and the candidate. All three have always
/// answered the same calls since they started, so a function that keeps state can be compared.
struct Trio {
    original: Peer,
    control: Peer,
    candidate: Peer,
}

/// What the three processes answered to one call, in the order of [`Trio`].
struct Answers {
    original: Answer,
    control: Answer,
    candidate: Answer,
}

impl Answers {
    /// A process that timed out or died gave no answer, and it is gone: the next call finds nobody.
    fn interrupted(&self) -> bool {
        [&self.original, &self.control, &self.candidate].iter().any(|a| a.failure.is_some())
    }
}

impl Trio {
    /// Start the three processes, side by side when `together`.
    fn start(peer: impl Fn(bool) -> Result<Peer> + Sync, together: bool) -> Result<Self> {
        let (original, control, candidate) = if together {
            std::thread::scope(|scope| {
                let control = scope.spawn(|| peer(false));
                let candidate = scope.spawn(|| peer(true));
                let original = peer(false);
                (original, control.join(), candidate.join())
            })
        } else {
            (peer(false), Ok(peer(false)), Ok(peer(true)))
        };
        Ok(Self {
            original: original.map_err(|e| {
                anyhow::anyhow!("inconclusive replay. The original cannot run on its own, so scan with --whole to compare the entire command. {e}")
            })?,
            control: control.map_err(|_| anyhow::anyhow!("the control replay could not start"))??,
            candidate: candidate.map_err(|_| anyhow::anyhow!("the candidate replay could not start"))??,
        })
    }

    /// One call in each process, at the same time when `together`.
    fn ask(&mut self, input: &CaseInput, mode: ReplayMode, timeout: Duration, together: bool) -> Result<Answers> {
        let Self { original, control, candidate } = self;
        if !together {
            return Ok(Answers {
                original: original.ask(input, mode, timeout),
                control: control.ask(input, mode, timeout),
                candidate: candidate.ask(input, mode, timeout),
            });
        }
        let (original, control, candidate) = std::thread::scope(|scope| {
            let control = scope.spawn(|| control.ask(input, mode, timeout));
            let candidate = scope.spawn(|| candidate.ask(input, mode, timeout));
            (original.ask(input, mode, timeout), control.join(), candidate.join())
        });
        Ok(Answers {
            original,
            control: control.map_err(|_| anyhow::anyhow!("the control replay stopped"))?,
            candidate: candidate.map_err(|_| anyhow::anyhow!("the candidate replay stopped"))?,
        })
    }
}

/// What a pass over the recorded calls found, and what the later steps need of it.
#[derive(Default)]
struct Pass {
    recorded: usize,
    held_out: usize,
    /// Reference answers for the planted bugs.
    stable: Option<Witnesses>,
    /// Inputs to derive generated cases from.
    seeds: Vec<Case>,
    /// The longest a recorded call took.
    slowest: Duration,
}

type Witnesses = witness::Witnesses<(CaseInput, ReplayMode, Answer)>;

/// What the runtime raises by itself when a value has the wrong type or shape.
const STUMBLES: &[&str] =
    &["TypeError", "AttributeError", "KeyError", "IndexError", "NameError", "UnboundLocalError", "ReferenceError"];

/// The fixed facts of one replay.
struct Referee<'a> {
    id: &'a str,
    rules: &'a Rules,
    timeout: Duration,
    seed: u64,
    keep_witnesses: bool,
}

impl Referee<'_> {
    /// Judge three complete answers to one call. `Ok(false)` when the original does not agree with
    /// its own control: such an input says nothing about the candidate.
    fn judge(
        &self,
        case: &Case,
        number: usize,
        input: CaseInput,
        mode: ReplayMode,
        answers: Answers,
        stable: &mut Witnesses,
    ) -> Result<bool> {
        let id = self.id;
        let Answers { original, control, candidate } = answers;
        if original.failure.is_some()
            || control.failure.is_some()
            || !original.effects_ok
            || !original.refused.is_empty()
            || !compare::stable(&original, &control, self.rules)
            || original.effects_unused != control.effects_unused
        {
            return Ok(false);
        }
        // A call the workload really made must fail with the same words and fields, when the original
        // itself repeats them. Made-up inputs are held to the type: how a runtime words the failure
        // of a call nobody makes changes with the smallest rewrite.
        let spoken = Rules { exception_message: true, ..self.rules.clone() };
        let real = matches!(case.origin, CaseOrigin::Recorded | CaseOrigin::Test);
        let exact = real && compare::stable(&original, &control, &spoken);
        let rules = if exact { &spoken } else { self.rules };
        // The original stumbles over a made-up input it was never written for, and so does the edit, only at
        // another place: `None["name"]` and `{}[id]` are the same answer.
        let stumbles = |answer: &Answer| {
            let raised = answer.raised.as_ref().map(|raised| raised.type_name.as_str());
            answer.failure.is_none() && raised.is_some_and(|name| STUMBLES.contains(&name))
        };
        if !real && stumbles(&original) && stumbles(&candidate) {
            return Ok(true);
        }
        if let Some(mismatch) = effects::difference(&original, &candidate, rules, &input.effects) {
            bail!("replay mismatch on {id}, case {number} ({:?} at {})", mismatch.kind, mismatch.path);
        }
        ensure!(
            candidate.effects_ok && candidate.refused.is_empty() && candidate.failure.is_none(),
            "replay reached an unexpected effect on {id}"
        );
        if original.reused == control.reused && original.reused != candidate.reused {
            let (who, other, places) = if candidate.reused.is_empty() {
                ("original", "candidate", &original.reused)
            } else {
                ("candidate", "original", &candidate.reused)
            };
            bail!(
                "replay mismatch on {id}, case {number}. The {who} returns the same object again ({}), where the \
                 {other} makes a new one: a caller that changes one result would change the other",
                places.join(", ")
            );
        }
        if self.keep_witnesses {
            let bytes = wire_size(&(
                &input,
                &original.result,
                &original.raised,
                &original.args_after,
                &original.kwargs_after,
                &original.this_after,
            ))?;
            stable.insert(case, original.raised.is_some(), bytes, (input, mode, original));
        }
        Ok(true)
    }

    fn prepare(&self, case: &Case) -> Result<(CaseInput, ReplayMode)> {
        ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
        let mode = if case.has_effects() { ReplayMode::Stubbed } else { ReplayMode::Pure };
        Ok((case.input(self.seed), mode))
    }

    /// Every recorded call, in the order it was recorded. `None` when a process was lost while the
    /// three shared the machine: its state is gone with it, so nothing seen in this pass counts.
    fn recorded(&self, trio: &mut Trio, dir: &Path, fuzz: bool, together: bool) -> Result<Option<Pass>> {
        // The full recordings stay on disk. Keep only a small, byte-budgeted input pool and a
        // bounded set of reference answers for mutation tests. These limits never skip a recording
        // during the correctness comparison.
        const SEED_BYTES: usize = 4 * 1024 * 1024;
        let id = self.id;
        let mut seed_budget = SEED_BYTES;
        let mut pass = Pass::default();
        let mut stable = Witnesses::new();
        for file in ["visible.jsonl", "held-out.jsonl"] {
            for case in case_stream(&dir.join(file))? {
                let mut case = case?;
                if case.target != id {
                    continue;
                }
                pass.recorded += 1;
                pass.held_out += usize::from(file == "held-out.jsonl");
                let number = pass.recorded;
                if number.is_multiple_of(16) {
                    Events.detail(&format!("{number} recorded calls"));
                }
                let (input, mode) = self.prepare(&case)?;
                let started = std::time::Instant::now();
                let answers = trio.ask(&input, mode, self.timeout, together)?;
                pass.slowest = pass.slowest.max(started.elapsed());
                if together && answers.interrupted() {
                    return Ok(None);
                }
                ensure!(
                    self.judge(&case, number, input, mode, answers, &mut stable)?,
                    "unstable or unavailable original during replay on {id} (case {number})"
                );
                if fuzz && seed_budget > 0 && !case.has_effects() {
                    // Only input data is needed to derive additional examples.
                    case.result = None;
                    case.args_after = None;
                    case.kwargs_after = None;
                    case.this_after = None;
                    case.raised = None;
                    let bytes = wire_size(&case)?;
                    if pass.seeds.is_empty() || bytes <= seed_budget {
                        seed_budget = seed_budget.saturating_sub(bytes);
                        pass.seeds.push(case);
                    }
                }
            }
        }
        // Recordings hold every input once. Ask a few again, twice in a row, so that an answer kept
        // from an earlier call meets the call it was kept for.
        for case in pass.seeds.iter().take(ASKED_AGAIN) {
            for _ in 0..2 {
                let (input, mode) = self.prepare(case)?;
                let answers = trio.ask(&input, mode, self.timeout, together)?;
                if together && answers.interrupted() {
                    return Ok(None);
                }
                self.judge(case, pass.recorded, input, mode, answers, &mut stable)?;
            }
        }
        pass.stable = Some(stable);
        Ok(Some(pass))
    }

    /// Inputs nobody recorded, derived from the recorded ones: (compared, skipped).
    ///
    /// An input that costs a process its life takes the state of that process with it. All three
    /// start again before the next question, so no later answer is compared across a restart.
    fn generated(
        &self,
        mut trio: Trio,
        start: impl Fn(bool) -> Result<Trio>,
        pass: &mut Pass,
        requested: u32,
    ) -> Result<(usize, usize)> {
        let id = self.id;
        let (mut compared, mut skipped, mut lost) = (0usize, 0usize, 0usize);
        let mut stable = pass.stable.take().unwrap_or_else(Witnesses::new);
        // An input that hangs both versions says nothing, and three of them took half a minute. When only one
        // stops here, the question is asked again below with all the time there is.
        let patience = (pass.slowest * 20).max(Duration::from_secs(1)).min(self.timeout);
        for (i, case) in fa_proof::fuzz::generated(id, &pass.seeds, requested, self.seed).enumerate() {
            if i.is_multiple_of(8) {
                Events.detail(&format!("Generated cases · {} / {requested}", i + 1));
            }
            if lost >= LOST_LIMIT {
                skipped += 1;
                continue;
            }
            let (input, mode) = self.prepare(&case)?;
            let mut answers = trio.ask(&input, mode, patience, true)?;
            let mut stale = answers.interrupted();
            // Original and control both gone: the input is at fault. Anything else may only come
            // from sharing the machine, so ask three fresh processes, one at a time.
            if stale && !(answers.original.failure.is_some() && answers.control.failure.is_some()) {
                trio = start(false)?;
                answers = trio.ask(&input, mode, self.timeout, false)?;
                stale = answers.interrupted();
            }
            if self.judge(&case, pass.recorded + i + 1, input, mode, answers, &mut stable)? {
                compared += 1;
            } else {
                skipped += 1;
            }
            if stale {
                lost += 1;
                if lost < LOST_LIMIT {
                    trio = start(true)?;
                }
            }
        }
        pass.stable = Some(stable);
        Ok((compared, skipped))
    }
}

pub(super) fn replay(
    p: &Project,
    r: &Request,
    target: &SymbolRef,
    source_id: &str,
    dir: &Path,
    seed: u64,
) -> Result<Counts> {
    let id = target.id();
    let proof = &p.config.proof;
    let mut rules = Rules::for_target(&p.config.compare, source_id);
    // A Python set has no order of its own. A JavaScript one iterates in the order it was filled.
    let language = Language::from_path(&target.file);
    rules.ordered_sets = language != Some(Language::Python);
    rules.distinct_bigint = language.is_some_and(|lang| lang.adapter() == "node");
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
    let peer = |changed: bool| -> Result<Peer> {
        let tree = if changed { &r.candidate } else { &r.base };
        let (session, handle) = session(p, r, tree, target, seed, &flags)?;
        Ok(Peer { session, handle })
    };
    let start = |together| Trio::start(peer, together);
    let referee = Referee { id: &id, rules: &rules, timeout, seed, keep_witnesses: proof.planted_bugs > 0 };
    let requested = proof.fuzz.min(64);
    Events.step(&format!("Replaying recorded calls for {id}"));
    // Bad news from three processes sharing the machine is never the answer: a lost process means
    // the whole pass again from the first call, in fresh processes, one call at a time.
    let mut trio = start(true)?;
    let mut pass = match referee.recorded(&mut trio, dir, requested > 0, true)? {
        Some(pass) => pass,
        None => {
            Events.detail("A replay process was lost. Replaying every call again, one process at a time");
            trio = start(false)?;
            referee.recorded(&mut trio, dir, requested > 0, false)?.context("the serial replay did not finish")?
        }
    };
    let (mut generated, mut skipped) = (0, 0);
    if requested > 0 && !pass.seeds.is_empty() {
        Events.step("Checking generated boundary cases");
        (generated, skipped) = referee.generated(trio, start, &mut pass, requested)?;
    } else {
        drop(trio);
    }
    let Pass { recorded, held_out: hidden, stable, .. } = pass;
    let stable = stable.unwrap_or_else(Witnesses::new);
    let path = r.base.join(&target.file);
    let text = fs::read_to_string(&path)?;
    let lang = Language::from_path(&target.file).context("unsupported file")?;
    let mutants = fa_graph::plant_bugs(&text, lang, &target.name, proof.planted_bugs.min(3), seed);
    let mut detected = 0;
    let mut mutations = Vec::new();
    if !mutants.is_empty() {
        Events.step("Checking sensitivity with planted bugs");
        let mutation_timeout = timeout.min(Duration::from_millis(650));
        let mut last_hit = 0;
        for mutant in &mutants {
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            fs::write(&path, &mutant.text)?;
            let mut tried = 0;
            let trial = (|| -> Result<Option<(fa_core::capture::CaseOrigin, fa_core::proof::FailureKind)>> {
                let (mut s, h) = session(p, r, &r.base, target, seed, &flags)?;
                for (origin, (input, mode, expected)) in stable.iter() {
                    ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
                    tried += 1;
                    let actual = s.call(h, input, *mode, mutation_timeout);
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
                    last_hit = last_hit.max(tried);
                    detail["origin"] = json!(origin);
                    detail["mismatch"] = json!(kind);
                    json!("caught")
                }
                Ok(None) => json!("survived"),
                Err(_) => json!("inconclusive"),
            };
            mutations.push(detail);
        }
        require_catch(&id, detected, &mutations)?;
        // A fresh mutant sees a subset in cost order. On a stateful function that alone
        // may change the answer. With the source restored, one fresh original can check
        // the common prefix through the last claimed catch, including every earlier call.
        let control = peer(false);
        ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
        let mut control = control
            .with_context(|| format!("inconclusive replay. Could not start the planted bug control for {id}"))?;
        // Relative tolerance isn't transitive. Two different reference values can disagree
        // about whether a mutant is within tolerance. Only this control needs exact floats.
        let control_rules = Rules { float_tolerance: 0.0, ..rules };
        for (index, (_, (input, mode, expected))) in stable.iter().take(last_hit).enumerate() {
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            let actual = control.ask(input, *mode, mutation_timeout);
            ensure!(!fa_sys::proc::cancelled(), "worker cancelled");
            check_control(&id, index + 1, expected, &actual, &control_rules)?;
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

// A trial that could not finish says nothing about the sensitivity of the cases.
fn require_catch(id: &str, detected: usize, mutations: &[Value]) -> Result<()> {
    if detected > 0 || mutations.is_empty() {
        return Ok(());
    }
    let survived = mutations.iter().filter(|m| m["status"] == "survived").count();
    let unfinished = mutations.len() - survived;
    if unfinished == 0 {
        bail!("inconclusive replay. Cases missed every planted bug for {id}");
    }
    if survived == 0 {
        bail!("inconclusive replay. Could not complete any planted error checks for {id}");
    }
    bail!("inconclusive replay. No planted errors caught for {id}. Survived {survived}, incomplete checks {unfinished}")
}

/// Use the totals across all targets. Do not copy case details into the verdict.
pub(super) fn coverage_warning(evidence: &Value) -> Option<String> {
    let caught = evidence["caught"].as_u64()?;
    let mutants = evidence["mutants"].as_u64()?;
    (caught < mutants).then(|| format!("Limited replay coverage. Caught {caught} of {mutants} planted errors."))
}

// Only report the position in the control run and a fixed category. Harness diagnostics,
// effects, object paths and the answers themselves may contain private workload data.
fn check_control(id: &str, number: usize, expected: &Answer, actual: &Answer, rules: &Rules) -> Result<()> {
    use fa_proof::compare::CallFailure;
    let category = match &actual.failure {
        Some(CallFailure::Timeout) => "timeout",
        Some(CallFailure::Crash(_)) => "process crash",
        Some(CallFailure::Error(reason)) if reason == "timeout" => "timeout",
        Some(CallFailure::Error(_)) => "harness error",
        None if !actual.refused.is_empty() => "refused effect",
        None if actual.effects_unused != expected.effects_unused => "unused effects differ",
        None if actual.reused != expected.reused => "object reuse differs",
        None if actual.effects_ok != expected.effects_ok => "effects differ",
        None if !compare::stable(expected, actual, rules) => "answer differs",
        None => return Ok(()),
    };
    bail!(
        "inconclusive replay. The original did not repeat its answers in planted bug order for {id} (control {number}, {category})"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_coverage_uses_only_valid_aggregate_counts() {
        let evidence = json!({"mutants":3,"caught":1,"targets":[{"private":"not for the summary"}]});
        assert_eq!(
            coverage_warning(&evidence).as_deref(),
            Some("Limited replay coverage. Caught 1 of 3 planted errors.")
        );
        for value in [
            json!({}),
            json!({"mutants":3}),
            json!({"mutants":1,"caught":-1}),
            json!({"mutants":0,"caught":0}),
            json!({"mutants":3,"caught":3}),
            json!({"mutants":1,"caught":2}),
        ] {
            assert_eq!(coverage_warning(&value), None);
        }
    }

    #[test]
    fn replay_reports_unfinished_trials_separately_from_survivors() {
        let survived = json!({"status":"survived"});
        let incomplete = json!({"status":"inconclusive","detail":"private"});
        let error = |trials: &[Value]| require_catch("visit", 0, trials).unwrap_err().to_string();
        assert_eq!(
            error(std::slice::from_ref(&survived)),
            "inconclusive replay. Cases missed every planted bug for visit"
        );
        assert_eq!(
            error(std::slice::from_ref(&incomplete)),
            "inconclusive replay. Could not complete any planted error checks for visit"
        );
        assert_eq!(
            error(&[survived, incomplete]),
            "inconclusive replay. No planted errors caught for visit. Survived 1, incomplete checks 1"
        );
        require_catch("visit", 0, &[]).unwrap();
        require_catch("visit", 1, &[json!({"status":"caught"}), json!({"status":"survived"})]).unwrap();
    }

    #[test]
    fn control_errors_identify_the_check_without_disclosing_the_answer() {
        use fa_proof::compare::CallFailure;
        let expected = Answer::default();
        let rules = Rules::default();
        check_control("visit", 1, &expected, &expected, &rules).unwrap();
        for (actual, category) in [
            (Answer { failure: Some(CallFailure::Timeout), ..Answer::default() }, "timeout"),
            (Answer { failure: Some(CallFailure::Error("timeout".into())), ..Answer::default() }, "timeout"),
            (Answer { failure: Some(CallFailure::Crash("secret".into())), ..Answer::default() }, "process crash"),
            (Answer { failure: Some(CallFailure::Error("secret".into())), ..Answer::default() }, "harness error"),
            (Answer { refused: vec!["secret".into()], ..Answer::default() }, "refused effect"),
            (Answer { effects_unused: vec![42], ..Answer::default() }, "unused effects differ"),
            (Answer { reused: vec!["secret".into()], ..Answer::default() }, "object reuse differs"),
            (Answer { effects_ok: false, ..Answer::default() }, "effects differ"),
            (Answer { result: Some(json!("secret")), ..Answer::default() }, "answer differs"),
        ] {
            let error = check_control("visit", 2, &expected, &actual, &rules).unwrap_err().to_string();
            assert_eq!(
                error,
                format!(
                    "inconclusive replay. The original did not repeat its answers in planted bug order for visit (control 2, {category})"
                )
            );
        }
    }

    #[test]
    fn wire_budget_counts_escaped_json_bytes() {
        let value = json!({"unicode":"È🚀","escaped":"line\nbreak","number":123});
        assert_eq!(wire_size(&value).unwrap(), serde_json::to_vec(&value).unwrap().len());
    }
}
