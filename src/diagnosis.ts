import { posix } from 'node:path';
import { architectureSummary } from './architecture.js';
import { estimateVerification } from './engine/verification-budget.js';
import type { Options, Scan, SymbolRef, View } from './model.js';
import { builtIn, outputWarnings, overshadowing, priorities } from './insights.js';
import { rebuildHint, symbolId, wholeFile } from './meta.js';
import { applicationSource, protectedSource, sourceSpelling } from './languages.js';

const timedFraction = 0.72;
const minimumRounds = 3;
type Cost = Pick<Scan, 'seconds' | 'buildSeconds' | 'warmup'>;

// verify.rs checks the original and the candidate, then warms each of them.
// The control reuses the original build but runs separately in EVERY round.
// Budget builds serially since they may not fit in memory together.
function costs(scan: Cost) {
  const run = Math.max(0.01, scan.seconds);
  const build = scan.buildSeconds ?? 0;
  return {
    setup: 2 * (build + run * (1 + (scan.warmup ?? 0))),
    round: 3 * run,
    probes: 2 * (build + run),
    recorder: 2 * run,
  };
}

// Only estimate unspecified counts. Leave room for staging, tests and retries.
// For instrumented replay allow an extra capture and write trace. Neither
// cached captures nor the parallel write checks are guaranteed.
export function verificationRuns(
  scan: Cost & Pick<Scan, 'runs'>,
  seconds: number,
  scope: 'whole' | 'probes' | 'recorder' = 'whole',
  ceiling = Math.min(15, scan.runs || 7),
) {
  const cost = costs(scan);
  const extra = scope === 'whole' ? 0 : cost[scope];
  const rounds = Math.floor(((seconds - extra) * timedFraction - cost.setup) / cost.round);
  return Math.max(minimumRounds, Math.min(ceiling, rounds));
}

// Automatic capture builds twice (record and replay). Keeping it also means
// two more probes at verification, before the ordinary paired comparison.
// Estimate each from the clean command. Never count instrumented wall time.
export function captureBudgetMs(scan: Cost, remaining: number) {
  const { setup, round, probes } = costs(scan);
  const compare = (setup + minimumRounds * round) / timedFraction;
  const reserve = Math.max(3, Math.ceil(compare + probes));
  const available = remaining - reserve;
  return available < probes ? 0 : Math.floor(available * 1000);
}

export function profileOptions(options: Options, budget?: number): Options {
  const exe = options.argv?.[0]?.split(/[\\/]/).at(-1) ?? '';
  const script = options.argv?.slice(1).find((arg) => !/^-(?:B|E|I|O{1,2}|P|q|s|S|u|v{1,2})$/.test(arg));
  // Only short, direct interpreted workloads skip the argument census.
  // Leave native, transpiled, named and custom drivers to runtime detection.
  const quick =
    options.quick === undefined &&
    budget !== undefined &&
    budget <= 90 &&
    ((/^python(?:\d+(?:\.\d+)*)?(?:\.exe)?$/i.test(exe) && !!script?.match(/^[^-].*\.py$/i)) ||
      (/^node(?:\.exe)?$/i.test(exe) && !!options.argv?.[1]?.match(/\.[cm]?js$/i)));
  return quick ? { ...options, quick: true } : options;
}

type DiagnosisRequest = Pick<Options, 'argv' | 'workload' | 'script' | 'workspace' | 'test' | 'noInfer'>;
const rounded = (seconds: number) => Number(seconds.toPrecision(4));

export function childHighlights(scan: Scan) {
  const rows = scan.childProcesses;
  if (!rows?.length) return;
  const cost = ({ cpuSeconds = 0 }: (typeof rows)[number]) =>
    cpuSeconds >= scan.seconds / 5 ? cpuSeconds : 0;
  return rows
    .toSorted((a, b) => cost(b) - cost(a) || b.seconds - a.seconds)
    .slice(0, 3)
    .map((child) => ({
      ...child,
      durationBasis: child.durationBasis ?? 'caller-wait',
      seconds: rounded(child.seconds),
      cpuSeconds: child.cpuSeconds === undefined ? undefined : rounded(child.cpuSeconds),
      nativeFunctions: child.nativeFunctions?.slice(0, 3),
    }));
}

