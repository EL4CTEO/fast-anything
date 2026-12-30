import type { Attempt, Plan, Choice, Command, Options, Progress, Session, View } from './model.js';
import type { Deadline } from './engine/state.js';
import type { Experiment } from './optimizer.js';
import { Vault, MissingEdit } from './workspace.js';
import { excerpt, missingEdit } from './engine/draft-context.js';
import { advise, question } from './advisor.js';
import { architecture } from './architecture.js';
import {
  wholeFile,
  artifactKeys,
  rebuildHint,
  checkKeys,
  missingReplay,
  searchKeys,
  symbolId,
  unrecorded,
} from './meta.js';
import { atomic, errorText, hash, launchEditor, nonce } from './system.js';
import {
  best,
  checkpoint,
  currentAttempt,
  elapsed,
  inherited,
  requestedGoal,
  select,
  quote,
  VerificationTimeout,
  verificationReply,
  visibleScan,
} from './engine/state.js';
import { brief, plan, targets } from './planner.js';
import { caps } from './limits.js';
import { checked } from './lazy.js';
import { confirmationRequired, startConfirmation, stopConfirmation } from './confirmation.js';
import { consistentReview } from './checks/binding.js';
import { copy } from './checkout.js';
import { searchCoverage } from './engine/coverage.js';
import { doctorView, historyView, languagesView } from './engine/overview.js';
import {
  editorExperiment,
  experiments,
  flexible,
  objective,
  queueSplits,
  rankedTradeoffs,
  recombine,
  sameObjective,
  searchSettings,
  splitTrial,
  resumeOptions,
} from './optimizer.js';
import { existsSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { explainTradeoffs } from './decision.js';
import { focusContext } from './insights.js';
import { guide } from './guidance.js';
import { join } from 'node:path';
import { assertWholeVerify, notFor, ProblemError, unsupported } from './problems.js';
import { language, projectFiles, protectedSource, sourceSpelling } from './languages.js';
import { action } from './commands.js';
import { rankWithMemory } from './performance-memory.js';
import { recipe } from './recipes.js';
import { report } from './report.js';
import type { Host } from './engine/state.js';
import {
  budgetOptions,
  budgetReason,
  budgetResult,
  estimateVerification,
  secondsLeft,
  VerificationBudgetStop,
  verificationPreflight,
  type VerificationBudget,
} from './engine/verification-budget.js';

export { best } from './engine/state.js';

export class Engine implements Host {
  readonly vault: Vault;
  readonly progress: Progress;
  readonly signal?: AbortSignal;
  readonly budgetDeadline?: number;
  constructor(
    root: string,
    progress: Progress = () => {},
    signal?: AbortSignal,
    inventory = false,
    budgetDeadline?: number,
    readonly budgetSignal?: AbortSignal,
  ) {
    this.budgetDeadline = budgetDeadline;
    this.signal = signal;
    this.vault = new Vault(root, undefined, inventory);
    this.progress = progress;
  }
  async execute(command: Command, input: Options = {}): Promise<View> {
    try {
      return await this.run(command, input);
    } catch (error) {
      // Name the person's own files, not the private copy the command ran in.
      if (error instanceof Error && typeof error.message === 'string') {
        const own = this.vault.own(error.message);
        if (own !== error.message)
          try {
            error.message = own;
          } catch {
            // a read-only message stays as it is
          }
      }
      throw error;
    }
  }
  private async run(command: Command, input: Options = {}): Promise<View> {
    this.signal?.throwIfAborted();
    if (input.edits !== undefined && command !== 'verify') throw new Error(notFor(command, 'edits'));
    if (input.lines !== undefined && command !== 'context') throw new Error(notFor(command, 'lines'));
    if (command === 'verify' && input.whole) {
      assertWholeVerify(input);
    } else if (
      (input.edits !== undefined || input.lines !== undefined) &&
      (!input.session || !input.attempt)
    )
      throw new Error('Name both the session and attempt returned by prepare for draft edits or lines.');
    if (command === 'verify' && input.confirm && (!input.session || (!input.whole && !input.attempt)))
      throw new Error(
        'Use verify --confirm with a session and an explicit attempt or whole-command edit, or use optimize --confirm.',
      );
    if (
      command !== 'optimize' &&
      Object.keys(input).some((k) => searchKeys.has(k) && !(command === 'verify' && k === 'confirm'))
    )
      throw new Error(
        'Use --objectives, --no-memory and --autonomous with optimize. Confirmation requires optimize or verify.',
      );
    if (command === 'check') {
      const { runChecks } = await import('./checks/index.js');
      return guide(
        await runChecks(this.vault, input, this.signal, (kind, args, label) => {
          const step = new Engine(
            this.vault.root,
            (text) => this.progress(label + ' · ' + text),
            this.signal,
          );
          // A plan holds the writer lock across all runtime checks. Size audits
          // are read-only and use the same path as an individual CLI invocation.
          return kind === 'size' ? step.execute(kind, args) : step.perform(kind, args, undefined, true);
        }),
      );
    }
    if (
      Object.keys(input).some(
        (key) => checkKeys.has(key) && (command !== 'optimize' || !['checks', 'planHash'].includes(key)),
      )
    )
      throw new Error('Use --checks, --only, --dry-run or --plan-hash with check.');
    const artifactGoal = input.goal === 'size' || input.goal === 'cost';
    const isArtifact = command === 'size' || (command === 'optimize' && artifactGoal);
    if (isArtifact) {
      const clean = checked(input);
      if (command === 'size' && clean.goal)
        throw new Error('Use size to measure, or optimize --goal size|cost to create copies.');
      for (const [key, value] of Object.entries(clean)) {
        if (value !== undefined && key !== 'goal' && !artifactKeys.has(key))
          throw new Error('Artifact checks do not run project commands. Remove the ' + key + ' option.');
      }
      const { analyzeSize } = await import('./size/index.js');
      const run = async () => ({
        action: command,
        size: await analyzeSize(this.vault, clean, this.progress, this.signal),
      });
      return guide(await (command === 'size' ? run() : this.measure(run)));
    }
    if (artifactGoal || Object.entries(input).some(([k, v]) => v !== undefined && artifactKeys.has(k)))
      throw new Error('Use size --artifact PATH or optimize --goal size|cost --artifact PATH.');
    if ((command === 'verify' || command === 'go') && input.budget !== undefined) {
      const clean = checked(input);
      const deadline = performance.now() + clean.budget! * 1000;
      const timer = AbortSignal.timeout(clean.budget! * 1000);
      const signal = this.signal ? AbortSignal.any([this.signal, timer]) : timer;
      const timed = new Engine(this.vault.root, this.progress, signal, false, deadline, timer);
      try {
        const view = await timed.perform(command, clean);
        this.signal?.throwIfAborted();
        return guide(view);
      } catch (error) {
        this.signal?.throwIfAborted();
        if (!timer.aborted && !(error instanceof VerificationTimeout)) throw error;
        return {
          action: command,
          session: clean.session,
          outcome: 'inconclusive',
          summary: 'Time budget exhausted. Inspect saved status before retrying. No winner inferred.',
          ...(clean.session
            ? {
                actions: [
                  action('status', 'Check the saved trial before retrying', { session: clean.session }),
                ],
              }
            : {}),
        };
      }
    }
    if (command === 'optimize') {
      const clean = checked(input);
      if (clean.objectives) {
        if (clean.goal && clean.goal !== clean.objectives[0])
          throw new Error('The first entry of --objectives must match --goal.');
        clean.goal = clean.objectives[0]!;
      }
      if (clean.autonomous) clean.deep = true;
      const search = searchSettings(clean);
      if (clean.checks !== undefined || clean.planHash !== undefined) {
        const { pinReview } = await import('./checks/plan.js');
        search.reviewPlan = pinReview(this.vault.root, clean);
      }
      const timer = new AbortController();
      const handle = setTimeout(() => timer.abort(), search.budget * 1000);
      handle.unref();
      const clock = { start: performance.now(), timer, search, user: this.signal };
      const timed = new Engine(
        this.vault.root,
        this.progress,
        this.signal ? AbortSignal.any([this.signal, timer.signal]) : timer.signal,
        false,
        clean.budget === undefined ? undefined : clock.start + search.budget * 1000,
        timer.signal,
      );
      try {
        return guide(await timed.perform(command, clean, clock));
      } catch (error) {
        this.signal?.throwIfAborted();
        if (!timer.signal.aborted || search.stop !== 'running') throw error;
        search.elapsed = elapsed(clock);
        search.stop = 'budget';
        return guide({ action: command, search });
      } finally {
        clearTimeout(handle);
      }
    }
    return guide(await this.perform(command, input));
  }
  private async measure(run: () => Promise<View>, locked = false): Promise<View> {
    const save = async () => {
      const result = await run();
      try {
        const { record } = await import('./studio.js');
        record(this.vault, result);
      } catch {
        this.progress('Could not save this measurement to Studio.');
      }
      return result;
    };
    return locked ? save() : this.vault.locked(save);
  }
  private async perform(command: Command, input: Options, clock?: Deadline, locked = false): Promise<View> {
    const measure = (run: () => Promise<View>) => this.measure(run, locked);
    const o = checked(input),
      v = this.vault;
    if (!clock && (o.deep || (o.budget && !['noise', 'go', 'verify'].includes(command))))
      throw new Error('Use --deep and --budget with optimize.');
    if (o.noiseRounds !== undefined && command !== 'noise') throw new Error('Use --rounds N with noise.');
    const regression = command === 'guard' || command === 'investigate';
    const limits = caps(o);
    if (
      Object.keys(limits).length &&
      !['resources', 'optimize', 'go', 'prepare', 'verify', 'plan'].includes(command)
    )
      throw new Error('Use resource limits with resources, optimize, go, prepare, verify or plan.');
    if (o.goal && !regression && !['optimize', 'go', 'prepare', 'verify', 'plan'].includes(command))
      throw new Error('Use --goal with optimize, go, prepare, verify, guard, investigate or plan.');
    if (o.resident !== undefined && command !== 'leaks')
      throw new Error('Use --resident with leaks and a local HTTP scenario.');
    if (o.language && command !== 'languages') throw new Error('Use --language only with languages.');
    if ((o.before || o.after || o.force) && command !== 'compare')
      throw new Error('Use two session IDs and --force with compare.');
    if (o.profile && command !== 'report') throw new Error('Use --profile with report.');
    if (command === 'leaks') {
      const { runLeaks } = await import('./leaks/index.js');
      return measure(async () => ({
        action: command,
        leaks: await runLeaks(v, o, this.progress, this.signal),
      }));
    }
    if (o.inputs) {
      if (
        !o.focus ||
        !o.argv?.length ||
        o.quick ||
        o.profileCommand ||
        o.script ||
        o.workload ||
        o.workspace
      )
        throw new Error(
          'Use --inputs FILE with --focus SOURCE and a command after --, without another workload or profiler.',
        );
      o.inputs = o.inputs.replaceAll('\\', '/').replace(/^(\.\/)+/, '');
      o.focus = o.focus.replaceAll('\\', '/').replace(/^(\.\/)+/, '');
      o.calls = true;
    }
    if (o.calls && (!['scan', 'go', 'optimize'].includes(command) || o.whole || o.scenario || o.session))
      throw new Error('Use --calls with a new scan, go or optimize, without --scenario or --whole.');
    if (!regression && o.slowdown !== undefined && objective(o).slowdown === undefined)
      throw new Error('Use --max-slowdown with guard, investigate or --goal memory, cpu, gpu or vram.');
    if (!regression && (o.base || o.head || o.steps || o.timeout || o.growth !== undefined))
      throw new Error('Git comparison options require guard or investigate.');
    if (o.steps && command !== 'investigate') throw new Error('Use --steps with investigate.');
    if (command === 'studio') {
      if (Object.keys(o).length) throw new Error('Use studio --cwd PATH without a workload.');
      const { studio } = await import('./studio.js');
      const dashboard = studio(v);
      return { action: command, studio: dashboard, message: 'Dashboard saved to ' + dashboard.path };
    }
    if (command === 'service') {
      if (Object.keys(o).some((k) => k !== 'scenario'))
        throw new Error('Use service with --scenario PATH or fast-service.json.');
      const { runService } = await import('./service/index.js');
      return measure(async () => ({
        action: command,
        service: await runService(v.root, {
          scenario: o.scenario,
          signal: this.signal,
          progress: this.progress,
        }),
      }));
    }
    if (o.scenario) {
      if (!regression && !['scan', 'go', 'optimize', 'resources'].includes(command))
        throw new Error(
          'Use --scenario with service, leaks, resources, scan, go, optimize, guard or investigate.',
        );
      if (o.argv || o.script || o.workload || o.workspace || o.profileCommand || o.session || o.quick)
        throw new Error('Use --scenario without another workload, profiler or session.');
      const { serviceDriver } = await import('./service/index.js');
      o.argv = serviceDriver(o.scenario);
      if (!regression) o.whole = true;
    }
    if (o.sizes && command !== 'scale') throw new Error('Use --sizes with scale.');
    if (command === 'scale') {
      for (const key of Object.keys(o))
        if (!['argv', 'sizes', 'noInfer'].includes(key)) throw new Error(unsupported('scale', key));
      // Refuse a bad request before the project lock or a snapshot exists.
      const { scaleRequest } = await import('./scale.js');
      const { argv, sizes } = scaleRequest(o);
      return measure(async () =>
        (await import('./engine/scanning.js')).scale(this, argv, sizes, o.noInfer),
      );
    }
    if (command === 'noise') {
      const { measureNoise } = await import('./noise.js');
      return measure(async () => ({
        action: command,
        noise: await measureNoise(v, o, this.progress, this.signal),
      }));
    }
    if (command === 'resources') {
      const { measureResources } = await import('./resources.js');
      return measure(async () => ({
        action: command,
        resources: await measureResources(v, o, this.progress, this.signal),
      }));
    }
    if (regression) {
      const allowed = new Set([
        'base',
        'head',
        'steps',
        'timeout',
        'slowdown',
        'goal',
        'growth',
        'runs',
        'scenario',
        'argv',
        'workload',
        'script',
        'workspace',
        'noInfer',
        'test',
        'build',
      ]);
      for (const key of Object.keys(o)) if (!allowed.has(key)) throw new Error(notFor(command, key));
      const { runRegression } = await import('./regression/index.js');
      return measure(async () => ({
        action: command,
        regression: await runRegression(v.root, command, o, this.progress, this.signal),
      }));
    }
    if (o.quick && ((command !== 'scan' && !clock) || o.session || o.whole || o.profileCommand))
      throw new Error('--quick requires a Python, JavaScript or TypeScript scan');
    if (command === 'inspect') {
      const { inspectProject } = await import('./ts/project.js');
      const project = inspectProject(v.root);
      const checkPlan = existsSync(join(v.root, 'fast-checks.json')) ? 'fast-checks.json' : undefined;
      return { action: command, root: v.root, project, checkPlan };
    }
    if (command === 'languages') return languagesView(v.root, o.language);
    if (command === 'doctor') return doctorView(v.root, this.progress, this.signal);
    if (command === 'compare') {
      // Reads saved sessions only. It needs no lock and runs no project code.
      const { compareSessions } = await import('./compare.js');
      return { action: command, compare: compareSessions(v, o) };
    }
    if (command === 'history') return historyView(v);
    if (command === 'init') {
      const path = join(v.root, 'fast.toml');
      if (existsSync(path)) throw new Error('fast.toml already exists. Review it with fast inspect.');
      const { execution, configText } = await import('./ts/project.js');
      writeFileSync(path, configText(execution(v.root, o, true)), { flag: 'wx' });
      return { action: command, message: 'Created fast.toml in this project.' };
    }
    // Session metadata is replaced atomically. A person can inspect the last
    // saved measurement while an agent is verifying a separate trial.
    const readOnly = command === 'status' || command === 'context' || (command === 'plan' && !o.agent);
    const work = () => this.work(command, o, readOnly, clock);
    return readOnly ? work() : v.locked(work);
  }
  /** The commands that start a session or go on with a saved one. */
  private async work(command: Command, o: Options, readOnly: boolean, clock?: Deadline): Promise<View> {
    const v = this.vault;
    if (o.whole && o.profileCommand) throw new Error('Choose --whole or --profile-command');
    if (o.target && o.mode === 'native') throw new Error('--target cannot be combined with --native');
    if (o.workload && o.argv?.length) throw new Error('Pass a named workload or an argv');
    const isNew = command === 'scan' || ((command === 'go' || command === 'optimize') && !o.session);
    if (isNew && o.session) throw new Error('Scanning starts a new session');
    if (
      !isNew &&
      (o.argv?.length ||
        o.workload ||
        o.test ||
        (o.whole && command !== 'verify') ||
        o.profileCommand ||
        o.workspace ||
        o.script ||
        o.noInfer)
    )
      throw new Error('Change workload or checks by starting a new scan');
    const busy = readOnly && v.hasWriter();
    if (busy && command === 'status' && !o.session && !v.list().length)
      return { action: command, busy: true };
    const pin = clock?.search.reviewPlan;
    const s = isNew ? await (await import('./engine/scanning.js')).scan(this, o, pin) : v.load(o.session);
    if (s.delivery && !['undo', 'status', 'report', 'context', 'diff'].includes(command))
      throw new Error(
        'An interrupted file update needs recovery. Review status and run undo for this session.',
      );
    const previousReview = s.reviewPlan;
    if (
      !s.objective &&
      !s.search &&
      (s.request.goal || s.request.gain !== undefined || Object.keys(caps(s.request)).length)
    )
      s.objective = inherited(s);
    const state = v.dir(s.id),
      base = join(state, 'base');
    const planning = ['prepare', 'go', 'optimize', 'verify'].includes(command);
    if (planning && (s.execution?.prebuilt || s.scan.prebuilt))
      throw new ProblemError(
        'rebuild_required',
        (s.execution?.prebuilt ?? 'The executable') +
          ' was built before the scan, so an edit cannot reach it. ' +
          rebuildHint,
      );
    if (planning && !consistentReview(s))
      throw new Error('The saved check plan is inconsistent. Start a new scan.');
    if (planning && (s.reviewPlan || pin)) {
      const { assertReview } = await import('./checks/plan.js');
      if (
        pin &&
        s.reviewPlan &&
        (pin.planHash !== s.reviewPlan.planHash || pin.checks !== s.reviewPlan.checks)
      )
        throw new Error('Change the reviewed check plan by starting a new scan.');
      const expected = s.reviewPlan ?? pin!;
      assertReview(v.root, expected);
      assertReview(base, expected);
      s.reviewPlan = expected;
      if (clock) clock.search.reviewPlan = expected;
    }
    // Delivery and verification have already saved their outcome. A report that
    // cannot be replaced must not make a completed change look unsuccessful.
    const refreshReport = () => {
      try {
        report(s, state, best(s)?.id);
      } catch {
        return (
          'The session was saved, but the report could not be updated. Retry with fast report --session ' +
          s.id
        );
      }
    };
    const reply = (details: Partial<View> = {}): View => {
      const tradeoffs = s.delivery ? undefined : rankedTradeoffs(s);
      const decision = tradeoffs && explainTradeoffs(tradeoffs, s.attempts, s.search);
      return {
        action: command,
        session: s.id,
        ...(busy ? { busy: true } : {}),
        ...(s.request.scenario ? { scenario: s.request.scenario } : {}),
        delivery: s.delivery,
        applied: s.applied,
        undone: s.undone,
        winner: s.delivery ? undefined : tradeoffs ? tradeoffs.preferred : best(s)?.id,
        ...(s.currentAttempt ? { currentAttempt: s.currentAttempt } : {}),
        ...(['scan', 'status', 'go', 'plan', 'context', 'optimize', 'report'].includes(command)
          ? { architecture: architecture(s.scan) }
          : {}),
        ...(s.reviewPlan ? { reviewPlan: s.reviewPlan } : {}),
        ...(tradeoffs ? { tradeoffs, decision } : {}),
        ...(s.objective ? { objective: s.objective } : {}),
        ...(s.confirmation ? { confirmation: s.confirmation } : {}),
        ...(['scan', 'status', 'go', 'optimize'].includes(command) ? { execution: s.execution } : {}),
        ...(['status', 'optimize', 'report'].includes(command) && s.search ? { search: s.search } : {}),
        ...details,
      };
    };
    if (command === 'scan') return reply({ scan: visibleScan(s.scan, base, s.execution?.argv) });
    if (command === 'context') {
      if (o.lines) {
        if (busy) throw new Error('A writer is active. Retry the draft read when it finishes.');
        const a = select(s, o.attempt);
        return reply({ draftSource: await excerpt(v, s, a, o.lines, o.focus) });
      }
      if (o.attempt && o.focus) throw new Error('Choose --focus or --attempt for context.');
      const attempt = o.attempt ? select(s, o.attempt) : undefined;
      const context = focusContext(s.scan, attempt ? symbolId(attempt.focus) : o.focus);
      const flags = attempt?.result?.replay?.buildFlags;
      if (flags?.length)
        context.constraints.push('The replay restored these build flags · ' + flags.join(', ') + '.');
      quote(base, [context.opportunity]);
      return reply({ context });
    }
    if (command === 'status') {
      const current = currentAttempt(s);
      const unchanged = current?.result?.unchangedFile;
      const workspace = current && join(state, current.id, 'edit');
      return reply({
        scan: visibleScan(s.scan, base, s.execution?.argv),
        attempts: s.attempts,
        ...(!busy &&
        workspace &&
        existsSync(workspace) &&
        (!current.result || unchanged || current.result.budget) &&
        !best(s) &&
        !s.applied &&
        !s.delivery
          ? { workspace }
          : {}),
        ...(!busy && current && unchanged && !best(s) && !s.applied && !s.delivery
          ? { missingEdit: missingEdit(v, s, current, unchanged) }
          : {}),
        message: busy
          ? undefined
          : s.delivery
            ? 'Interrupted ' + s.delivery.operation + '. Use undo to restore the original files.'
            : s.applied
              ? 'Applied ' + s.applied
              : s.undone
                ? 'Undone ' + s.undone
                : undefined,
      });
    }
    if (command === 'report') {
      // Fail on a missing profile before writing anything.
      const profile = o.profile && (await import('./profile.js')).writeProfile(s, state, o.profile);
      return reply({
        attempts: s.attempts,
        report: report(s, state, best(s)?.id),
        ...(profile ? { profile } : {}),
      });
    }
    if (command === 'diff') {
      const a = select(s, o.attempt ?? s.delivery?.attempt ?? best(s)?.id);
      let patch: string;
      try {
        patch = a.patch
          ? readFileSync(join(state, a.id, 'change.patch'), 'utf8')
          : v.patch(s, a, targets(base).find((t) => t.language === a.choice.language)?.extension).patch;
      } catch (error) {
        if (!(error instanceof MissingEdit) || s.applied || s.delivery) throw error;
        return reply({
          attempt: a,
          workspace: join(state, a.id, 'edit'),
          missingEdit: missingEdit(v, s, a, error.file),
        });
      }
      if (a.patch && hash(patch) !== a.patch) throw new Error('Saved patch changed. Verify again.');
      let draftChanged = false;
      if (a.patch && existsSync(join(state, a.id, 'edit'))) {
        try {
          const current = v.patch(
            s,
            a,
            targets(base).find((t) => t.language === a.choice.language)?.extension,
          );
          draftChanged = hash(current.patch) !== a.patch;
        } catch {
          draftChanged = true;
        }
      }
      return reply({ attempt: a, diff: patch, ...(draftChanged ? { draftChanged: true } : {}) });
    }
    if (command === 'apply' || command === 'undo') {
      const undo = command === 'undo';
      if (undo && !s.applied && !s.delivery)
        throw new Error('Nothing to undo: no change from this session is applied.');
      if (!undo && s.applied)
        throw new Error(
          'This change is already applied. Run fast undo to restore the original files first.',
        );
      const id = undo ? (s.delivery?.attempt ?? s.applied) : best(s)?.id;
      if (!id) throw new Error('No verified change to apply in this session.');
      if (o.attempt && o.attempt !== id)
        throw new Error(
          o.attempt +
            ' is not the verified change of this session. Only ' +
            id +
            ' can be ' +
            (undo ? 'undone.' : 'applied.'),
        );
      const a = select(s, id);
      if (!undo && s.reviewPlan) (await import('./checks/plan.js')).assertReview(v.root, s.reviewPlan);
      const hasReport = ['PROOF.md', 'report.html', 'report.json'].some((name) =>
        existsSync(join(state, name)),
      );
      try {
        v.deliver(s, a, undo);
      } catch (error) {
        if (s.delivery && hasReport) refreshReport();
        throw error;
      }
      const warning = hasReport ? refreshReport() : undefined;
      return reply({
        attempt: a,
        message:
          (undo ? 'Reverted ' : 'Applied ') +
          a.id +
          (a.build && !undo ? '\nRebuild after checkout with ' + a.build.join(' ') : '') +
          (warning ? '\n' + warning : ''),
      });
    }
    if (s.applied) throw new Error('Undo the applied attempt or start another scan');
    // Reusing a session must not let a previous winner qualify for a new
    // objective or for an incompatible slowdown limit.
    const selectGoal = (next: NonNullable<Session['objective']>) => {
      const current = inherited(s);
      if (s.objectives && next.goal !== s.objectives[0])
        throw new Error('Use optimize --session with the new primary goal to start a new comparison.');
      if (!sameObjective(current, next)) {
        if (confirmationRequired(s)) {
          startConfirmation(s, o);
          s.confirmation!.status = 'no-winner';
        }
        s.comparison = [];
        s.search = undefined;
      }
      s.objective = next;
    };
    const make = async (choice: Choice, scope: Plan, workloadEdit = false) => {
      if (protectedSource(scope.focus.file))
        throw new Error('Choose an application source file outside test and configuration paths');
      const runtime = !workloadEdit
        ? s.scan.hot.find((h) => symbolId(h.symbol) === symbolId(scope.focus))?.runtime
        : undefined;
      // A cancelled checkout can have an edit folder but no saved attempt.
      // Leave any such folder untouched when creating another trial.
      let number = s.attempts.length + 1;
      while (existsSync(join(state, 'a' + number)) || s.attempts.some((a) => a.id === 'a' + number))
        number++;
      const a: Attempt = {
        id: 'a' + number,
        objective: s.objective,
        ...(s.reviewPlan ? { reviewPlan: s.reviewPlan } : {}),
        implementation: 'custom',
        ...(workloadEdit ? { workloadEdit: true as const } : {}),
        focus: scope.focus,
        additional: scope.additional,
        choice,
        runtime,
      };
      const dir = join(state, a.id),
        workspace = join(dir, 'edit');
      mkdirSync(dir, { mode: 0o700 });
      if (!workloadEdit) {
        const start = performance.now();
        await copy(v, s, workspace, this.progress, this.signal, 'draft');
        (s.scan.verificationCosts ??= {}).draft = (performance.now() - start) / 1000;
      }
      const task = brief(s, a);
      atomic(join(dir, 'TASK.md'), task);
      s.attempts.push(a);
      delete s.undone;
      s.currentAttempt = a.id;
      if (!confirmationRequired(s)) s.comparison?.push(a.id);
      // A fresh whole-command draft and its confirmation policy are saved
      // together below, before any user-supplied edits are attempted.
      if (!workloadEdit) v.save(s);
      return { a, workspace, task, dir };
    };
    if (command === 'verify') {
      const { editDraft, materializeDraft, pendingDraft, stageDraft } = await import('./engine/draft.js');
      // The profiler's focus is evidence, not an edit boundary. Only an explicit
      // whole-command request can open a fresh file-scoped draft.
      if (o.whole) {
        if (s.request.calls || s.request.inputs || s.request.scenario || s.scan.callReplay)
          throw new Error(
            'This session requires call replay or a scenario. Keep its original trial scope.',
          );
        const wanted = [...new Set(o.edits!.map((e) => sourceSpelling(e.file)))];
        const files = projectFiles(
          base,
          wanted,
          [
            s.scan.profileArgv,
            s.request.argv,
            s.execution?.argv,
            s.execution?.test,
            s.request.test,
            s.execution?.build,
            s.execution?.typecheck,
          ],
          true,
        );
        const [focus, ...rest] = files.map((file) => ({ file, name: wholeFile, line: 1 }));
        const reason = 'Check all changed application files together against the original workload.';
        const choice: Choice = {
          kind: 'local',
          language: language(focus!.file),
          strategy: 'algorithm',
          available: true,
          reason,
        };
        const draft = await make(
          choice,
          {
            mode: 'native',
            focus: focus!,
            additional: rest.length ? rest.map((focus) => ({ focus })) : undefined,
            choices: [choice],
            share: 0,
            reason,
            warnings: [],
          },
          true,
        );
        stageDraft(v, s, draft.a, o.edits!);
        o.attempt = draft.a.id;
      }
      const a = select(s, o.attempt);
      if (o.build !== undefined && a.choice.kind !== 'port')
        throw new ProblemError(
          'port_build_only',
          'The verify build field belongs to an existing port attempt.',
        );
      s.currentAttempt = a.id;
      if (a.implementation === 'builtin' && !a.patch) a.implementation = 'custom';
      if (s.reviewPlan) a.reviewPlan = s.reviewPlan;
      const prior = a.result?.timing;
      const current = inherited(s);
      const previous =
        a.objective ??
        (prior?.goal ? objective({ goal: prior.goal, slowdown: prior.maxSlowdown }) : current);
      // Retain the historical single goal on a deliberate recheck, while
      // honoring current ceilings, slowdown allowances and multi-goal criteria.
      const active = s.objectives || current.goal === previous.goal ? current : previous;
      selectGoal(
        requestedGoal(
          { ...caps(previous), ...active, ...caps(current) },
          { ...o, gain: o.gain ?? current.gain },
        ),
      );
      a.objective = s.objective;
      // Persist the gate before editing. A stale replacement or interrupted
      // checkout must never silently turn a retry into a single comparison.
      startConfirmation(s, o);
      if (!s.confirmation && s.comparison && !s.comparison.includes(a.id)) s.comparison = [a.id];
      if (o.whole || s.confirmation) v.save(s);
      let warning: string | undefined;
      let budget: VerificationBudget | undefined;
      const checkout = join(state, a.id, 'edit');
      try {
        if (o.edits && !o.whole && !pendingDraft(v, s, a)) {
          if (!this.budgetSignal?.aborted) this.signal?.throwIfAborted();
          editDraft(v, s, a, o.edits);
        }
        if (pendingDraft(v, s, a)) {
          verificationPreflight(this.budgetDeadline, s.scan, { ...budgetOptions(s, a, o), draft: true });
          await materializeDraft(this, s, a);
          if (o.edits && !o.whole) editDraft(v, s, a, o.edits);
        }
        const { verify } = await import('./engine/verification.js');
        await verify(this, s, a, o);
        if (s.confirmation) {
          const { confirmSelection } = await import('./engine/confirmation.js');
          await confirmSelection(this, s, [a], o);
        }
      } catch (error) {
        if (
          !(error instanceof VerificationBudgetStop) &&
          !this.budgetSignal?.aborted &&
          !(error instanceof VerificationTimeout)
        )
          throw error;
        const estimate = estimateVerification(s.scan, {
          ...budgetOptions(s, a, o),
          draft: !!pendingDraft(v, s, a),
        });
        budget = budgetResult(
          error instanceof VerificationBudgetStop ? error.budget.status : 'exhausted',
          estimate,
          this.budgetDeadline === undefined ? 0 : secondsLeft(this.budgetDeadline),
        );
        if (budget.status === 'exhausted' && o.budget)
          budget.minimumSeconds = Math.max(budget.minimumSeconds, Math.ceil(o.budget * 1.25) + 1);
        if (a.result?.status !== 'keep' || s.confirmation) {
          if (a.result && !a.result.budget) {
            (a.previous ??= []).push({
              at: a.verifiedAt,
              patch: a.patch,
              result: a.result,
              implementation: a.implementation,
            });
          }
          delete a.verifiedAt;
          a.result = { status: 'inconclusive', reason: budgetReason(budget), budget };
          if (o.build && a.choice.kind === 'port') a.build = o.build;
        }
        if (s.confirmation?.status === 'pending') {
          s.confirmation.status = 'inconclusive';
          s.confirmation.reason = budgetReason(budget);
        }
        v.save(s);
      } finally {
        if (s.confirmation) {
          stopConfirmation(s);
          v.save(s);
        }
        if (!budget) warning = refreshReport();
      }
      const { argv, workload, script, workspace, noInfer } = s.request;
      const view = reply({
        attempt: a,
        ...(budget
          ? { budget, winner: undefined, ...(existsSync(checkout) ? { workspace: checkout } : {}) }
          : {}),
        ...(a.result?.unchangedFile
          ? {
              workspace: join(state, a.id, 'edit'),
              missingEdit: missingEdit(v, s, a, a.result.unchangedFile),
            }
          : {}),
        ...(warning ? { message: warning } : {}),
        // Calls that were never recorded cannot be replayed again. The whole command can still be compared.
        ...(unrecorded.test(a.result?.reason ?? '')
          ? { rerun: { argv, workload, script, workspace, noInfer } }
          : {}),
      });
      return verificationReply(s, view);
    }
    const current = inherited(s);
    const desired = requestedGoal(current, o);
    const opts = { ...resumeOptions(s.request, o, s.scan), ...desired, slowdown: desired.slowdown };
    let p = plan(s.scan, base, opts);
    const shouldAsk =
      command === 'plan' || (command === 'go' && (o.agent === 'codex' || o.agent === 'claude'));
    if (o.agent && shouldAsk && !o.strategy && p.choices.filter((c) => c.available).length > 1) {
      this.progress('Reviewing the measured hotspot with ' + o.agent);
      const audit = join(state, 'advice-' + nonce());
      await copy(v, s, audit, this.progress, this.signal, 'draft');
      const reply = await launchEditor(o.agent, audit, question(p, s.scan), state, true, this.signal);
      try {
        p = advise(p, reply);
      } catch (e) {
        p.warnings.push(
          'No valid agent recommendation. Using the local ranking. ' + errorText(e).slice(0, 100),
        );
      }
    }
    if (command === 'plan')
      return reply({
        plan: p,
        // Preview only. Forward the intended goal to the review actions
        // without replacing the session's last measured objective.
        ...(o.goal || o.gain !== undefined || Object.keys(caps(o)).length ? { objective: desired } : {}),
      });
    const choices = p.choices.filter((c) => !opts.strategy || opts.strategy === c.strategy);
    if (!choices.length) throw new Error('Strategy unavailable for this focus');
    if (command === 'prepare') {
      selectGoal(desired);
      const { a, workspace, task } = await make(choices[0]!, p);
      return reply({
        attempt: a,
        workspace,
        brief: task,
      });
    }
    const initial = s.attempts.length;
    const requiredBefore = confirmationRequired(s);
    const priorConfirmationRuns = s.confirmation?.runs;
    const priorAxes = s.objectives ?? s.search?.objectives;
    // A forced target can never inherit a winner from a previous run.
    s.comparison = [];
    s.objective = desired;
    if (clock && !o.objectives && !o.goal && s.objectives) clock.search.objectives = s.objectives;
    if (clock || (o.goal && o.goal !== s.objectives?.[0])) s.objectives = clock?.search.objectives;
    s.search = clock && Object.assign(clock.search, desired);
    if (requiredBefore || o.confirm) {
      startConfirmation(s, { ...o, confirm: true });
      if (!requiredBefore) v.save(s);
    }
    // A retry cancelled before the first checkout must not replace the
    // earlier search or its report. Changed criteria invalidate old wins.
    const unchanged =
      !isNew &&
      requiredBefore === !!s.confirmation &&
      priorConfirmationRuns === s.confirmation?.runs &&
      previousReview === s.reviewPlan &&
      sameObjective(current, desired) &&
      priorAxes?.join(',') === s.objectives?.join(',');
    const noNewTrial = () => unchanged && s.attempts.length === initial;
    s.memoryEligible = !!clock && isNew && !o.noMemory && flexible(opts, p);
    let todo: Partial<View> = {};
    let candidates = choices.filter((c) => c.available);
    if (!o.agent && p.additional?.length && p.additional.some((x) => !x.rewrite))
      candidates = candidates.slice(0, 1);
    else if (!o.agent && (/\.[cm]?[jt]sx?$/i.test(p.focus.file) || candidates.some((c) => c.rewrite))) {
      const local = candidates.filter((c) => c.rewrite);
      candidates = local.length ? local : candidates.slice(0, 1);
    }
    const selection = candidates.slice(0, o.limit ?? 3);
    if (p.mode === 'auto' && selection.length >= 2) {
      for (const kind of ['local', 'port']) {
        const alternative = candidates.find((c) => c.kind === kind);
        if (alternative && !selection.some((c) => c.kind === kind))
          selection[selection.length - 1] = alternative;
      }
    }
    let queue: Experiment[] = clock
      ? experiments(
          s.scan,
          base,
          {
            ...opts,
            deep: clock.search.deep,
            autonomous: clock.search.autonomous,
            limit: clock.search.limit,
          },
          p,
        )
      : selection.map((choice) => ({ choice, plan: p }));
    const tried: Experiment[] = [];
    const search = clock?.search;
    const planned =
      search?.autonomous && !o.agent && s.scan.level === 'replay' && !s.scan.callReplay
        ? queue.map((t) => t.plan)
        : undefined;
    let reserve = 0;
    let reserved = false;
    if (search) {
      search.available = queue.length;
      if (isNew && !o.noMemory) {
        const order = rankWithMemory(v, s, queue);
        queue = order.queue;
        if (order.memory) search.memory = order.memory;
      }
    }
    try {
      while (queue.length && (!search || tried.length < search.limit)) {
        checkpoint(clock);
        this.signal?.throwIfAborted();
        // After the first success, leave room for a fresh comparison. The
        // deadline still covers both stages, even if the second takes longer.
        if (clock && reserve && clock.search.budget - elapsed(clock) < 2 * reserve) {
          reserved = true;
          break;
        }
        const started = performance.now();
        const trial = queue.shift()!;
        tried.push(trial);
        const { choice } = trial;
        this.progress('Preparing ' + choice.strategy + ' · ' + choice.language);
        const { a, workspace, task, dir } = await make(choice, trial.plan);
        checkpoint(clock);
        const prepared = o.agent || (await recipe(workspace, a));
        checkpoint(clock);
        if (!prepared && choice.kind === 'port' && p.mode === 'auto' && todo.workspace) {
          // Writing a port by hand is a choice for the user, who has not made it.
          s.attempts = s.attempts.filter((x) => x !== a);
          s.comparison = s.comparison?.filter((id) => id !== a.id);
          s.currentAttempt = todo.attempt?.id;
          rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
          v.save(s);
          continue;
        }
        if (!prepared) {
          if (!todo.workspace) todo = { workspace, brief: task, attempt: a };
          if (choice.kind === 'port' && queue.every((c) => c.choice.kind === 'port')) break;
          if (search && !o.target && !o.agent && !choice.rewrite && !a.focus.file.endsWith('.py')) break;
          continue;
        }
        a.implementation = o.agent ? 'editor' : 'builtin';
        if (search && clock) {
          search.tried++;
          search.elapsed = elapsed(clock);
          v.save(s);
        }
        const rounds = o.agent ? (o.rounds ?? 1) : 1;
        for (let i = 0; i < rounds; i++) {
          if (o.agent) {
            this.progress('Editor · ' + choice.strategy + ' · round ' + (i + 1));
            try {
              await launchEditor(
                o.agent,
                workspace,
                task + (i ? '\nPrevious check failed. ' + a.result?.reason : ''),
                dir,
                false,
                this.signal,
              );
            } catch (e) {
              this.signal?.throwIfAborted();
              a.result = { status: 'rejected', reason: errorText(e) };
              v.save(s);
              break;
            }
          }
          checkpoint(clock);
          const { verify } = await import('./engine/verification.js');
          await verify(this, s, a, o, clock);
          if (a.result?.status === 'keep') break;
        }
        if (s.confirmation && a.result?.status === 'keep') {
          const observed = a.result.timing?.samples.base.length ?? s.confirmation.runs;
          reserve = Math.max(
            reserve,
            ((performance.now() - started) / 1000) * Math.max(1, s.confirmation.runs / observed),
          );
        }
        const missing = a.result?.status === 'inconclusive' ? missingReplay(a, a.result.reason) : undefined;
        if (
          search?.autonomous &&
          flexible(opts, p) &&
          a.implementation === 'builtin' &&
          (a.result?.status === 'rejected' ||
            missing ||
            (a.result?.status === 'inconclusive' && unrecorded.test(a.result.reason))) &&
          s.scan.level === 'replay'
        ) {
          const halves = splitTrial(trial, queue, tried, missing);
          if (halves.length) {
            this.progress(
              missing
                ? 'Retrying the other edits without ' + symbolId(missing)
                : 'Trying smaller groups of edits',
            );
            queueSplits(queue, halves);
            search.available += halves.length;
            search.splitTrials = (search.splitTrials ?? 0) + halves.length;
          }
        }
        if (search?.deep && s.scan.level === 'replay' && !queue.length && flexible(opts, p)) {
          const extra = recombine(s.attempts.slice(initial), tried);
          if (extra) {
            queue.push(extra);
            search.available++;
          }
        }
      }
      if (s.confirmation) {
        const { confirmSelection } = await import('./engine/confirmation.js');
        await confirmSelection(this, s, s.attempts.slice(initial), o, clock);
        if (s.confirmation.attempt) todo = {};
      }
      if (search?.autonomous && !o.agent && !todo.workspace && !s.confirmation?.attempt && !best(s)) {
        checkpoint(clock);
        this.signal?.throwIfAborted();
        const next = editorExperiment(s.scan, base, opts, p);
        if (next) {
          this.progress('Preparing one scoped draft for review');
          const { a, workspace, task } = await make(next.choice, next.plan);
          todo = { workspace, brief: task, attempt: a };
        }
      }
      if (search)
        search.stop =
          (!search.tried || search.autonomous) && todo.workspace && !best(s)
            ? 'needs-edit'
            : reserved
              ? 'budget'
              : queue.length
                ? 'limit'
                : 'exhausted';
    } catch (error) {
      if (!clock && error instanceof VerificationBudgetStop) {
        const a = currentAttempt(s);
        if (!a) throw error;
        if (!a.result) a.result = { status: 'inconclusive', reason: error.message, budget: error.budget };
        v.save(s);
        return reply({ attempt: a, budget: error.budget, workspace: join(state, a.id, 'edit') });
      }
      if (!clock || !search || (!this.signal?.aborted && !(error instanceof VerificationBudgetStop)))
        throw error;
      search.stop =
        !clock.user?.aborted && (clock.timer.signal.aborted || error instanceof VerificationBudgetStop)
          ? 'budget'
          : 'cancelled';
      if (search.stop === 'cancelled') throw error;
      // Never start a checkout after the deadline. A completed draft can
      // still be returned when it was saved before the timer fired.
      const current = currentAttempt(s);
      if (current && !current.result && error instanceof VerificationBudgetStop)
        current.result = { status: 'inconclusive', reason: error.message, budget: error.budget };
      if (
        !todo.workspace &&
        !o.agent &&
        current &&
        !current.result &&
        current.implementation === 'custom' &&
        (s.comparison?.includes(current.id) || s.attempts.slice(initial).includes(current))
      ) {
        const dir = join(state, current.id);
        todo = {
          attempt: current,
          workspace: join(dir, 'edit'),
          brief: readFileSync(join(dir, 'TASK.md'), 'utf8'),
        };
      }
    } finally {
      stopConfirmation(s);
      // Keep the handed-off draft aligned with status and a bare verify.
      // Another locally prepared copy can be newer but unsuitable for this edit.
      if (todo.attempt && !best(s)) s.currentAttempt = todo.attempt.id;
      if (search && clock) {
        if (planned) search.coverage = searchCoverage(planned, s.attempts.slice(initial));
        search.elapsed = elapsed(clock);
        if (search.stop === 'running') search.stop = 'cancelled';
        if (!noNewTrial()) {
          v.save(s);
          // A cancelled search rethrows before the normal report is written.
          if (search.stop === 'cancelled') refreshReport();
        }
      } else if (todo.attempt || (s.confirmation && !noNewTrial())) v.save(s);
    }
    if (s.attempts.length === initial && search?.stop !== 'budget')
      throw new Error('No selected compiler on PATH. Use plan to inspect requirements.');
    const winner = best(s);
    return reply({
      scan: visibleScan(s.scan, base, s.execution?.argv),
      plan: p,
      attempts: clock ? s.attempts.slice(initial) : s.attempts,
      ...(!noNewTrial() ? { report: report(s, state, winner?.id) } : {}),
      ...(!winner ? todo : {}),
    });
  }
}
