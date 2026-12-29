import type { Action, Command, Options, Outcome, View, Timing, Result } from './model.js';
import { priorities, builtIn, outputWarnings } from './insights.js';
import { symbolId, timingThreshold, uncertainTiming } from './meta.js';
import { fileURLToPath } from 'node:url';
import { relative, isAbsolute } from 'node:path';
import { benefit, targetMetric, quantity } from './measurements.js';
import { limitSummary } from './limits.js';

// Build CLI and MCP continuations from the same typed arguments. Clients never
// need to split shell commands or interpret localized terminal prose.
export function action(command: Command, title: string, input: Options = {}): Action {
  const args = Object.fromEntries(Object.entries(input).filter(([, v]) => v !== undefined)) as Options;
  const argv = ['fast-anything', command];
  const flag = (key: string) => '--' + key.replace(/[A-Z]/g, (s) => '-' + s.toLowerCase());
  for (const [key, value] of Object.entries(args)) {
    if (key === 'mode') argv.push('--' + value);
    else if (key === 'gain') argv.push('--gain', String(Number(value) * 100));
    else if (key === 'slowdown') argv.push('--max-slowdown', String(Number(value) * 100));
    else if (key === 'growth') argv.push('--max-growth', String(Number(value) * 100));
    else if (key === 'also' && Array.isArray(value)) for (const id of value) argv.push('--also', id);
    else if (key === 'objectives' && Array.isArray(value)) argv.push('--objectives', value.join(','));
    else if (key === 'argv') continue;
    else if (typeof value === 'boolean') {
      if (value) argv.push(flag(key));
    } else if (Array.isArray(value)) argv.push(flag(key), JSON.stringify(value));
    else argv.push(flag(key), String(value));
  }
  if (args.argv) argv.push('--', ...args.argv);
  const effect =
    command === 'check'
      ? args.dryRun
        ? 'read'
        : 'run'
      : command === 'optimize' && (args.goal === 'size' || args.goal === 'cost')
        ? 'stage'
        : command === 'apply' || command === 'undo'
          ? command
          : [
                'scan',
                'go',
                'optimize',
                'guard',
                'investigate',
                'service',
                'resources',
                'leaks',
                'verify',
                'doctor',
              ].includes(command)
            ? 'run'
            : ['prepare', 'init', 'report', 'studio'].includes(command)
              ? 'stage'
              : 'read';
  return { command, title, effect, tool: 'fast_' + command, args, argv };
}

export function printArg(value: string) {
  if (/^[a-zA-Z0-9_./:@+=,-]+$/.test(value)) return value;
  // Display a copyable command for the project's native shell.
  if (process.platform === 'win32') return "'" + value.replaceAll("'", "''") + "'";
  return "'" + value.replaceAll("'", "'\\''") + "'";
}
export const commandText = (item: Action) => {
  const command = item.argv.map(printArg).join(' ');
  return process.platform === 'win32' && command.startsWith("'") ? '& ' + command : command;
};
// If a user starts from a different directory, keep that directory in every
// suggestion. Machine actions pin the CLI path even when another version is on PATH.
export function forProject(view: View, root: string, machine = false, legacy = false) {
  if (!view.actions?.length) return view;
  const cli = fileURLToPath(new URL('./cli.js', import.meta.url));
  const local = (path: string) => {
    const rel = relative(process.cwd(), path);
    const short = !rel ? '.' : isAbsolute(rel) || rel.startsWith('..') ? path : rel;
    return process.platform === 'win32' ? short.replaceAll('\\', '/') : short;
  };
  const start = machine
    ? [process.execPath, cli]
    : cli.includes('node_modules')
      ? ['fast-anything']
      : ['node', local(cli)];
  const directory = machine
    ? ['--cwd', root, '--json', ...(legacy ? ['--legacy-tools'] : [])]
    : local(root) === '.'
      ? []
      : ['--cwd', local(root)];
  const actions = view.actions.map((a) => ({
    ...a,
    argv: [...start, a.command, ...directory, ...a.argv.slice(2)],
  }));
  return { ...view, actions, next: commandText(actions[0]!) };
}

