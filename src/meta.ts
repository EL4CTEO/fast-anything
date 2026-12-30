import type { Attempt, Result, SymbolRef, Timing, ReplayCounts } from './model.js';
export const version = '4.5.0';
export const rebuildHint =
  'Set checks.build in fast.toml and run a project-relative output excluded from the snapshot. Rescan so edits reach the measured program.';
export const modes = ['auto', 'native', 'port'] as const;
// A session or trial ID. The schema in model.ts and the plain check in workspace.ts both read it here.
export const idPattern = /^[a-z0-9-]{1,48}$/;
// These two read the machine, never the project's saved data, so a folder that contains that data does not stop them.
// The worker's words when a function's calls could not be recorded, so verification has nothing to replay.
export const unrecorded = /no replayable calls were recorded/i;
export const inventory = (command?: string) => command === 'doctor' || command === 'languages';
export const commands = [
  'doctor',
  'languages',
  'init',
  'inspect',
  'check',
  'scan',
  'scale',
  'context',
  'plan',
  'prepare',
  'verify',
  'go',
  'optimize',
  'size',
  'resources',
  'noise',
  'leaks',
  'service',
  'guard',
  'investigate',
  'studio',
  'status',
  'history',
  'compare',
  'diff',
  'report',
  'apply',
  'undo',
] as const;
// Options that only some commands take, by group. Their schemas are in model.ts, which the compiler
// holds to these names; a command that takes none of them does not load it.
export const searchNames = ['autonomous', 'noMemory', 'objectives', 'confirm'] as const;
export const checkNames = ['checks', 'only', 'dryRun', 'planHash'] as const;
export const artifactNames = [
  'artifact',
  'compare',
  'delivery',
  'baselineDelivery',
  'downloads',
  'pricePerGb',
  'storagePerGb',
  'months',
  'currency',
  'maxBytes',
] as const;
export const searchKeys: ReadonlySet<string> = new Set(searchNames);
export const checkKeys: ReadonlySet<string> = new Set(checkNames);
export const artifactKeys: ReadonlySet<string> = new Set(artifactNames);
// A trial can cover a whole file: when no function was timed, or when only its stdin cases are compared.
// It is saved under one of these names. People read the file.
export const wholeFile = '[workload]';
const isFile = (s: SymbolRef) => s.name === wholeFile || s.name === '[stdin]';
const topLevel = /^(<module>|\(module\))$/;
/** A name a reader can find: code outside any function is known by its file. */
export const subject = (s: SymbolRef) => (isFile(s) || topLevel.test(s.name) ? s.file : s.name);
/** The title of a finding with top-level code named by its file, when it is about one place only. */
export const issueTitle = (issue: { title: string; targets: SymbolRef[] }) => {
  const files = new Set(issue.targets.filter((t) => topLevel.test(t.name)).map((t) => t.file));
  return files.size === 1
    ? issue.title.replace(/`(?:<module>|\(module\))`/g, () => '`' + [...files][0] + '`')
    : issue.title;
};
// A service scenario runs through our own driver. People chose the scenario, not the driver's path.
export const commandLabel = (command: string) =>
  command.replace(/^.*[\\/]service[\\/]driver\.js"? (.+) --supervised$/, 'Local service · $1');
export const scopeId = (s: SymbolRef) => (isFile(s) ? s.file : symbolId(s));
export function replayTitle(adapter?: string) {
  return adapter === 'command' ? 'Command replay' : 'Call replay';
}
export function replayLabel(p: ReplayCounts) {
  const n = p.recorded + p.generated + (p.provided ?? 0);
  if (!p.adapter) return n + ' replayed calls';
  return (
    p.adapter +
    ' · ' +
    (p.provided ? p.provided + ' provided' : p.recorded + ' distinct recorded') +
    ' · ' +
    p.generated +
    ' generated · ' +
    p.skipped +
    ' skipped · ' +
    (p.adapter === 'command' ? 'stdout for each input' : 'return values and argument mutations')
  );
}

// A replay keep can still have surviving or inconclusive mutation trials.
// Use the worker's aggregate once, including for multi-target patches.
export function replayWarning(result?: Result) {
  const p = result?.replay;
  if (
    result?.status === 'keep' &&
    result.level !== 'workload' &&
    p &&
    Number.isSafeInteger(p.caught) &&
    Number.isSafeInteger(p.mutants) &&
    p.caught >= 0 &&
    p.caught < p.mutants
  )
    return `Limited replay coverage. Caught ${p.caught} of ${p.mutants} planted errors.`;
}

export function timingWarning(result?: Result) {
  const window = result?.timing?.slowerAfterTrial;
  if (result?.status === 'keep' && (window === 1 || window === 2))
    return 'Original runs after the trial were slower. Finish background work and reset shared state before rechecking.';
}

export function verificationWarning(result?: Result) {
  return [replayWarning(result), timingWarning(result)].filter(Boolean).join(' ') || undefined;
}

export function sensitivity(p: Result['replay']): string[] {
  const origins = { recorded: 'workload', test: 'project test', edge: 'boundary', fuzz: 'generated' };
  return (p?.targets ?? []).flatMap(({ source, counts }) => {
    const mix = counts.witnessMix;
    if (!mix || !counts.mutations?.length) return [];
    return [
      source + ' · ' + counts.witnesses + ' sensitivity checks per error at most',
      [
        mix.recorded + ' workload',
        mix.test + ' from tests',
        mix.edge + ' boundary',
        mix.fuzz + ' generated',
      ].join(' · ') +
        ' (' +
        mix.raised +
        ' raised exceptions)',
      ...counts.mutations.map((m) => {
        const from = m.origin ? ' by a ' + origins[m.origin] + ' case' : '';
        const diff = m.mismatch ? ' · different ' + m.mismatch : '';
        return (
          m.id +
          ' · ' +
          m.kind +
          ' at line ' +
          m.line +
          ' · ' +
          m.status +
          from +
          diff +
          ' · ' +
          m.tried +
          ' tried'
        );
      }),
    ];
  });
}

export function trialName(a: Attempt) {
  if (a.implementation === 'custom') return 'Custom edit · ' + a.choice.language;
  if (a.implementation === 'editor') return 'Editor · ' + a.choice.language;
  if (a.additional?.length) return 'Combined · ' + (a.additional.length + 1) + ' functions';
  return a.choice.rewrite?.title ?? [a.choice.language, a.choice.strategy].filter(Boolean).join(' / ');
}
// Keep the plain timing summaries together. The checkout thread uses this module too.
// A fixed schedule, a legacy count or a missing draw cannot support odds.
export function drawnSeed(draw?: { order?: string; orderSeed?: string }) {
  if (
    draw?.order === 'drawn' &&
    typeof draw.orderSeed === 'string' &&
    /^[a-f0-9]{16}$/.test(draw.orderSeed)
  )
    return draw.orderSeed;
}

// Keep exactly the same strict threshold (including rounding) in the recount and in reports.
export function rawWins({ base, trial, control }: Timing['samples'], bar: number) {
  return trial.filter((time, i) => time * bar < Math.min(base[i]!, control[i]!)).length;
}

// Report the source of the count even for an incomplete saved session. Only give a second
// count when all three series are present, including every control run.
export function loadAdjustment(t: Timing) {
  const { paired } = t;
  if (!paired?.load || !Number.isFinite(paired.load.slope) || paired.load.slope <= 0) return;
  const n = paired.rounds;
  const complete = (values: number[]) =>
    Array.isArray(values) &&
    values.length === n &&
    Array.from(values).every((v) => Number.isFinite(v) && v > 0);
  const valid =
    n >= 3 &&
    n <= 100 &&
    Number.isFinite(t.minGain) &&
    t.minGain >= 0 &&
    t.minGain < 1 &&
    [t.samples?.base, t.samples?.trial, t.samples?.control].every(complete);
  return { loadAdjusted: true, rawWins: valid ? rawWins(t.samples, 1 / (1 - t.minGain)) : undefined };
}

export function loadNote(t: Timing) {
  const adjustment = loadAdjustment(t);
  if (!adjustment) return '';
  return adjustment.rawWins === undefined
    ? ' (adjusted for machine load)'
    : ' (adjusted for machine load, ' + adjustment.rawWins + ' before adjustment)';
}

// Explain the worker's timing rule. Only the worker assigns a verdict.
export function timingThreshold(t: Timing) {
  if (t.goal && t.goal !== 'speed' && t.goal !== 'balanced') return;
  if (!(t.noise > 0 && t.minGain >= 0 && t.minGain < 1 && t.low > 0)) return;
  const noise = 1 + t.noise,
    gain = 1 / (1 - t.minGain);
  return {
    ratio: Math.max(noise, gain),
    basis: noise >= gain ? ('noise' as const) : ('minimum gain' as const),
  };
}
export function uncertainTiming(r?: Result) {
  if (r?.status !== 'inconclusive' || r.reason !== 'gain did not clear noise and minimum gain' || !r.timing)
    return;
  const threshold = timingThreshold(r.timing);
  if (!threshold) return;
  const { low, speedup } = r.timing;
  const display = (value: number) => value.toFixed(3) + '×';
  const boundary =
    display(low) === display(threshold.ratio)
      ? 'The 95% lower bound did not clear the ' + threshold.basis + ' threshold.'
      : '95% lower bound ' +
        display(low) +
        ' · ' +
        threshold.basis +
        ' threshold ' +
        display(threshold.ratio);
  // Say how the rounds went too: a near miss there is the other reason to ask for more runs.
  const won = r.timing.paired;
  const rounds = won
    ? ' · won ' + won.wins + ' of ' + won.rounds + ' paired rounds' + loadNote(r.timing)
    : '';
  return {
    message: boundary + rounds,
    promising: speedup > threshold.ratio || (won !== undefined && !!drawnSeed(won) && won.chance <= 0.05),
  };
}

export const symbolId = (t: SymbolRef) => t.file + '::' + t.name;

// The recorder names the executed symbol. The user edits its source, which
// may be different after a build. Never guess which member failed to record.
export function missingReplay(a: Attempt, reason: string): SymbolRef | undefined {
  const missed = 'inconclusive replay. Cases missed every planted bug for ';
  const incomplete = 'inconclusive replay. Could not complete any planted error checks for ';
  const mixed = 'inconclusive replay. No planted errors caught for ';
  let failed: string | undefined;
  if (reason.startsWith(missed)) failed = reason.slice(missed.length);
  else if (reason.startsWith(incomplete)) failed = reason.slice(incomplete.length);
  else if (reason.startsWith(mixed))
    failed = /^(.+)\. Survived \d+, incomplete checks \d+$/.exec(reason.slice(mixed.length))?.[1];
  if (!unrecorded.test(reason) && !failed) return;
  const targets = [a, ...(a.additional ?? [])];
  if (targets.length === 1 && unrecorded.test(reason)) return a.focus;
  const matches = targets.filter(
    (h) =>
      failed === symbolId(h.runtime ?? h.focus) ||
      reason.includes('no replayable calls were recorded for ' + symbolId(h.runtime ?? h.focus) + '. '),
  );
  if (matches.length === 1) return matches[0]!.focus;
}
