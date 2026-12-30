import type { Attempt, Options, Result, Session } from '../model.js';
import type { Deadline, Host } from './state.js';
import { atomic, errorText, hash, nonce, worker } from '../system.js';
import { checkpoint, checkVerificationBudget, inherited, request, VerificationTimeout } from './state.js';
import { copy } from '../checkout.js';
import { enforceLimits, needsGraphics } from '../limits.js';
import { validCoverage } from '../confirmation.js';
import { existsSync, lstatSync, mkdirSync, readFileSync, statSync, renameSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import {
  type CheckoutIdentity,
  git,
  releaseLibraries,
  safe,
  sealCopy,
  writeCommit,
  MissingEdit,
} from '../workspace.js';
import { basename, join } from 'node:path';
import { measuredBy, projectFiles } from '../languages.js';
import { targets } from '../planner.js';
import { missingReplay, symbolId, unrecorded, version, wholeFile } from '../meta.js';
import { ProblemError } from '../problems.js';
import {
  budgetOptions,
  budgetResult,
  estimateVerification,
  secondsLeft,
  VerificationBudgetStop,
  verificationPreflight,
  verificationRunLimit,
} from './verification-budget.js';

function checkWorkloadSource(base: string, file: string) {
  const measured = measuredBy(base, file);
  if (measured)
    throw new Error(
      file +
        ' decides how much of ' +
        measured +
        ' is measured, so an edit there can look faster by doing less. Change the code it measures.',
    );
}

/** Decides about one trial: its patch goes on a fresh copy, which is measured and checked against the original. */
export async function verify(
  engine: Host,
  s: Session,
  a: Attempt,
  o: Options,
  clock?: Deadline,
  frozenPatch?: string,
) {
  const costOptions = budgetOptions(s, a, o, frozenPatch !== undefined);
  verificationPreflight(engine.budgetDeadline, s.scan, costOptions);
  const cost = (s.scan.verificationCosts ??= {});
  const v = engine.vault,
    state = v.dir(s.id),
    dir = join(state, a.id);
  const previousPatch = a.patch;
  const exhausted = () =>
    new VerificationBudgetStop(
      budgetResult(
        'exhausted',
        estimateVerification(s.scan, costOptions),
        secondsLeft(engine.budgetDeadline!),
      ),
    );
  const temporary = new Map<string, CheckoutIdentity>();
  const checked = (path: string) => {
    if (safe(v.dir(s.id), a.id + '/' + basename(path)) !== path) throw new Error('Checkout moved.');
    const stat = lstatSync(path, { bigint: true });
    const id = temporary.get(path);
    if (!stat.isDirectory() || (id && (stat.dev !== id.dev || stat.ino !== id.ino)))
      throw new Error('Checkout replaced.');
    return stat;
  };
  if (a.result)
    (a.previous ??= []).push({
      at: a.verifiedAt,
      patch: a.patch,
      result: a.result,
      implementation: a.implementation,
    });
  delete a.verifiedAt;
  delete s.undone;
  delete a.result;
  delete a.files;
  delete a.patch;
  delete a.paths;
  v.save(s);
  try {
    engine.progress('Checking patch scope');
    const language = targets(join(state, 'base')).find((t) => t.language === a.choice.language);
    const { patch, paths } = v.patch(s, a, language?.extension);
    // Without a replay only the printed result tells what the edited file did.
    if (a.workloadEdit || (s.scan.level !== 'replay' && !s.scan.callReplay)) {
      const base = join(state, 'base');
      const targets = [a, ...(a.additional ?? [])];
      if (
        a.workloadEdit &&
        (s.request.calls || s.request.inputs || s.scan.callReplay || s.request.scenario)
      )
        throw new Error('Whole-command edits cannot replace required call replay or scenario checks.');
      if (targets.length > 1 || a.workloadEdit) {
        if (
          (!a.workloadEdit && (!s.request.whole || s.scan.level !== 'workload')) ||
          a.choice.kind !== 'local' ||
          targets.some((t) => t.focus.name !== wholeFile || t.runtime)
        )
          throw new Error('Multiple functions require a same-language session with call replay.');
        projectFiles(
          base,
          targets.map((t) => t.focus.file),
          [
            s.scan.profileArgv,
            s.request.argv,
            s.execution?.argv,
            s.execution?.test,
            s.request.test,
            s.execution?.build,
            s.execution?.typecheck,
          ],
          a.workloadEdit,
        );
      }
      for (const { focus } of targets) checkWorkloadSource(base, focus.file);
    }
    const key = hash(patch);
    if (frozenPatch !== undefined && key !== frozenPatch)
      throw new Error('incomplete observation. The selected patch changed before confirmation.');
    if (previousPatch && previousPatch !== key && !o.agent) a.implementation = 'custom';
    const savedProof = safe(state, a.id + '/proof-' + key.slice(0, 16));
    const windows = process.platform === 'win32';
    // Keep the submitted patch even if checkout, a build or a check times out.
    atomic(join(dir, 'change.patch'), patch);
    a.patch = key;
    a.paths = paths;
    v.save(s);
    const isolated = async () =>
      (await import('../regression/python.js')).isolatedPython(v.root, engine.signal);
    if (
      (a.workloadEdit ||
        s.request.whole ||
        s.scan.level === 'workload' ||
        s.scan.callReplay ||
        s.reviewPlan) &&
      !(await isolated())
    ) {
      throw new Error(
        'incomplete observation. A Python environment may import a live or editable checkout. Use an isolated installation for this comparison.',
      );
    }
    // MSVC may still refuse a Cargo object at 260 characters, even when
    // Git and Node can open it. Shorten both temporary build roots, then
    // retain the same patch-addressed directory as older sessions.
    const compact = windows && savedProof.length >= 150;
    const proof = join(dir, 'p-' + nonce());
    checkVerificationBudget(engine, clock);
    engine.progress('Creating the verification and reference copies');
    // These checkouts share a read-only Git object store. Do all disk work
    // before measuring either program, and drain both tasks on failure.
    const name = (compact ? 'c-' : 'control-') + nonce();
    const baseline = join(dir, name);
    // Reserve both roots before starting either worker. A cancellation can
    // interrupt checkout before the worker gets a chance to return anything.
    for (const dest of [proof, baseline]) {
      mkdirSync(safe(v.dir(s.id), a.id + '/' + basename(dest)), { mode: 0o700 });
      const { dev, ino } = checked(dest);
      temporary.set(dest, { dev, ino });
    }
    const checkoutStart = performance.now();
    const jobs = await Promise.allSettled(
      [proof, baseline].map((dest) =>
        copy(v, s, dest, engine.progress, engine.signal, 'build', temporary.get(dest)),
      ),
    );
    for (const job of jobs) if (job.status === 'rejected') throw job.reason;
    cost.copies = (performance.now() - checkoutStart) / 1000;
    engine.signal?.throwIfAborted();
    checked(proof);
    checked(baseline);
    verificationPreflight(engine.budgetDeadline, s.scan, costOptions, true);
    if (s.engine !== version) {
      const { useBuilt } = await import('../ts/built.js');
      const execution = { ...s.execution, argv: s.execution?.argv ?? s.request.argv };
      useBuilt(v.root, proof, execution, s.request.workload);
      if (execution.prebuilt)
        throw new ProblemError(
          'rebuild_required',
          'The workload executable or compiled entry was built before the scan. Configure checks.build in fast.toml and run a new scan with a project-relative build output excluded from the snapshot.',
        );
    }
    git(proof, ['apply', '--index', '--whitespace=nowarn', '-'], Buffer.from(patch));
    writeCommit(proof, 'Trial ' + a.id);
    sealCopy(proof);
    if (a.choice.kind === 'port') {
      const target = language;
      if (!target || !paths.some((p) => p.startsWith('native/') && p.endsWith('.' + target.extension)))
        throw new Error('Expected ' + a.choice.language + ' sources under native/');
      a.build =
        o.build ??
        a.build ??
        (existsSync(join(proof, 'native/build.py'))
          ? ['python', 'native/build.py']
          : existsSync(join(proof, 'native/build.mjs'))
            ? ['node', 'native/build.mjs']
            : undefined);
      if (!a.build?.length) throw new Error('A port requires a reproducible build command');
    } else if (o.build?.length) throw new Error('A custom target build is only available in port mode');
    const files: NonNullable<Attempt['files']> = {};
    const seal = (path: string) => {
      const src = safe(join(state, 'base'), path),
        dst = safe(proof, path);
      if (!statSync(dst).isFile()) throw new Error('Expected file ' + path);
      files[path] = [existsSync(src) ? hash(readFileSync(src)) : null, hash(readFileSync(dst))];
    };
    for (const path of paths) seal(path);
    checkpoint(clock);
    const probeStart = performance.now();
    const calls = s.scan.callReplay
      ? await (
          await import('../calls/index.js')
        ).checkCalls({ vault: v, session: s, progress: engine.progress, signal: engine.signal }, a, patch)
      : undefined;
    if (calls && a.choice.kind !== 'port') cost.probes = (performance.now() - probeStart) / 1000;
    checkpoint(clock);
    const sent = request(s, state);
    if (a.workloadEdit) sent.whole = true;
    const judge = async (whole: boolean) => {
      const options = {
        ...costOptions,
        scope: whole ? (calls ? ('probes' as const) : ('whole' as const)) : costOptions.scope,
      };
      verificationPreflight(engine.budgetDeadline, s.scan, options, true);
      const runs = o.runs ?? s.request.runs;
      const runLimit =
        runs === undefined && engine.budgetDeadline !== undefined
          ? verificationRunLimit(s.scan, secondsLeft(engine.budgetDeadline), options, {
              copies: true,
              probes: !!calls,
            })
          : undefined;
      const started = performance.now();
      let checksStart: number | undefined;
      let outputStart: number | undefined;
      let roundsStart: number | undefined;
      const verdict = await worker<Result>(
        {
          ...sent,
          whole,
          base: baseline,
          additional: a.additional?.map(({ focus, runtime }) => ({ focus, runtime })),
          op: 'verify',
          graphics: needsGraphics(a.objective ?? inherited(s), s.objectives ?? s.search?.objectives),
          candidate: proof,
          target: a.focus,
          runtimeTarget: a.runtime,
          diff: patch,
          build: a.build,
          runs,
          runLimit,
          gain: o.gain ?? inherited(s).gain,
        },
        (message) => {
          if (message === 'Baseline checks' && checksStart === undefined) {
            checksStart = performance.now();
          } else if (message === 'Establishing clean output') {
            outputStart = performance.now();
            if (a.choice.kind !== 'port') {
              cost.configuredChecks = (outputStart - started) / 1000;
              delete cost.checkFloor;
            }
          } else if (roundsStart === undefined && message.startsWith('Benchmark 1 / ')) {
            roundsStart = performance.now();
            if (!whole && outputStart !== undefined && a.choice.kind !== 'port') {
              const plain = (1 + 2 * (s.scan.warmup ?? 0)) * s.scan.seconds;
              cost.recorder = Math.max(0, (roundsStart - outputStart) / 1000 - plain);
            }
          }
          engine.progress(message);
        },
        engine.signal,
      ).catch((error: unknown) => {
        if (
          checksStart !== undefined &&
          outputStart === undefined &&
          engine.budgetSignal?.aborted &&
          a.choice.kind !== 'port' &&
          cost.configuredChecks === undefined
        )
          cost.checkFloor = Math.max(cost.checkFloor ?? 0, (performance.now() - checksStart) / 1000);
        throw error;
      });
      if (roundsStart !== undefined && verdict.timing?.samples.base.length)
        cost.round = (performance.now() - roundsStart) / 1000 / verdict.timing.samples.base.length;
      return verdict;
    };
    let result: Result;
    try {
      result = await judge(sent.whole);
    } catch (e) {
      // No single call could be recorded, as with a function that takes a callback. The whole
      // command still says whether the edit keeps its output and saves time.
      const why = errorText(e);
      // The worker requires replay for every member of a multi-site edit.
      // A whole-command retry would only replace the useful capture error.
      if (sent.whole || s.request.calls || a.additional?.length || !unrecorded.test(why)) throw e;
      checkpoint(clock);
      // Losing replay also removes its protection against changing the benchmark driver.
      checkWorkloadSource(join(state, 'base'), a.focus.file);
      if (!(await isolated())) throw e;
      engine.progress('No single call can be replayed. Comparing the whole command instead');
      result = await judge(true);
      result.level = 'workload';
      result.fallback =
        'No call of ' +
        symbolId(a.focus) +
        ' could be replayed on its own, so the entire command was compared.';
    }
    if (result.timing) {
      const { recheckTime, confirmedTiming } = await import('../calibration.js');
      const extra = recheckTime(result.timing);
      if (extra) result.timing.recheck = extra;
      enforceLimits(a.objective ?? {}, result);
      if (result.status === 'keep' && (!extra || !confirmedTiming(result.timing, extra))) {
        result.status = 'inconclusive';
        result.reason =
          extra?.agrees === false
            ? 'The independent timing check disagrees. Collect more runs before applying this change.'
            : !extra
              ? 'The exact timing interval could not be reconstructed from the saved runs.'
              : 'The saved timing or resource summary does not match the measured runs.';
      }
    }
    if (calls) {
      result.level = 'replay';
      result.replay = calls;
    }
    if (result.status === 'keep' && !result.timing) {
      result.status = 'inconclusive';
      result.reason = 'Verification returned no timing measurements.';
    }
    if (result.status === 'keep' && (!result.observed || !validCoverage(result, a))) {
      result.status = 'inconclusive';
      result.reason = 'The comparison lacks consistent output or replay evidence. Verify again.';
    }
    for (const path of paths)
      if (hash(readFileSync(safe(proof, path))) !== files[path]![1])
        throw new Error('Build changed submitted sources');
    if (a.build) {
      for (const artifact of a.artifacts ?? []) {
        if (!existsSync(join(proof, artifact)) || existsSync(join(state, 'base', artifact)))
          throw new Error('Missing or conflicting build artifact ' + artifact);
        seal(artifact);
      }
    }
    checkpoint(clock);
    if (result.status === 'keep' && s.reviewPlan) {
      engine.progress('Running the reviewed project checks');
      const reviewStart = performance.now();
      const { reviewCandidate } = await import('../checks/review.js');
      result.suite = await reviewCandidate({
        vault: v,
        session: s,
        attempt: a,
        plan: s.reviewPlan,
        proof,
        patch,
        files,
        progress: engine.progress,
        signal: engine.signal,
      });
      cost.review = (performance.now() - reviewStart) / 1000;
      if (result.suite.status !== 'pass') {
        const failed = result.suite.results.filter((r) => r.status !== 'pass').map((r) => r.id);
        result.status = result.suite.status === 'inconclusive' ? 'inconclusive' : 'rejected';
        result.reason = 'Project checks · ' + result.suite.summary + ' (' + failed.join(', ') + ')';
      }
      checkpoint(clock);
      for (const [path, [, digest]] of Object.entries(files))
        if (hash(readFileSync(safe(proof, path))) !== digest)
          throw new Error('Submitted files changed during project checks.');
    }
    // Drop only original dependency intermediates lent to this checkout. Proof
    // contents must never train the shared cache or remove a deliverable.
    checked(proof);
    if (
      jobs[0]?.status === 'fulfilled' &&
      jobs[0].value &&
      a.choice.kind === 'local' &&
      !Object.keys(files).some((path) => /^target[\\/]/i.test(path))
    )
      releaseLibraries(state, a.id + '/' + basename(proof), jobs[0].value);
    // Keep the last published proof at its original path until replacement succeeds.
    const previous = existsSync(savedProof) ? savedProof + '-' + Date.now() : undefined;
    if (previous) {
      checked(savedProof);
      renameSync(savedProof, previous);
    }
    try {
      renameSync(proof, savedProof);
      temporary.delete(proof);
    } catch (error) {
      if (previous && !existsSync(savedProof)) renameSync(previous, savedProof);
      throw error;
    }
    a.files = files;
    a.result = result;
  } catch (e) {
    if (e instanceof ProblemError) throw e;
    if (
      e instanceof VerificationBudgetStop ||
      (engine.budgetDeadline !== undefined &&
        (engine.budgetSignal?.aborted || e instanceof VerificationTimeout))
    ) {
      const stopped = e instanceof VerificationBudgetStop ? e : exhausted();
      a.result = { status: 'inconclusive', reason: stopped.message, budget: stopped.budget };
      v.save(s);
      throw stopped;
    }
    if (engine.signal?.aborted) {
      a.result = {
        status: 'inconclusive',
        reason: 'Verification cancelled. The edited copy is available for another check.',
      };
      v.save(s);
      throw new Error(
        'Verification cancelled. Resume with fast verify --session ' + s.id + ' --attempt ' + a.id,
      );
    }
    let reason = errorText(e);
    // Say why nothing could be recorded, when the scan already found out, and what else can make the calls.
    if (unrecorded.test(reason)) {
      const missing = missingReplay(a, reason);
      const prefix = missing && symbolId(missing) + ' could not be watched: ';
      const why = prefix && s.scan.notes.find((note) => note.startsWith(prefix));
      reason = reason.replace(/\.?$/, '.');
      if (why && prefix)
        reason +=
          ' The scan could not watch it: ' + why.slice(prefix.length).replace(/ \([^()]*\)$/, '') + '.';
      reason += ' A fast-replay.json driver can also make the calls (see docs/call-replay.md).';
    }
    const missing =
      /no replayable calls were recorded|unstable or unavailable original|inconclusive replay|incomplete observation|missing or partial write trace|insufficient whole-workload evidence|build did not refresh/i;
    a.result = { status: missing.test(reason) ? 'inconclusive' : 'rejected', reason };
    if (e instanceof MissingEdit) a.result.unchangedFile = e.file;
  } finally {
    // Both workers have exited. Only release the control and unpublished trial.
    for (const [path, id] of temporary) {
      try {
        checked(path);
        if (id.ino) await rm(path, { recursive: true, force: true, maxRetries: 3 });
      } catch {
        // A locked file must not invalidate the result or hide cancellation.
      }
    }
  }
  a.verifiedAt = new Date().toISOString();
  engine.progress(a.id + ' · ' + a.result.status + ' · ' + a.result.reason.split('\n')[0]);
  // Synchronous work can outlast the timer without yielding to the event loop.
  if (engine.budgetDeadline !== undefined) {
    try {
      checkVerificationBudget(engine);
    } catch (error) {
      const stopped =
        engine.budgetSignal?.aborted || error instanceof VerificationTimeout ? exhausted() : error;
      a.result =
        stopped instanceof VerificationBudgetStop
          ? { status: 'inconclusive', reason: stopped.message, budget: stopped.budget }
          : { status: 'inconclusive', reason: 'Verification stopped before the result could be saved.' };
      v.save(s);
      throw stopped;
    }
  }
  v.save(s);
}
