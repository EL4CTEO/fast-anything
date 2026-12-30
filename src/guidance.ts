import { action, commandText } from './commands.js';
import { confirmationText } from './confirmation.js';
import type { Action, Command, Hot, Options, Outcome, View } from './model.js';
import {
  nothingToEdit,
  priorities,
  builtIn,
  outputWarnings,
  overshadowing,
  reach,
  opportunity,
} from './insights.js';
import {
  rebuildHint,
  verificationWarning,
  scopeId,
  subject,
  symbolId,
  uncertainTiming,
  unrecorded,
  wholeFile,
} from './meta.js';
import { benefit, quantity } from './measurements.js';
import { limitSummary } from './limits.js';
import { scaleSummary, steep, withSize } from './scale.js';
import { headline } from './compare.js';
import { noiseSummary } from './noise-report.js';
import { budgetReason } from './engine/verification-budget.js';

export function guide(view: View): View {
  const actions: Action[] = [];
  const { action: cmd, session, project, scan, plan, attempt, winner } = view;
  const list = view.attempts ?? (attempt ? [attempt] : []);
  const win = list.find((a) => a.id === winner);
  const selected =
    attempt ?? (view.currentAttempt ? list.find((a) => a.id === view.currentAttempt) : list.at(-1));
  const add = (name: Command, title: string, o: Options = {}) =>
    actions.push(action(name, title, { session, ...o }));
  const readDraft = (file: string) => {
    if (!selected || !session) return;
    const focus = [selected.focus, ...(selected.additional ?? []).map((h) => h.focus)].find(
      (t) => t.file === file,
    );
    if (!focus) return;
    const first = Math.max(1, (focus.line || 1) - 5);
    add('context', 'Read the trial source before editing', {
      attempt: selected.id,
      focus: file,
      lines: first + ':' + (first + 29),
    });
  };
  function done(outcome: Outcome, summary: string) {
    const checked =
      outcome === 'applied'
        ? list.find((a) => a.id === (view.applied ?? attempt?.id))
        : outcome === 'verified'
          ? win
          : undefined;
    const warning = verificationWarning(checked?.result);
    return {
      ...view,
      outcome,
      summary: warning ? summary + ' ' + warning : summary,
      actions,
      next: actions.length ? commandText(actions[0]!) : undefined,
    };
  }
  if (view.busy) {
    add('status', 'Refresh the saved status');
    if (scan?.opportunities?.length) add('context', 'Inspect the saved hotspot');
    return done(
      'running',
      session
        ? 'Another operation is running in this project. Showing saved evidence.'
        : 'The first measurement is running. No session has been saved yet.',
    );
  }
  const budget =
    view.budget ??
    (!winner && ['go', 'optimize', 'status', 'report', 'diff'].includes(cmd)
      ? selected?.result?.budget
      : undefined);
  if (budget && selected && !view.applied && !view.delivery) {
    view = { ...view, budget };
    if (cmd === 'verify' || cmd === 'go' || cmd === 'optimize') add('status', 'Inspect the saved trial');
    const retry = { attempt: selected.id, runs: budget.fixedRuns };
    if (budget.minimumSeconds <= 86_400)
      add('verify', 'Retry the saved edits with more time', { ...retry, budget: budget.minimumSeconds });
    add('verify', 'Manually verify the saved edits without a time budget', retry);
    return done(
      'inconclusive',
      budgetReason(budget) + ' Resume the saved trial without sending the edits again.',
    );
  }
  if (view.check) {
    const c = view.check;
    const reviewed = { checks: c.path, only: c.only, planHash: c.planHash };
    if (c.status === 'preview') {
      add(
        'check',
        c.runsCode ? 'Run the reviewed checks in a trusted project' : 'Check build size',
        reviewed,
      );
      return done('ready', c.summary);
    }
    for (const step of c.results.filter((r) => r.status !== 'pass').slice(0, 3))
      add('check', 'Review ' + step.id, { ...reviewed, only: step.id, dryRun: true });
    return done(c.status === 'pass' ? 'ok' : c.status === 'fail' ? 'rejected' : 'inconclusive', c.summary);
  }
  if (view.regression) {
    const { status, summary } = view.regression;
    return done(
      status === 'pass' ? 'ok' : status === 'inconclusive' ? 'inconclusive' : 'rejected',
      summary,
    );
  }
  if (view.size) {
    const r = view.size;
    const limit = r.budget && !r.budget.passed;
    if (r.goal === 'audit' && !r.baseline) {
      const c = r.cost;
      const opts: Options = {
        goal: 'size',
        artifact: r.artifact,
        maxBytes: r.budget?.limit,
        downloads: c?.downloads,
        pricePerGb: c?.pricePerGb,
        storagePerGb: c?.storagePerGb,
        months: c?.months,
        currency: c?.currency,
      };
      if (r.formats?.repack) add('optimize', 'Check lossless compression in a copy', opts);
      if (r.formats?.web) add('optimize', 'Check Brotli for web delivery', { ...opts, delivery: 'brotli' });
      if (r.formats?.web)
        add('optimize', 'Compare Brotli with on-demand gzip', {
          ...opts,
          delivery: 'brotli',
          baselineDelivery: 'gzip',
        });
    }
    if (r.goal !== 'audit') add('studio', 'View the size measurements');
    return done(
      limit ? 'rejected' : r.goal === 'audit' ? 'measured' : r.changed ? 'verified' : 'inconclusive',
      limit
        ? 'The byte budget was exceeded.'
        : r.goal === 'audit'
          ? 'Build size measured. No project code ran.'
          : r.changed
            ? 'Verified ' +
              r.changed +
              ' smaller ' +
              (r.changed === 1 ? 'copy' : 'copies') +
              '. Your project is unchanged.'
            : 'No verified saving. Your project is unchanged.',
    );
  }
  if (view.resources) {
    add('studio', 'View the resource measurements');
    const r = view.resources;
    if (r.limits)
      return done(
        r.limits.status === 'exceeded' ? 'rejected' : r.limits.status === 'pass' ? 'ok' : 'inconclusive',
        limitSummary(r.limits),
      );
    return done(
      'measured',
      'Checked the same output across ' +
        r.runs +
        ' runs. Median elapsed time was ' +
        quantity(r.seconds, 'seconds') +
        '.',
    );
  }
  if (view.scale) {
    const r = view.scale;
    const top = r.functions[0];
    const largest = r.sizes.at(-1)!;
    // The run at the largest size is the saved session. A fast-growing function can be planned from it.
    if (top && session && steep(top.label))
      add('plan', 'Compare changes for ' + top.id.split('::').at(-1), { focus: top.id });
    actions.push(
      action('scan', 'Profile the largest size in full', { argv: withSize(r.command, largest) }),
    );
    return done('measured', scaleSummary(r));
  }
  if (view.noise) {
    const r = view.noise;
    // A noisy machine cannot prove small gains: measure it again once it is quiet. Otherwise go on.
    if (r.rating === 'noisy')
      add('noise', 'Measure the noise again after closing other programs', r.selector);
    add('scan', 'Find where the time goes', r.selector);
    return done('measured', noiseSummary(r));
  }
  if (view.leaks) {
    add('studio', 'View the memory trend');
    const { status, reason } = view.leaks;
    return done(status === 'growth' ? 'rejected' : status === 'stable' ? 'ok' : 'inconclusive', reason);
  }
  if (view.service) {
    return done('measured', 'Measured the local service. Review latency and response checks.');
  }
  if (cmd === 'inspect' && project) {
    if (view.checkPlan) add('check', 'Preview the project checks', { dryRun: true });
    if (project.leaks) add('leaks', 'Check for retained memory growth');
    if (project.scenario) add('service', 'Measure the local HTTP scenario', { scenario: project.scenario });
    if (project.workloads.length) {
      for (const workload of project.workloads) add('scan', 'Measure ' + workload, { workload });
    } else if (project.benchmark) {
      add('scan', 'Measure the standalone benchmark', { argv: project.benchmark });
    } else if (project.suggestion) {
      const { script, workspace } = project.suggestion;
      add('scan', 'Measure the suggested benchmark', {
        script,
        workspace: workspace === '.' ? undefined : workspace,
      });
    } else
      for (const pkg of project.packages)
        for (const script of pkg.benchmarks) {
          if (actions.length < 10)
            add('scan', 'Measure ' + pkg.name + ' / ' + script, {
              script,
              workspace: pkg.dir === '.' ? undefined : pkg.dir,
            });
        }
    if (view.checkPlan)
      return done('ready', 'Found a performance check plan. Preview it before running project code.');
    if (!actions.length)
      return done(
        'needs-input',
        'Choose a command that finishes and exercises the part you want to speed up.',
      );
    return done(
      'ready',
      actions.length === 1 ? 'Found a workload you can measure.' : 'Choose one workload to measure.',
    );
  }
  if (cmd === 'history') {
    if (view.history?.[0]) add('status', 'Open the latest session', { session: view.history[0].id });
    else add('inspect', 'Find a workload');
    return done(
      'ok',
      view.history?.length ? 'Recent sessions for this project' : 'No sessions for this project yet.',
    );
  }
  if (view.compare) {
    const c = view.compare;
    if (c.focus)
      add('context', 'Explain ' + c.focus.split('::').slice(1).join('::'), {
        session: c.after.session,
        focus: c.focus,
      });
    // One scan per side is a reading. Only repeated runs give a verified answer,
    // for a slowdown and for a speedup.
    add(
      'guard',
      c.total.verdict === 'slower'
        ? 'Check for a regression with repeated runs'
        : c.total.verdict === 'faster'
          ? 'Verify the change with repeated runs'
          : 'Settle it with repeated runs',
      c.workload ? { workload: c.workload } : { argv: c.command },
    );
    // A stated change is still a reading of profiles; an unclear one already says so.
    return done(
      'measured',
      headline(c) + (c.total.verdict === 'unclear' ? '' : ' · a sign from the scans, not a proof'),
    );
  }
  if (cmd === 'init') {
    add('scan', 'Measure the configured workload');
    return done('ready', view.message ?? 'Created fast.toml.');
  }
  if (view.delivery && ['status', 'diff', 'report', 'context'].includes(cmd)) {
    // undo finds the interrupted attempt itself, and fast_undo takes no attempt.
    add('undo', 'Recover the original files');
    return done(
      'inconclusive',
      'Interrupted ' +
        view.delivery.operation +
        '. Run undo to recover the original files. Later edits are protected.',
    );
  }
  if (cmd === 'apply' || (cmd === 'status' && view.applied)) {
    add('undo', 'Restore the original files');
    return done(
      'applied',
      'Applied ' + (view.applied ?? attempt?.id) + '. You can undo it from this session.',
    );
  }
  if (cmd === 'undo' || (cmd === 'status' && view.undone)) {
    add('diff', 'Review the saved patch');
    return done('undone', 'Restored the original files for ' + (view.undone ?? attempt?.id) + '.');
  }
  if (view.missingEdit && selected) {
    const { file, projectChanged } = view.missingEdit;
    readDraft(file);
    add('verify', 'Supply edits or change the trial file first', { attempt: selected.id });
    add('status', 'Review the measured files before choosing another focus');
    return done(
      'needs-edit',
      file +
        ' is unchanged in the trial copy. ' +
        (projectChanged
          ? 'The project file differs from the original scan. No changes were imported. '
          : '') +
        'Read the draft and submit the intended change there. If the file is wrong, prepare a new focus.',
    );
  }
  if (view.draftSource) {
    const { attempt: id, editable, file, start, end, total } = view.draftSource;
    if (editable) add('verify', 'Supply edits or change the trial file first', { attempt: id });
    else add('diff', 'Review the saved patch', { attempt: id });
    if (end < total)
      add('context', 'Read the next lines', {
        attempt: id,
        focus: file,
        lines: end + 1 + ':' + Math.min(total, end + 1 + end - start),
      });
    return done('ok', 'Trial source ' + file + ' · lines ' + start + '–' + end + ' of ' + total + '.');
  }
  if (cmd === 'context' && view.context) {
    const { opportunity: selected } = view.context;
    const focus = symbolId(selected.focus);
    add('plan', 'Compare strategies for ' + selected.focus.name, { focus });
    if (selected.rewrite) add('go', 'Try the local edit in a copy', { focus, mode: 'native', limit: 1 });
    for (const other of view.context.alternatives.slice(0, 2))
      add('context', 'Inspect ' + other.focus.name, { focus: symbolId(other.focus) });
    return done('measured', selected.evidence);
  }
  if (cmd === 'plan' && plan) {
    const focus = scopeId(plan.focus);
    const first = plan.choices.find((c) => c.available) ?? plan.choices[0]!;
    const args = {
      ...view.objective,
      mode: plan.mode,
      focus,
      strategy: first.strategy,
      also: plan.additional?.map((h) => scopeId(h.focus)),
    };
    const decision = plan.decision;
    if (decision?.favors === 'keep' && plan.mode === 'port')
      add('plan', 'Compare changes in ' + decision.keep.language, {
        ...view.objective,
        mode: 'native',
        focus,
      });
    if (first.rewrite && (!plan.additional || plan.additional.every((h) => h.rewrite)))
      add('go', 'Test the proposed change in a copy', { ...args, limit: 1 });
    add('prepare', 'Open a copy for editing', args);
    if (plan.focus.name !== wholeFile) add('context', 'Inspect callers and constraints', { focus });
    return done(
      'planned',
      decision?.favors === 'keep' && plan.mode === 'port'
        ? 'Keep ' + decision.keep.language + ' first. ' + decision.why
        : decision?.favors === 'open' && !plan.advice
          ? 'Keep ' + decision.keep.language + ' or port this function. ' + decision.why
          : (first.rewrite?.title ?? 'Start with ' + first.strategy + ' in ' + first.language + '.'),
    );
  }
  // A cancelled check saved the draft. Resume that attempt before planning another change.
  if (
    !winner &&
    !view.applied &&
    !view.draftChanged &&
    ['status', 'report', 'diff'].includes(cmd) &&
    selected?.result?.status === 'inconclusive' &&
    selected.result.reason?.startsWith('Verification cancelled.')
  ) {
    add('verify', 'Resume verification of the saved edit', { attempt: selected.id });
    if (cmd !== 'report') add('report', 'Inspect the saved evidence');
    return done(
      'inconclusive',
      (view.search?.stop === 'budget' ? 'Time budget reached. ' : '') + selected.result.reason,
    );
  }
  // Replay can stop a trial before any comparison. The scan's baseline is not a trial timing.
  const replayPrefix = 'inconclusive replay.';
  if (
    !winner &&
    !view.applied &&
    !view.draftChanged &&
    (!view.confirmation || view.confirmation.status === 'no-winner') &&
    ['status', 'report', 'diff', 'verify'].includes(cmd) &&
    selected?.result?.status === 'inconclusive' &&
    !selected.result.timing &&
    selected.result.reason?.startsWith(replayPrefix)
  ) {
    const cause = selected.result.reason.slice(replayPrefix.length).trim();
    if (cause.startsWith('The original cannot run on its own'))
      actions.push(action('inspect', 'Review workloads before a new whole-command scan'));
    else add('verify', 'Recheck the saved edit after resolving the replay issue', { attempt: selected.id });
    if (cmd !== 'report') add('report', 'Inspect the saved evidence');
    return done(
      'inconclusive',
      `Replay for ${selected.id} was inconclusive. No comparison timing was recorded.` +
        (cause ? ' ' + cause : ''),
    );
  }
  if (cmd === 'diff') {
    if (attempt && view.draftChanged && !view.applied) {
      add('verify', 'Check the latest edits', { attempt: attempt.id });
      return done(
        'needs-edit',
        'Showing the saved patch. The trial has changed since verification. Run verify to include the new edits.',
      );
    }
    if (attempt && attempt.id === winner && attempt.result?.status === 'keep') {
      if (!view.applied) add('apply', 'Apply after reviewing the diff', { attempt: winner });
      else add('undo', 'Restore original files');
      return done(
        view.applied ? 'applied' : 'verified',
        view.applied ? 'This patch is applied.' : 'Review the verified patch before applying it.',
      );
    }
    const result = attempt?.result;
    if (attempt && result) {
      if (result.status !== 'keep') {
        add('report', 'Inspect the verification evidence');
        if (!view.applied && !unrecorded.test(result.reason))
          add('verify', 'Recheck after addressing the finding', { attempt: attempt.id });
        return done(result.status, result.reason);
      }
      // A local keep can lose to another edit or fail the separate confirmation.
      if (winner) add('diff', 'Review the winning patch', { attempt: winner });
      else add('status', 'Check eligibility under the current settings');
      if (view.confirmation?.attempt === attempt.id && !winner)
        return done(
          view.confirmation.status === 'rejected' ? 'rejected' : 'inconclusive',
          confirmationText(view.confirmation),
        );
      return done('inconclusive', 'This patch is not the selected winner.');
    }
    if (attempt && !view.applied) add('verify', 'Check this edit', { attempt: attempt.id });
    return done('needs-edit', 'Unverified draft. Check the edit before applying it.');
  }
  if (
    cmd === 'prepare' ||
    (['go', 'optimize'].includes(cmd) && !winner && view.workspace) ||
    (['status', 'report'].includes(cmd) && !winner && selected && !selected.result)
  ) {
    if (cmd === 'report') add('status', 'Locate the draft workspace');
    else if (selected) {
      add('verify', 'Supply edits or change the trial file first', { attempt: selected.id });
      if (view.workspace) readDraft(selected.focus.file);
    }
    const draft = view.search?.tried === 0 ? 'This search tested no edits. ' : 'Unverified draft. ';
    const targets = selected ? [selected.focus, ...(selected.additional ?? []).map((h) => h.focus)] : [];
    const files = [...new Set(targets.map((target) => target.file))];
    const paths = files.join(', ') || 'the source';
    const edit =
      selected?.focus.name === wholeFile
        ? 'No function was timed. Check that the command uses ' +
          (files.length > 1 ? `these ${files.length} files (${paths})` : paths) +
          ' before editing the copy.'
        : targets.length > 1
          ? `In the trial copy, edit the ${targets.length} selected functions in ${paths}.`
          : 'Edit ' + paths + ' in the trial copy.';
    return done(
      'needs-edit',
      (view.search?.stop === 'budget' ? 'Time budget reached. ' : '') +
        draft +
        edit +
        ' Then verify. Your project is unchanged.',
    );
  }
  const confirmation = view.confirmation;
  if (
    !winner &&
    confirmation &&
    confirmation.status !== 'no-winner' &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)
  ) {
    if (confirmation.attempt && list.some((a) => a.id === confirmation.attempt))
      add('verify', 'Repeat both checks for this patch', { attempt: confirmation.attempt });
    if (cmd !== 'report') add('report', 'Inspect the saved measurements');
    return done(
      confirmation.status === 'rejected' ? 'rejected' : 'inconclusive',
      confirmationText(confirmation) + (view.search?.stop === 'budget' ? ' Time budget reached.' : ''),
    );
  }
  if (cmd === 'optimize' && !winner && session && view.search?.stop === 'budget') {
    if (selected?.result?.status === 'inconclusive')
      add('verify', 'Finish checking the saved edit', { attempt: selected.id });
    add('prepare', 'Open a fresh copy from the saved plan');
    add('report', 'Inspect the saved measurements');
    return done('inconclusive', 'Time budget reached. The scan is saved. Your project is unchanged.');
  }
  if (cmd === 'optimize' && !winner && !selected && view.search) {
    if (!session) {
      actions.push(action('inspect', 'Review available workloads'));
      return done(
        'inconclusive',
        'Time budget reached before a scan could be saved. Increase --budget and retry.',
      );
    }
    if (scan?.opportunities?.length) add('context', 'Review the measured bottleneck');
    add('plan', 'Plan a custom change');
    return done('needs-edit', 'No built-in edit matched this workload. Use prepare to try a custom fix.');
  }
  if (
    !winner &&
    selected?.result?.suite &&
    selected.result.suite.status !== 'pass' &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)
  ) {
    if (cmd !== 'report') add('report', 'Inspect the failed project checks');
    add('verify', 'Recheck the edited trial and the entire plan', { attempt: selected.id });
    return done(
      selected.result.status === 'rejected' ? 'rejected' : 'inconclusive',
      selected.result.reason,
    );
  }
  const samples = selected?.result?.timing?.samples.base.length;
  const limits = selected?.result?.timing?.limits;
  if (
    !winner &&
    limits &&
    limits.status !== 'pass' &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)
  ) {
    if (cmd !== 'report') add('report', 'Inspect trial results');
    if (selected)
      add('verify', 'Check the revised trial against the same limits', { attempt: selected.id });
    return done(
      limits.status === 'exceeded' || selected?.result?.status === 'rejected' ? 'rejected' : 'inconclusive',
      limitSummary(limits),
    );
  }
  const timing = uncertainTiming(selected?.result);
  if (
    !winner &&
    selected &&
    timing &&
    samples &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)
  ) {
    const repeated =
      selected.patch &&
      selected.previous?.some((p) => p.patch === selected.patch && uncertainTiming(p.result));
    if (timing.promising && samples < 100 && !repeated) {
      const runs = Math.min(100, samples * 2 + 3);
      add('verify', 'Measure again on a quiet machine', { attempt: selected.id, runs });
    }
    if (cmd !== 'report') add('report', 'Inspect trial results');
    add('plan', 'Compare other changes', { focus: scopeId(selected.focus) });
    // More runs only help if the gain is within reach on this machine. `noise` says how small a gain can be proven.
    // noise times a command. It refuses a session that measured a service scenario.
    if (session && !view.scenario) add('noise', 'See the smallest gain that can be proven here');
    if (timing.promising && samples < 100 && repeated)
      add('verify', 'Recheck after reducing noise', {
        attempt: selected.id,
        runs: Math.min(100, samples * 2 + 3),
      });
    return done('inconclusive', timing.message);
  }
  if (cmd === 'verify' && attempt && attempt.result?.status !== 'keep') {
    const reason = attempt.result?.reason ?? 'The trial needs further checks.';
    // Checking the same trial again cannot record calls that were never recorded. Compare the whole
    // command, pick a function the workload reaches, or bring a driver that makes the calls itself.
    if (unrecorded.test(reason)) {
      const { argv, workload, script, workspace, noInfer } = view.rerun ?? {};
      const { scenario } = view;
      // A scenario names its own driver and is always measured whole.
      const again: Options | undefined = scenario
        ? { scenario }
        : argv?.length || workload || script
          ? { argv, workload, script, workspace, noInfer, whole: true }
          : undefined;
      if (again) actions.push(action('scan', 'Measure the whole command instead of single calls', again));
      add('status', 'Choose another measured function');
      if (!again) add('plan', 'Review the measured alternatives');
      add('report', 'Inspect the evidence');
      return done('inconclusive', reason);
    }
    add('verify', 'Retry after revising the trial', { attempt: attempt.id });
    add('report', 'Inspect the evidence');
    if (attempt.result?.status === 'rejected' && !view.applied) {
      if (attempt.result.timing)
        add('plan', 'Compare alternative strategies', {
          ...view.objective,
          focus: scopeId(attempt.focus),
          also: attempt.additional?.map((h) => scopeId(h.focus)),
        });
      else readDraft(attempt.focus.file);
    }
    return done(attempt.result?.status === 'inconclusive' ? 'inconclusive' : 'rejected', reason);
  }
  if (
    !winner &&
    view.decision &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd) &&
    (view.tradeoffs?.frontier.length ||
      view.tradeoffs?.excluded.length ||
      selected?.result?.status === 'keep')
  ) {
    if (cmd !== 'report') add('report', 'Review the measurements for each goal');
    add('plan', 'Plan a different change');
    return done('inconclusive', view.decision.headline + ' Your project is unchanged.');
  }
  // A worker can report a keep for a different threshold or an earlier
  // policy. Only the coordinator can nominate an applicable result.
  if (
    !winner &&
    selected?.result?.status === 'keep' &&
    ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)
  ) {
    if (cmd !== 'report') add('report', 'Inspect the saved measurements');
    add('verify', 'Check the patch under the current settings', { attempt: selected.id });
    return done(
      'inconclusive',
      confirmation
        ? confirmationText(confirmation)
        : 'This trial does not qualify under the current verification settings.',
    );
  }
  if (winner && ['go', 'optimize', 'verify', 'status', 'report'].includes(cmd)) {
    if (!view.applied) add('diff', 'Review the winning patch', { attempt: winner });
    else add('undo', 'Restore original files');
    if (cmd !== 'report') add('report', 'Open the comparison report');
    const speed = win?.result?.timing?.speedup;
    // Keep the verified patch available while offering a larger, separately
    // measured experiment when only a small helper was improved.
    if (
      !view.applied &&
      win?.implementation === 'builtin' &&
      speed &&
      speed < 1.25 &&
      (!win.objective || win.objective.goal === 'speed')
    ) {
      const region = scan?.opportunities?.find(
        (o) =>
          o.operation &&
          o.operation.profileShare >= 0.35 &&
          symbolId(o.focus) !== symbolId(win.focus) &&
          (symbolId(o.operation.callee) === symbolId(win.focus) || o.focus.file === win.focus.file),
      );
      if (region)
        add('context', 'Inspect the larger operation in ' + region.focus.name, {
          focus: symbolId(region.focus),
        });
    }
    const saving = benefit(win?.result?.timing);
    return done(
      view.applied ? 'applied' : 'verified',
      (saving
        ? 'Verified ' + saving + '. '
        : speed
          ? speed.toFixed(2) + '× speedup measured. '
          : 'Verified change. ') +
        (confirmation ? confirmationText(confirmation, winner) + ' ' : '') +
        (view.applied ? 'Patch applied.' : 'Your project is unchanged.'),
    );
  }
  if ((cmd === 'scan' || cmd === 'status') && scan && !selected) {
    if (scan.prebuilt || view.execution?.prebuilt) {
      const first = scan.level !== 'workload' && scan.hot[0];
      if (first) add('context', 'Inspect the sampled function', { focus: symbolId(first.symbol) });
      return done('measured', rebuildHint);
    }
    if (scan.callReplay) {
      const c = scan.callReplay,
        focus = scopeId(c.target);
      const h = scan.hot.find((row) => symbolId(row.symbol) === focus);
      const larger = beyondReplay(scan, h);
      if (larger)
        add('plan', 'Plan a change to ' + subject(larger.symbol), { focus: symbolId(larger.symbol) });
      add('plan', 'Plan a change to ' + subject(c.target), { focus, mode: 'native' });
      add(
        'go',
        c.adapter === 'command'
          ? 'Try a change and check stdout for each input'
          : 'Try a local optimization with call replay',
        { focus, mode: 'native', limit: 1 },
      );
      if (larger)
        return done(
          'measured',
          'Start with ' +
            subject(larger.symbol) +
            ', ' +
            Math.round(larger.share * 100) +
            '% of the run. The recorded inputs are for ' +
            c.target.name +
            ', and no edit to it can save the required ' +
            Math.round((scan.gain ?? 0.03) * 100) +
            '%.',
        );
      return done(
        'measured',
        (scan.level === 'workload' ? 'No function was timed. ' : '') +
          (h && h.share >= 0.05
            ? subject(c.target) + ' takes ' + Math.round(h.share * 100) + '% of the run. '
            : '') +
          'An edit to ' +
          (h && h.share >= 0.05 ? 'it' : subject(c.target)) +
          ' will be checked on ' +
          c.distinct +
          (c.distinct === 1 ? ' recorded input.' : ' recorded inputs.'),
      );
    }
    if (scan.level === 'workload') {
      if (!scan.hot.length && scan.files)
        return done(
          'measured',
          'Measured the whole command. No function was timed. Choose --focus path/to/source or supply a function profile.',
        );
      const editable = scan.hot.find((h) => h.rewrites?.length);
      if (editable)
        add('go', 'Test the proposed change on the entire workload', {
          mode: 'native',
          focus: editable.symbol.file,
          limit: 1,
        });
      for (const h of scan.hot.slice(0, 3))
        add('plan', 'Plan a change to ' + h.symbol.file, { focus: h.symbol.file });
      return done(
        'measured',
        'Measured the whole command. No function was timed.' +
          (editable
            ? ' Test the candidate edit on the full workload.'
            : scan.hot.length
              ? ' Confirm which source file the command uses before editing.'
              : ''),
      );
    }
    const ranked = priorities(scan);
    const lead = ranked[0];
    if (!lead) {
      actions.push(action('inspect', 'Find another workload'));
      return done('measured', nothingToEdit(scan));
    }
    if (Object.values(scan.stdoutChecks ?? {}).includes(false)) {
      add('context', 'Inspect the measurement limits', { focus: symbolId(lead.symbol) });
      actions.push(action('inspect', 'Choose a repeatable workload'));
      return done('measured', outputWarnings(scan)[0]!);
    }
    const ready = builtIn(scan, ranked);
    if (ready && ranked.filter((h) => h.rewrites?.length).length > 1 && scan.level === 'replay')
      add('go', 'Try the local changes together', { mode: 'native', bundle: true });
    if (ready) add('go', 'Try a local optimization', { mode: 'native', focus: symbolId(ready.symbol) });
    add('context', 'Explain ' + subject(lead.symbol), { focus: symbolId(lead.symbol) });
    add('plan', 'Compare possible changes');
    if (ready) return done('measured', 'Found a local optimization for ' + subject(ready.symbol) + '.');
    const dominant = overshadowing(scan, lead);
    // visibleScan already resolved calls, effects and blockers before dropping
    // the private graph. Recomputing from the public rows can reverse its advice.
    const saved =
      !scan.links &&
      scan.opportunities?.find(
        ({ focus }) => focus.line === lead.symbol.line && symbolId(focus) === symbolId(lead.symbol),
      );
    const place = saved || opportunity(scan, lead);
    // Keep the function available in context without asking the user to start there
    // when even its measured share is below the requested whole-command gain.
    if (dominant && place.share < (scan.gain ?? 0.03)) return done('measured', dominant.text);
    return done(
      'measured',
      (dominant?.text.concat(' ') ?? '') + 'Start with ' + subject(lead.symbol) + '. ' + place.suggestion,
    );
  }
  if (selected?.result && selected.result.status !== 'keep') {
    if (cmd !== 'report') add('report', 'Inspect trial results');
    add('plan', 'Try another strategy');
    return done(
      selected.result.status,
      selected.result.status === 'inconclusive'
        ? 'The measurements do not show a reliable win. Your project is unchanged.'
        : 'No trial passed every check. Your project is unchanged.',
    );
  }
  if (cmd === 'report') add('status', 'Open session');
  return done('ok', view.message ?? 'Done.');
}

// Inputs are recorded for the first function whose arguments can be written down, and that one may take
// next to none of the run. When removing it entirely would not reach the required gain, the function to
// start with is another one. Inputs that a person provided choose the function themselves.
function beyondReplay(scan: NonNullable<View['scan']>, h: Hot | undefined) {
  const gain = scan.gain ?? 0.03;
  if (!h || scan.callReplay?.provided || h.sampled === false || h.rewrites?.length) return;
  if (reach(h) >= gain) return;
  return priorities(scan).find((row) => row.sampled !== false && row.share >= gain);
}
