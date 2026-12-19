import type { Action, Command, Options, Outcome, View, Timing, Result } from './model.js';
import { priorities, builtIn, outputWarnings } from './insights.js';
import { symbolId, timingThreshold, uncertainTiming } from './meta.js';
import { fileURLToPath } from 'node:url';
import { relative, isAbsolute } from 'node:path';

// Build CLI and MCP continuations from the same typed arguments. Clients never
// need to split shell commands or interpret localized terminal prose.
export function action(command: Command, title: string, input: Options = {}): Action {
  const args = Object.fromEntries(Object.entries(input).filter(([, v]) => v !== undefined)) as Options;
  const argv = ['fast-anything', command];
  for (const [key, value] of Object.entries(args)) {
    if (key === 'mode') argv.push('--' + value);
    else if (key === 'gain') argv.push('--gain', String(Number(value) * 100));
    else if (key === 'also' && Array.isArray(value)) for (const id of value) argv.push('--also', id);
    else if (key === 'argv') continue;
    else if (typeof value === 'boolean') {
      if (value) argv.push('--' + key.replace(/[A-Z]/g, (s) => '-' + s.toLowerCase()));
    } else if (Array.isArray(value)) argv.push('--' + key, JSON.stringify(value));
    else argv.push('--' + key, String(value));
  }
  if (args.argv) argv.push('--', ...args.argv);
  const effect =
    command === 'apply' || command === 'undo'
      ? command
      : ['scan', 'go', 'verify', 'doctor', 'languages'].includes(command)
        ? 'run'
        : ['prepare', 'init', 'report'].includes(command)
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
export function forProject(view: View, root: string, machine = false) {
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
  const directory = machine ? ['--cwd', root, '--json'] : local(root) === '.' ? [] : ['--cwd', local(root)];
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
  const selected = attempt ?? list.at(-1);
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
  if (cmd === 'inspect' && project) {
    if (project.workloads.length) {
      for (const workload of project.workloads) add('scan', 'Measure ' + workload, { workload });
    } else if (project.suggestion) {
      const { script, workspace } = project.suggestion;
      add('scan', 'Measure the suggested benchmark', {
        script,
        workspace: workspace === '.' ? undefined : workspace,
      });
    } else if (project.cargo?.packages.length && !project.packages.some((p) => p.benchmarks.length)) {
      if (project.cargo.suggestion) {
        const sug = project.cargo.suggestion;
        const sugPkg = project.cargo.packages.find((p) => p.name === sug.package);
        const pkgFlag = project.cargo.workspace && sugPkg && sugPkg.dir !== '.' ? ['-p', sugPkg.name] : [];
        add('scan', 'Measure ' + sug.bin + ' (build & run split automatically)', {
          argv: ['cargo', 'run', '--release', ...pkgFlag, '--bin', sug.bin],
        });
      } else {
        const binCandidates = project.cargo.packages.flatMap((pkg) =>
          (pkg.benchmarks.length ? pkg.benchmarks : pkg.bins).map((bin) => ({
            pkg: pkg.name,
            dir: pkg.dir,
            bin,
          })),
        );
        if (binCandidates.length) {
          for (const item of binCandidates.slice(0, 6)) {
            const pkgFlag = project.cargo.workspace && item.dir !== '.' ? ['-p', item.pkg] : [];
            add('scan', 'Measure ' + item.bin + ' (pass any extra args after --)', {
              argv: ['cargo', 'run', '--release', ...pkgFlag, '--bin', item.bin],
            });
          }
        } else {
          const benchCandidates = project.cargo.packages.flatMap((pkg) =>
            pkg.benches.map((bench) => ({
              pkg: pkg.name,
              dir: pkg.dir,
              bench,
            })),
          );
          for (const item of benchCandidates.slice(0, 6)) {
            const pkgFlag = project.cargo.workspace && item.dir !== '.' ? ['-p', item.pkg] : [];
            add('scan', 'Measure benchmark ' + item.bench, {
              argv: ['cargo', 'bench', ...pkgFlag, '--bench', item.bench],
            });
          }
        }
      }
    } else
      for (const pkg of project.packages)
        for (const script of pkg.benchmarks) {
          if (actions.length < 10)
            add('scan', 'Measure ' + pkg.name + ' / ' + script, {
              script,
              workspace: pkg.dir === '.' ? undefined : pkg.dir,
            });
        }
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
    (cmd === 'go' && !winner && view.workspace) ||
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
  const samples = selected?.result?.timing?.samples.base.length;
  const timing = uncertainTiming(selected?.result);
  if (!winner && selected && timing && samples && ['go', 'verify', 'status', 'report'].includes(cmd)) {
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
    add('verify', 'Retry after revising the trial', { attempt: attempt.id });
    add('report', 'Inspect the evidence');
    return done(
      attempt.result?.status === 'inconclusive' ? 'inconclusive' : 'rejected',
      attempt.result?.reason ?? 'The trial needs further checks.',
    );
  }
  if (winner && ['go', 'verify', 'status', 'report'].includes(cmd)) {
    if (!view.applied) add('diff', 'Review the winning patch', { attempt: winner });
    else add('undo', 'Restore original files');
    if (cmd !== 'report') add('report', 'Open the comparison report');
    const speed = win?.result?.timing?.speedup;
    return done(
      view.applied ? 'applied' : 'verified',
      (speed ? speed.toFixed(2) + '× speedup measured. ' : 'Verified change. ') +
        (view.applied ? 'Patch applied.' : 'Your project is unchanged.'),
    );
  }
  if ((cmd === 'scan' || cmd === 'status') && scan && !selected) {
    if (scan.level === 'workload') {
      for (const h of scan.hot.slice(0, 5))
        add('plan', 'Choose ' + h.symbol.file, { focus: h.symbol.file });
      return done(
        'measured',
        'Measured the full command. Choose a file to edit. Per-call replay is unavailable.',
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
  const { samples, ...summary } = t;
  return { ...summary, threshold: timingThreshold(t), runs: samples.base.length };
}
function resultSummary(r?: Result) {
  return r && { ...r, timing: timingSummary(r.timing) };
}
// Compact mode retains the paths, edit scope, evidence and next tool arguments.
export function compact(view: View) {
  const { scan, context, attempt, attempts, plan, project, ...rest } = view;
  const f = context?.facts;
  return {
    ...rest,
    ...(attempt
      ? {
          attempt: {
            id: attempt.id,
            implementation: attempt.implementation,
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
            focus: a.focus,
            additional: a.additional,
            strategy: a.choice.strategy,
            status: a.result?.status ?? 'ready',
            reason: a.result?.reason,
            speedup: a.result?.timing?.speedup,
            timing: timingSummary(a.result?.timing),
            checks: a.result?.checks,
            observed: a.result?.observed,
            replay: a.result?.replay,
          })),
        }
      : {}),
  };
}
