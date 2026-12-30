import type { Options, ReviewPlan, Scan, Session, View } from '../model.js';
import { bin, errorText, worker } from '../system.js';
import { caps } from '../limits.js';
import { coverage, integrate, language, protectedSource } from '../languages.js';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { diagnoseExcludedProgram, ignoredFile } from '../ignored.js';
import { join } from 'node:path';
import { objective } from '../optimizer.js';

import { safe } from '../workspace.js';
import { saveLibraries, snapshot } from '../checkout.js';
import { cargoBuild, useBuilt } from '../ts/built.js';
import { rebuildHint, version } from '../meta.js';
import type { Host } from './state.js';

export async function scan(engine: Host, o: Options, reviewPlan?: ReviewPlan) {
  const v = engine.vault;
  const { execution, configuredBuild, workloadCommand, needsCargo } = await import('../ts/project.js');
  const selected = execution(v.root, o);
  if (selected.script) engine.progress('Package script · ' + selected.script + ' in ' + selected.workspace);
  engine.progress('Snapshotting project');
  const start = performance.now();
  const taken = await snapshot(v, engine.progress, engine.signal, needsCargo(v.root, selected, o.workload));
  const snapshotMs = Math.round(performance.now() - start);
  try {
    const s = await profile(engine, taken, selected, o, snapshotMs, reviewPlan);
    await saveLibraries(v, taken, s.scan, engine.progress, engine.signal);
    await analyzeProfile(engine, s, taken.base);
    engine.signal?.throwIfAborted();
    v.save(s);
    return s;
  } catch (error) {
    if (error instanceof Error && !engine.signal?.aborted) {
      try {
        const program =
          /^cannot find the program /i.test(error.message) &&
          diagnoseExcludedProgram(
            v.root,
            taken.base,
            error.message,
            !!selected.build?.length || configuredBuild(taken.base),
            selected.argv?.[0] ?? workloadCommand(taken.base, o.workload)?.[0],
          );
        const lacks = !program && ignoredFile(error.message, v.root, taken.base);
        if (program) error = new Error(program, { cause: error });
        else if (lacks)
          error = new Error(
            error.message +
              '\n' +
              lacks.file +
              ' is in your project, but ' +
              (lacks.submodule ? 'in a repository of its own' : 'Git ignores it') +
              ', so the private copy does not have it.',
            { cause: error },
          );
      } catch {
        // A file can disappear during diagnosis. Keep the original error and clean up normally.
      }
    }
    // No session was saved, so nothing can refer to this private copy of the project.
    // A cleanup problem must not hide why the scan failed.
    if (taken.loan) await saveLibraries(v, taken, undefined, engine.progress).catch(() => {});
    await v.discardPending(taken.id).catch(() => {});
    throw error;
  }
}
// Measure and resolve source names for every run. Only the session we keep needs
// the search for edits and replay targets.
async function profile(
  engine: Host,
  taken: Awaited<ReturnType<typeof snapshot>>,
  selected: import('../ts/project.js').Execution,
  o: Options,
  snapshotMs: number,
  reviewPlan?: ReviewPlan,
  progress = engine.progress,
  // Sample the profile more often. Scale asks for it, because its smallest sizes are short runs.
  dense = false,
): Promise<Session> {
  const v = engine.vault;
  const { id, base, state, tree, modules, commit } = taken;
  const snap = performance.now();
  if (reviewPlan) (await import('../checks/plan.js')).assertReview(base, reviewPlan);
  useBuilt(v.root, base, selected, o.workload);
  if (o.inputs) {
    const { fromInputs } = await import('../calls/catalog.js');
    fromInputs(base, o);
    selected.argv = [bin, '--case-workload', o.inputs, ...o.argv!];
  }
  // A Node process can drive a component renderer or another language.
  // Explicitly selected non-JS sources need the portable replay route
  // even when the launcher itself has a built-in JS or Python probe.
  const focusedKind = o.focus ? language(o.focus.split('::')[0]!) : undefined;
  const portableTarget = !!(
    o.calls &&
    !o.profileCommand &&
    focusedKind &&
    coverage.callProbes.includes(focusedKind)
  );
  const explicitDriver = o.calls && !o.profileCommand && existsSync(join(base, 'fast-replay.json'));
  const scan = await worker<Scan>(
    {
      op: 'scan',
      jsLinks: modules,
      base,
      state,
      argv: selected.argv,
      workload: o.workload,
      test: selected.test,
      jsBuild: selected.build,
      jsCheck: selected.typecheck,
      jsImports: selected.imports,
      jsConfig: selected.config,
      goal: o.goal === 'memory' ? 'memory' : undefined,
      alloc: o.alloc,
      quick: o.quick,
      dense: dense || undefined,
      whole: o.whole || !!o.inputs || !!explicitDriver,
      portableTarget,
      profileCommand: o.profileCommand,
    },
    progress,
    engine.signal,
  );
  const measured = performance.now();
  const { configuredCheckCount } = await import('../ts/project.js');
  scan.verificationCosts = { checkCount: configuredCheckCount(base, selected) };
  if (o.inputs) scan.command = '--inputs ' + o.inputs + ' -- ' + o.argv!.join(' ');
  // A compiled program runs under a name of ours. People know it by the command they typed.
  else if ((selected.prebuilt || /^\S*\bfa-program(\.exe)?(\s|$)/.test(scan.command)) && o.argv)
    scan.command = o.argv.join(' ');
  if (selected.prebuilt) {
    scan.prebuilt = true;
    if (!scan.notes.some((note) => note.includes('built before the scan')))
      scan.notes.unshift('The launched program was built before the scan. ' + rebuildHint);
  }
  integrate(scan, base, o.scenario, o.focus);
  // useBuilt hands the worker an absolute path. Only the original relative
  // path tells us this looks like a Cargo target. Never guess its build flags.
  if (
    selected.prebuilt &&
    !o.whole &&
    !o.profileCommand &&
    scan.level === 'workload' &&
    cargoBuild(v.root, [selected.prebuilt]) &&
    !scan.notes.some((note) => note.includes('No Cargo build is known'))
  )
    scan.notes.unshift(
      'No function was timed. No Cargo build is known for this executable. Set checks.build in fast.toml before profiling its functions.',
    );
  if (selected.testWarning && !scan.tests) scan.notes.unshift(selected.testWarning);
  if (scan.built && scan.level === 'replay') {
    progress('Resolving generated modules to their TypeScript sources');
    const { mapEmitted } = await import('../ts/emitted.js');
    mapEmitted(scan, base);
  }
  scan.phases = {
    snapshotMs,
    workerMs: Math.round(measured - snap),
    analysisMs: Math.round(performance.now() - measured),
  };
  return {
    id,
    engine: version,
    commit,
    modules,
    tree,
    root: v.root,
    created: new Date().toISOString(),
    request: o,
    ...(o.goal || o.gain !== undefined || Object.keys(caps(o)).length ? { objective: objective(o) } : {}),
    ...(o.objectives ? { objectives: o.objectives } : {}),
    ...(reviewPlan ? { reviewPlan } : {}),
    execution: selected,
    scan,
    attempts: [],
  };
}
async function analyzeProfile(engine: Host, s: Session, base: string, progress = engine.progress) {
  const { request: o, scan } = s;
  const start = performance.now();
  if (scan.level !== 'replay' && scan.hot.some((h) => /\.cu$/i.test(h.symbol.file))) {
    const { cudaSavings } = await import('../cuda.js');
    const edited = new Set<string>();
    for (const h of scan.hot) {
      const file = h.symbol.file;
      if (!/\.cu$/i.test(file) || edited.has(file) || protectedSource(file)) continue;
      const path = safe(base, file);
      if (statSync(path).size > 65_536) continue;
      const change = cudaSavings(readFileSync(path, 'utf8'));
      if (change) {
        h.rewrites = [change.rule];
        edited.add(file);
      }
    }
    scan.hot.sort((a, b) => Number(!!b.rewrites) - Number(!!a.rewrites));
  }
  if (scan.level === 'replay' && scan.hot.some((h) => h.symbol.file.endsWith('.py'))) {
    progress('Checking measured Python functions for local optimizations');
    const { catalogPython } = await import('../python/index.js');
    await catalogPython(scan, base);
  }
  if (scan.hot.some((h) => /\.[cm]?[jt]sx?$/i.test(h.symbol.file))) {
    progress('Checking measured functions for local optimizations');
    const { catalog } = await import('../ts/rewrites.js');
    catalog(scan, base);
  }
  if (o.scenario && scan.level === 'workload') {
    const { serviceRewrites } = await import('../service/sqlite.js');
    let remaining = 4_000_000;
    for (const h of scan.hot) {
      if (!/\.[cm]?[jt]s$/i.test(h.symbol.file)) continue;
      const path = safe(base, h.symbol.file);
      const size = statSync(path).size;
      if (size > Math.min(remaining, 500_000)) continue;
      remaining -= size;
      const text = readFileSync(path, 'utf8');
      if (!text.includes('node:sqlite')) continue;
      const rules = serviceRewrites(text);
      if (rules.length) h.rewrites = rules;
    }
    scan.hot.sort((a, b) => Number(!!b.rewrites) - Number(!!a.rewrites));
  }
  if (
    scan.level !== 'replay' &&
    !o.whole &&
    !o.scenario &&
    (o.calls || !scan.hot.some((h) => h.rewrites?.some((rule) => rule.id === 'cuda-buffer')))
  ) {
    const { collect } = await import('../calls/index.js');
    await collect(
      { vault: engine.vault, session: s, progress, signal: engine.signal },
      engine.budgetDeadline,
    );
  }
  // Automatic call recording can include another checkout, build and run.
  if (scan.phases) scan.phases.analysisMs += Math.round(performance.now() - start);
}
// Profile the same command at several input sizes in one snapshot. The run at the largest
// size is saved as a normal session, so plan and context can follow without a new scan.
export async function scale(
  engine: Host,
  argv: string[],
  sizes: number[],
  noInfer?: boolean,
): Promise<View> {
  const v = engine.vault;
  const { fasterScan, scaleReport, withSize } = await import('../scale.js');
  const { execution, needsCargo } = await import('../ts/project.js');
  const selected = execution(v.root, { argv, noInfer });
  engine.progress('Snapshotting project');
  const start = performance.now();
  const taken = await snapshot(v, engine.progress, engine.signal, needsCargo(v.root, selected)).catch(
    (error) => {
      // The usual hint is to try --whole, which scale does not take. Say what scale needs instead.
      if (/No source files found/.test(errorText(error)))
        throw new Error(
          'The folder has no source code to profile: ' +
            v.root +
            '. Run scale from the project that holds the code the command runs.',
        );
      throw error;
    },
  );
  const snapshotMs = Math.round(performance.now() - start);
  try {
    const scans: Scan[] = [];
    const again: { size: number; scan: Scan }[] = [];
    const largest = sizes.at(-1)!;
    let last: Session | undefined;
    // The sampled scan is the cheapest one with per-function times. The worker offers it for
    // Python, JavaScript and TypeScript and says so for anything else.
    let quick = true;
    const named = (size: number, error: unknown) =>
      engine.signal?.aborted ? error : new Error('At n = ' + size + ': ' + errorText(error));
    const measure = async (size: number, step: string) => {
      const progress = (text: string) => engine.progress(text + ' · ' + step);
      const run = (fast: boolean) =>
        profile(
          engine,
          taken,
          { ...selected, argv: withSize(argv, size) },
          {
            argv: withSize(argv, size),
            ...(noInfer ? { noInfer: true } : {}),
            ...(fast ? { quick: true } : {}),
          },
          snapshotMs,
          undefined,
          progress,
          true,
        );
      // A failure says which size it came from. A command that dies only at the largest size
      // is the usual cause, and the error alone would not show it.
      try {
        return await run(quick);
      } catch (error) {
        if (!quick || engine.signal?.aborted || !/--quick requires/.test(errorText(error)))
          throw named(size, error);
        quick = false;
        return await run(false).catch((second) => {
          throw named(size, second);
        });
      }
    };
    for (const [i, size] of sizes.entries()) {
      last = await measure(size, 'size ' + (i + 1) + ' of ' + sizes.length + ' · n = ' + size);
      scans.push(last.scan);
    }
    // The smallest and the largest size run once more, after everything else. Two runs of one
    // size show how much a run varies on this machine, and a cold start shows in the first one.
    let saved = last!;
    for (const size of [sizes[0]!, largest]) {
      const repeat = await measure(size, 'again · n = ' + size);
      again.push({ size, scan: repeat.scan });
      if (size === largest && fasterScan(saved.scan, repeat.scan) === repeat.scan) saved = repeat;
    }
    engine.signal?.throwIfAborted();
    await saveLibraries(v, taken, saved.scan, engine.progress, engine.signal);
    try {
      await analyzeProfile(engine, saved, taken.base, (text) =>
        engine.progress(text + ' · n = ' + largest),
      );
    } catch (error) {
      throw named(largest, error);
    }
    engine.signal?.throwIfAborted();
    const scale = scaleReport(sizes, argv, scans, again);
    v.save(saved);
    return { action: 'scale', session: saved.id, scale };
  } catch (error) {
    if (taken.loan) await saveLibraries(v, taken, undefined, engine.progress).catch(() => {});
    await v.discardPending(taken.id).catch(() => {});
    throw error;
  }
}