export function childEvidence(scan: Scan) {
  const processes = childHighlights(scan);
  const child = processes?.[0];
  if (!child) return;
  const image = child.image ?? child.command;
  const native = child.nativeFunctions?.[0];
  const childProfile = child.profiled || !!native;
  const coverage = native
    ? 'Native child samples led by ' + native.name + '.'
    : child.profiled
      ? 'The runtime also collected a profile for this child.'
      : 'Function time inside this child is unknown.';
  const usage =
    child.cpuSeconds === undefined
      ? ''
      : ' Observed child CPU was ' +
        child.cpuSeconds +
        ' s' +
        (child.cpuCount === undefined ? '.' : ' over ' + child.cpuCount + ' launches.');
  const site = child.site ? ' in ' + child.site.file + ':' + (child.line ?? child.site.line) : '';
  const timing =
    child.durationBasis === 'process'
      ? 'Observed child ' + image + ' ran for ' + child.seconds + ' s.'
      : 'Subprocess calls for ' + image + site + ' took ' + child.seconds + ' s in total.';
  return {
    processes,
    child,
    focusChild:
      scan.level === 'workload' ||
      child.seconds >= scan.seconds / 2 ||
      (child.cpuSeconds ?? 0) >= scan.seconds / 2,
    summary: timing + usage + ' ' + coverage,
    followup:
      (childProfile ? 'To isolate the child samples, recover' : 'To attribute the child work, recover') +
      ' the child’s exact argv, working directory and inputs from the launcher. If it can reproduce the workload on its own, run fast_scan with the reviewed child argv and configure checks.build for a project executable.',
  };
}

export function quickCoverage(
  scan: Scan,
  remaining: number,
  request: DiagnosisRequest,
  suggestCensus: boolean,
) {
  if (!scan.quick) return;
  const { snapshotMs, workerMs, analysisMs } = scan.phases ?? { snapshotMs: 0, workerMs: 0, analysisMs: 0 };
  const sampledRun = Math.max(scan.seconds, scan.profileSeconds ?? 0);
  const quickSeconds = Math.max(
    (snapshotMs + workerMs + analysisMs) / 1000,
    (scan.buildSeconds ?? 0) + (3 + (scan.warmup ?? 0)) * scan.seconds + sampledRun,
  );
  const estimatedCensusSeconds = Math.max(1, Math.ceil(sampledRun));
  const estimatedFullScanSeconds = Math.ceil(quickSeconds + estimatedCensusSeconds);
  return {
    limits:
      'Quick mode skipped the call and argument census and used a partial dependency map. Unknown counts and repeated inputs may become visible in a full scan.',
    estimatedCensusSeconds,
    estimatedFullScanSeconds,
    followup: suggestCensus
      ? 'Run the same workload with fast_scan and quick:false if you need argument counts. Allow roughly ' +
        estimatedFullScanSeconds +
        ' s for a fresh scan, with extra time for the full dependency map and instrumentation.'
      : 'Use a full scan when argument counts for the launcher itself would answer your question.',
    ...(suggestCensus && remaining >= estimatedFullScanSeconds && request.argv?.length
      ? { next: { tool: 'fast_scan', effect: 'run', args: { ...request, quick: false, compact: true } } }
      : {}),
  };
}