export function guide(view: View): View {
  const actions: Action[] = [];
  const { action: cmd, session, project, scan, plan, attempt, winner } = view;
  const list = view.attempts ?? (attempt ? [attempt] : []);
  const win = list.find((a) => a.id === winner);
  const selected =
    attempt ?? (view.currentAttempt ? list.find((a) => a.id === view.currentAttempt) : list.at(-1));
  const add = (name: Command, title: string, o: Options = {}) =>
    actions.push(action(name, title, { session, ...o }));
  function done(outcome: Outcome, summary: string) {
    return {
      ...view,
      outcome,
      summary,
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
  if (cmd === 'init') {
    add('scan', 'Measure the configured workload');
    return done('ready', view.message ?? 'Created fast.toml.');
  }
  if (view.delivery && cmd === 'status') {
    // undo reads the interrupted attempt from the session; its tool takes no attempt.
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
    const focus = symbolId(plan.focus);
    const first = plan.choices.find((c) => c.available) ?? plan.choices[0]!;
    const args = {
      ...view.objective,
      mode: plan.mode,
      focus,
      strategy: first.strategy,
      also: plan.additional?.map((h) => symbolId(h.focus)),
    };
    if (first.rewrite && (!plan.additional || plan.additional.every((h) => h.rewrite)))
      add('go', 'Try the measured change in a copy', { ...args, limit: 1 });
    add('prepare', 'Open a copy for editing', args);
    if (plan.focus.name !== '[workload]') add('context', 'Inspect callers and constraints', { focus });
    return done(
      'planned',
      first.rewrite?.title ?? 'Start with ' + first.strategy + ' in ' + first.language + '.',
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
    if (attempt && !view.applied) add('verify', 'Check this edit', { attempt: attempt.id });
    return done(
      attempt?.result?.status === 'rejected' ? 'rejected' : 'needs-edit',
      'This patch is not eligible for application.',
    );
  }
  if (
    cmd === 'prepare' ||
    (['go', 'optimize'].includes(cmd) && !winner && view.workspace) ||
    (cmd === 'status' && !winner && selected && !selected.result)
  ) {
    if (selected) add('verify', 'Check the change after editing', { attempt: selected.id });
    return done(
      'needs-edit',
      'Edit ' +
        (selected?.additional?.length
          ? [selected.focus, ...selected.additional.map((h) => h.focus)].map((h) => h.file).join(', ')
          : (selected?.focus.file ?? 'the source')) +
        ' in the trial copy. Your project is unchanged.',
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
    return done(
      view.search.stop === 'budget' ? 'inconclusive' : 'needs-edit',
      view.search.stop === 'budget'
        ? 'Time budget reached. The scan has been saved.'
        : 'No built-in edit matched this workload. Use prepare to try a custom fix.',
    );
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
    add('plan', 'Compare other changes', { focus: symbolId(selected.focus) });
    if (timing.promising && samples < 100 && repeated)
      add('verify', 'Recheck after reducing noise', {
        attempt: selected.id,
        runs: Math.min(100, samples * 2 + 3),
      });
    return done('inconclusive', timing.message);
  }
  if (cmd === 'verify' && attempt && attempt.result?.status !== 'keep') {
    // The function never ran in the workload: the same edit would record nothing again.
    if (/no replayable calls were recorded/i.test(attempt.result?.reason ?? '')) {
      add('context', 'Choose another measured function');
      add('plan', 'Compare other changes');
    } else add('verify', 'Retry after revising the trial', { attempt: attempt.id });
    add('report', 'Inspect the evidence');
    return done(
      attempt.result?.status === 'inconclusive' ? 'inconclusive' : 'rejected',
      attempt.result?.reason ?? 'The trial needs further checks.',
    );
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
    // A keep can still rest on thin replay evidence: when planted bugs survived,
    // the summary says so instead of reading as a clean pass.
    const replay = win?.result?.replay;
    const planted =
      replay && replay.mutants > 0 && replay.caught < replay.mutants
        ? 'The recorded calls caught only ' +
          replay.caught +
          ' of ' +
          replay.mutants +
          ' planted bugs: a pass on them proves little. '
        : '';
    return done(
      view.applied ? 'applied' : 'verified',
      (saving
        ? 'Verified ' + saving + '. '
        : speed
          ? speed.toFixed(2) + '× speedup measured. '
          : 'Verified change. ') +
        planted +
        (view.applied ? 'Patch applied.' : 'Your project is unchanged.'),
    );
  }
  if ((cmd === 'scan' || cmd === 'status') && scan && !selected) {
    if (scan.callReplay) {
      const c = scan.callReplay,
        focus = symbolId(c.target);
      add('plan', 'Plan a change to ' + c.target.name, { focus, mode: 'native' });
      add(
        'go',
        c.adapter === 'command'
          ? 'Try a change and check stdout for each input'
          : 'Try a local optimization with call replay',
        { focus, mode: 'native', limit: 1 },
      );
      return done(
        'measured',
        'Ready to replay ' + c.distinct + ' distinct inputs for ' + c.target.name + '.',
      );
    }
    if (scan.level === 'workload') {
      const editable = scan.hot.find((h) => h.rewrites?.length);
      if (editable)
        add('go', 'Test the proposed change on the entire workload', {
          mode: 'native',
          focus: editable.symbol.file,
          limit: 1,
        });
      for (const h of scan.hot.slice(0, 5))
        add('plan', 'Choose ' + h.symbol.file, { focus: h.symbol.file });
      return done(
        'measured',
        editable
          ? 'Found a candidate edit. Only the full workload can confirm the gain.'
          : 'Measured the full command. Choose a file to edit. Per-call replay is unavailable.',
      );
    }
    const ranked = priorities(scan);
    const lead = ranked[0];
    if (!lead) {
      actions.push(action('inspect', 'Find another workload'));
      return done(
        'measured',
        'No editable function was measured. Try a longer command that exercises application code.',
      );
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
    add('context', 'Explain ' + lead.symbol.name, { focus: symbolId(lead.symbol) });
    add('plan', 'Compare possible changes');
    return done(
      'measured',
      ready
        ? 'Found a local optimization for ' + ready.symbol.name + '.'
        : 'Start with ' + lead.symbol.name + '. Inspect its calls and constraints.',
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

function timingSummary(t?: Timing) {
  if (!t) return;
  const { samples, resources, ...summary } = t;
  return {
    ...summary,
    resources: withoutSamples(resources),
    threshold: targetMetric(t) ? undefined : timingThreshold(t),
    runs: samples.base.length,
  };
}
function withoutSamples(values?: Record<string, { samples: unknown } | null | undefined>) {
  if (!values) return;
  return Object.fromEntries(
    Object.entries(values).map(([k, v]) => {
      if (!v) return [k, null];
      const { samples, ...rest } = v;
      return [k, rest];
    }),
  );
}
function resultSummary(r?: Result) {
  return r && { ...r, timing: timingSummary(r.timing) };
}
// Compact mode retains the paths, edit scope, evidence and next tool arguments.
export function compact(view: View) {
  const {
    scan,
    context,
    attempt,
    attempts,
    plan,
    project,
    regression,
    resources,
    leaks,
    architecture,
    reviewPlan,
    search,
    ...rest
  } = view;
  const f = context?.facts;
  const { reviewPlan: _duplicate, ...compactSearch } = search ?? {};
  return {
    ...rest,
    ...(reviewPlan
      ? {
          reviewPlan: { checks: reviewPlan.checks, planHash: reviewPlan.planHash, steps: reviewPlan.steps },
        }
      : {}),
    ...(search ? { search: compactSearch } : {}),
    ...(architecture
      ? {
          architecture: {
            opportunities: architecture.opportunities.slice(0, 2).map(({ edges, ...row }) => row),
            notes: architecture.notes.slice(0, 1),
          },
        }
      : {}),
    ...(view.check ? { message: undefined } : {}),
    ...(resources
      ? {
          resources: {
            ...resources,
            samples: undefined,
            metrics: withoutSamples(resources.metrics),
            directGpu: resources.directGpu
              ? {
                  scope: resources.directGpu.scope,
                  ...withoutSamples({ gpu: resources.directGpu.gpu, vram: resources.directGpu.vram }),
                }
              : undefined,
          },
        }
      : {}),
    ...(leaks
      ? { leaks: { ...leaks, passes: leaks.passes.map(({ checkpoints, sites, ...pass }) => pass) } }
      : {}),
    ...(regression
      ? {
          regression: {
            ...regression,
            comparisons: regression.comparisons.map(({ samples, ...row }) => ({
              ...row,
              runs: samples?.base.length,
            })),
          },
        }
      : {}),
    ...(attempt
      ? {
          attempt: {
            id: attempt.id,
            implementation: attempt.implementation,
            objective: attempt.objective,
            focus: attempt.focus,
            runtime: attempt.runtime,
            additional: attempt.additional,
            choice: attempt.choice,
            paths: attempt.paths,
            verifiedAt: attempt.verifiedAt,
            result: resultSummary(attempt.result),
            previous: attempt.previous?.map((p) => ({
              at: p.at,
              status: p.result.status,
              timing: timingSummary(p.result.timing),
            })),
          },
        }
      : {}),
    ...(context
      ? {
          context: {
            ...context,
            alternatives: context.alternatives.map(({ focus, kind, share, selfShare }) => ({
              focus,
              kind,
              share,
              selfShare,
            })),
            facts: f && {
              ...f,
              imports: f.imports.slice(0, 4),
              sites: f.sites.slice(0, 4),
              callers: f.callers.slice(0, 3),
              callees: f.callees.slice(0, 3),
              io: f.io.slice(0, 3),
              patterns: f.patterns.slice(0, 3),
            },
          },
        }
      : {}),
    ...(scan
      ? {
          scan: {
            level: scan.level,
            callReplay: scan.callReplay,
            index: scan.index,
            phases: scan.phases,
            quick: scan.quick,
            stdoutChecks: scan.stdoutChecks,
            stdoutPolicy: scan.stdoutPolicy,
            opportunities: scan.opportunities?.slice(0, 3),
            command: scan.command,
            seconds: scan.seconds,
            hot: scan.hot.slice(0, 5),
            issues: scan.issues.slice(0, 3),
            notes: scan.notes.slice(0, 2),
            omitted: {
              hot: Math.max(0, scan.hot.length - 5),
              issues: Math.max(0, scan.issues.length - 3),
              notes: Math.max(0, scan.notes.length - 2),
            },
          },
        }
      : {}),
    ...(project
      ? {
          project: {
            ...project,
            packages: project.packages.map(({ scripts, ...pkg }) => ({
              ...pkg,
              scriptCount: scripts.length,
            })),
          },
        }
      : {}),
    ...(plan
      ? { plan: { ...plan, choices: plan.choices.slice(0, 5), choiceCount: plan.choices.length } }
      : {}),
    ...(attempts
      ? {
          attempts: attempts.map((a) => ({
            id: a.id,
            implementation: a.implementation,
            objective: a.objective,
            focus: a.focus,
            additional: a.additional,
            strategy: a.choice.strategy,
            status: a.result?.status ?? 'ready',
            reason: a.result?.reason,
            speedup: a.result?.timing?.speedup,
            timing: timingSummary(a.result?.timing),
            checks: a.result?.checks,
            testCounts: a.result?.testCounts,
            suite: a.result?.suite,
            observed: a.result?.observed,
            replay: a.result?.replay,
          })),
        }
      : {}),
  };
}