export function diagnosis(view: View, remaining: number, request: DiagnosisRequest = {}) {
  const { session, scan } = view;
  if (!session || !scan) throw new Error('No measured session available.');
  const warnings = outputWarnings(scan);
  const changed = Object.values(scan.stdoutChecks ?? {}).some((v) => v === false);
  const stable = !changed && !scan.prebuilt && !view.execution?.prebuilt;
  const replay = scan.callReplay?.target;
  const budget = Math.max(0, Math.floor(remaining));
  const { argv, test, build, typecheck } = view.execution ?? {};
  const checkCommands = [test, request.test, build, typecheck];
  const protectedFile = (file: string) => protectedSource(sourceSpelling(file));
  const key = (file: string) => {
    const normalized = posix.normalize(sourceSpelling(file));
    return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
  };
  const checkFiles = new Set(checkCommands.flatMap((command) => command?.map(key) ?? []));
  const appSource = applicationSource([scan.profileArgv, argv, request.argv, ...checkCommands]);
  const allowed = (file: string) => !protectedFile(file) && appSource(sourceSpelling(file));
  const ranked =
    scan.level === 'workload' ? [] : priorities(scan).filter(({ symbol }) => !protectedFile(symbol.file));
  const opportunities =
    scan.level === 'workload'
      ? []
      : (scan.opportunities ?? []).filter(({ focus }) => !protectedFile(focus.file));
  const child = childEvidence(scan);
  const childFirst = !!child && (!ranked.length || child.focusChild);
  const wrapper = childFirst ? child.child.site : undefined;
  const sameSymbol = (a: SymbolRef, b: SymbolRef) => a.line === b.line && symbolId(a) === symbolId(b);
  const inReplay = (focus: SymbolRef) => !!replay && sameSymbol(focus, replay);
  const canEdit = (focus: SymbolRef) =>
    !(wrapper && sameSymbol(focus, wrapper)) &&
    (replay ? inReplay(focus) && !checkFiles.has(key(focus.file)) : allowed(focus.file));
  const candidate = builtIn(scan, ranked, { mode: 'native' });
  // An explicit local recipe can reach an application implementation in the driver.
  // Whole-command patch tools still exclude the invocation and configured check files.
  const builtInTarget =
    candidate &&
    !checkFiles.has(key(candidate.symbol.file)) &&
    !(wrapper && sameSymbol(candidate.symbol, wrapper)) &&
    (!replay || inReplay(candidate.symbol))
      ? candidate.symbol
      : undefined;
  const rewrite = builtInTarget && candidate?.rewrites?.[0];
  const leads = opportunities.filter(
    ({ focus }) => canEdit(focus) || (builtInTarget && sameSymbol(focus, builtInTarget)),
  );
  const selected = (stable && leads.length ? leads : opportunities).slice(0, 3);
  const architecture = stable ? architectureSummary(view.architecture, canEdit) : undefined;
  const repeated =
    stable && !replay && scan.repeatedInputs && allowed(scan.repeatedInputs.file)
      ? scan.repeatedInputs
      : undefined;
  const hot = selected.map((o) => {
    const loc = o.lines?.[0];
    const fn = ranked.find((h) => sameSymbol(h.symbol, o.focus));
    return {
      focus: symbolId(o.focus),
      line: loc?.line ?? o.focus.line,
      kind: o.kind,
      share: rounded(o.share),
      selfShare: rounded(o.selfShare),
      ...(fn?.calls != null ? { calls: fn.calls } : {}),
      evidence: o.evidence,
      ...(!stable || !canEdit(o.focus) ? { readOnly: true } : {}),
      ...(stable && canEdit(o.focus)
        ? {
            experiment: o.operation?.experiment ?? o.suggestion,
            check: o.operation?.validation ?? o.caution,
          }
        : {}),
    };
  });
  const fallback =
    scan.level === 'workload'
      ? [
          ...new Set(scan.hot.filter((h) => h.known && allowed(h.symbol.file)).map((h) => h.symbol.file)),
        ].slice(0, 3)
      : undefined;
  const whole =
    stable &&
    !replay &&
    !!(leads.some(({ focus }) => canEdit(focus)) || fallback?.length || repeated || architecture);
  const verificationBudget = estimateVerification(scan, {
    scope: replay ? 'probes' : 'whole',
    draft: true,
  });
  const short = budget < verificationBudget.minimumSeconds;
  const quick = quickCoverage(scan, budget, request, stable && !childFirst);
  const actions = [];
  if (stable && !short && !childFirst && builtInTarget && rewrite)
    actions.push({
      tool: 'fast_optimize',
      effect: 'run',
      title: rewrite.title,
      args: {
        session,
        mode: 'native',
        focus: symbolId(builtInTarget),
        strategy: rewrite.strategy,
        limit: 1,
        budget,
        compact: true,
      },
    });
  if (whole && !short && !childFirst)
    actions.push({
      tool: 'fast_verify',
      effect: 'run',
      title: 'Supply edits to verify against the full command',
      requires: ['edits'],
      args: { session, whole: true, budget, compact: true },
    });
  if (stable && replay && !protectedFile(replay.file) && canEdit(replay) && !childFirst)
    actions.push({
      tool: 'fast_prepare',
      effect: 'stage',
      title: 'Preserve recorded calls',
      args: { session, mode: 'native', focus: symbolId(replay), compact: true },
    });
  const architectureFocus = architecture?.opportunities[0]?.focus;
  if (architectureFocus)
    actions.push({
      tool: 'fast_status',
      effect: 'read',
      title: 'Inspect the leading call path',
      args: { action: 'context', session, focus: symbolId(architectureFocus), compact: true },
    });
  else if (stable && !actions.length)
    actions.push({
      tool: 'fast_status',
      effect: 'read',
      title: 'Review the saved diagnosis',
      args: { session, compact: true },
    });

  let why = 'Review the measured locations. Confirm which application code the command reaches.';
  let step = 'review';
  let skill = 'fast-optimize';
  if (changed) why = warnings[0] ?? 'Stabilize the workload before optimizing.';
  else if (!stable) {
    why = rebuildHint;
    step = 'rebuild';
  } else if (childFirst) {
    why = child.followup;
    step = 'attribute-child';
    skill = 'fast-profile';
  } else if (short && (whole || replay || rewrite)) {
    why =
      'Plan about ' +
      verificationBudget.minimumSeconds +
      ' s for verification. ' +
      budget +
      ' s left. Preserve your patch and reuse this session with more time, or omit budget for a manually supervised verification.';
  } else if (replay && actions.some((a) => a.tool === 'fast_prepare')) {
    why = 'Preserve call replay. Prepare a draft for the recorded target.';
    step = 'select';
  } else if (whole) {
    why =
      (rewrite ? 'Use the built-in if it fits. ' : '') +
      'For custom changes pass whole:true and edits:[{file,oldText,newText}] to fast_verify. Match the original application code once. Set budget to remaining seconds. Omit attempt.';
    step = 'select';
  } else if (rewrite) {
    why = 'Review the built-in edit and verify it against the measured workload.';
    step = 'select';
  }
  const larger = repeated && ranked[0] ? overshadowing(scan, ranked[0])?.text : undefined;
  const detail = hot[0]?.experiment;
  let summary =
    detail && view.summary?.endsWith(' ' + detail)
      ? view.summary.slice(0, -detail.length).trimEnd() || view.summary
      : view.summary;
  const sampled =
    scan.level !== 'workload' &&
    scan.hot.some((h) => h.sampled !== false && h.total > 0 && h.symbol.name !== wholeFile);
  if (!stable) summary = why;
  else if (childFirst || (child && !sampled)) summary = child.summary;
  else if (repeated)
    summary =
      (larger ? larger + ' ' : '') +
      'Check reuse at the listed callers. Verify later inputs, state and memory.';
  else if (!hot.length)
    summary = sampled
      ? 'Function samples were collected. Review the saved scope for editable application code.'
      : 'Only the command was timed. Check the workload and file candidates.';
  else if (selected[0] !== opportunities[0] && !rewrite)
    summary = 'The leading measurement is outside the editable scope. Start with ' + hot[0]!.focus + '.';
  else if (!hot.some((h) => h.experiment) && !rewrite)
    summary = 'The listed functions are available for inspection. Select application code before editing.';
  if (child && summary !== child.summary) summary = [summary, child.summary].filter(Boolean).join(' ');
  return {
    schema: 1,
    action: 'diagnose',
    session,
    outcome: changed ? 'inconclusive' : 'measured',
    summary,
    command: scan.command,
    seconds: scan.seconds,
    buildSeconds: scan.buildSeconds,
    profileSeconds: scan.profileSeconds,
    level: scan.level,
    quick: !!scan.quick,
    ...(quick ? { quickCoverage: quick } : {}),
    ...(stable && (whole || replay || rewrite)
      ? { verificationBudget: { ...verificationBudget, remainingSeconds: budget } }
      : {}),
    ...(child ? { childProcesses: child.processes, childFollowup: child.followup } : {}),
    stdoutChecks: scan.stdoutChecks,
    checks: scan.checks,
    ...(scan.importSites ? { importSites: scan.importSites } : {}),
    ...(repeated ? { repeatedInputs: repeated } : {}),
    ...(architecture ? { architecture } : {}),
    hot,
    candidates: fallback,
    warnings: [
      ...warnings,
      ...scan.notes.slice(0, 2).map((s) => (s.length > 220 ? s.slice(0, 219) + '…' : s)),
    ],
    coach: { skill, step, why },
    actions,
  };
}
