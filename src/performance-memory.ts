import { recountRounds } from './calibration.js';
import { passedReview } from './checks/binding.js';
import { lstatSync, opendirSync } from 'node:fs';
import { isDeepStrictEqual } from 'node:util';
import { savesStorage } from './insights.js';
import { trialLimits } from './limits.js';
import type { Attempt, Objective, Session, Timing } from './model.js';
import { idPattern, symbolId } from './meta.js';
import { objective, sameObjective, type Experiment } from './optimizer.js';
import { intervalStatus, judgeResource } from './regression/resources.js';
import { sessionFile } from './session-storage.js';
import type { Vault } from './workspace.js';

export type PerformanceMemory = {
  sessions: number;
  kept: number;
  rejected: number;
  matched: number;
  moved: number;
};

const horizon = 30 * 24 * 60 * 60 * 1000;
const digest = (v: unknown) => typeof v === 'string' && /^[a-f0-9]{64}$/.test(v);
const positive = (v: number) => Number.isFinite(v) && v > 0;
const timestamp = (v?: string) =>
  typeof v === 'string' && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(v) ? Date.parse(v) : NaN;

// Read only this user's own entries of the expected type. Windows has no
// numeric owner, so there the check rejects links and other entry types only.
function owned(path: string, kind: 'isDirectory' | 'isFile') {
  const stat = lstatSync(path);
  const me = process.getuid?.();
  return stat[kind]() && (me === undefined || stat.uid === me) ? stat : undefined;
}

// Vault.list checks every file. An optional hint should have a fixed I/O budget
// even in a large or damaged store. Session IDs sort newest first in reverse.
function* recent(vault: Vault, current: string) {
  if (!owned(vault.home, 'isDirectory')) return;
  const dir = opendirSync(vault.home);
  const ids: string[] = [];
  try {
    for (let n = 0; ; n++) {
      const row = dir.readSync();
      if (!row) break;
      if (n === 1024) return;
      if (row.isDirectory() && row.name !== current && idPattern.test(row.name)) ids.push(row.name);
    }
  } finally {
    dir.closeSync();
  }
  let bytes = 12 * 1024 * 1024;
  let slots = 16;
  // A failed scan can leave a reserved folder without a session. Spend a slot
  // only on a real record, and never probe more than 64 folders.
  for (const id of ids.sort().reverse().slice(0, 64)) {
    if (!slots) break;
    try {
      const folder = vault.dir(id);
      // Do not rely on the directory entry type for links and junctions.
      if (!owned(folder, 'isDirectory')) continue;
      const path = sessionFile(folder);
      const file = path && owned(path, 'isFile');
      if (!file) continue;
      slots--;
      if (file.size > Math.min(bytes, 4 * 1024 * 1024)) continue;
      bytes -= file.size;
      yield vault.load(id);
    } catch {
      // Partial, unreadable and foreign sessions carry no evidence.
    }
  }
}

// Compare the actual argv arrays and the resolved checks, including inferred
// package scripts. A display command alone loses argument boundaries.
function workload({
  tree,
  engine,
  memoryEligible,
  request: o,
  execution,
  modules,
  scan,
  search,
  reviewPlan,
  objective,
}: Session) {
  if (memoryEligible === false) return;
  if (scan.callReplay || o.noMemory || Object.values(scan.stdoutChecks ?? {}).includes(false)) return;
  if (search && (!sameObjective(objective, search) || !isDeepStrictEqual(search.reviewPlan, reviewPlan)))
    return;
  if (search?.objectives && o.objectives && !isDeepStrictEqual(search.objectives, o.objectives)) return;
  return JSON.stringify({
    engine,
    tree,
    execution,
    modules,
    reviewPlan,
    objectives: search?.objectives ?? o.objectives,
    goal: o.goal ?? o.objectives?.[0] ?? 'speed',
    argv: o.argv,
    workload: o.workload,
    test: o.test,
    script: o.script,
    workspace: o.workspace,
    noInfer: o.noInfer,
    profileCommand: o.profileCommand,
    whole: o.whole,
    calls: o.calls,
    inputs: o.inputs,
    alloc: o.alloc,
    quick: o.quick,
    scenario: o.scenario,
    mode: o.mode,
    runs: o.runs,
    gain: o.gain,
    scan: {
      command: scan.command,
      workload: scan.workload,
      level: scan.level,
      profile: scan.profileArgv,
      build: scan.built,
      tests: scan.tests,
      checks: scan.checks,
      quick: scan.quick,
      stdout: scan.stdoutPolicy,
      compared: scan.stdoutChecks,
      runs: scan.runs,
      gain: scan.gain,
    },
  });
}

type Site = Pick<Attempt, 'focus' | 'runtime' | 'additional' | 'choice'>;
function key({ focus, runtime, additional, choice }: Site) {
  if (choice?.available !== true || choice.kind !== 'local' || !choice.rewrite) return;
  if (additional !== undefined && (!Array.isArray(additional) || additional.length > 7)) return;
  const targets = [{ focus, runtime, rewrite: choice.rewrite }, ...(additional ?? [])];
  return JSON.stringify([
    choice.language,
    choice.strategy,
    targets.map(({ focus, runtime, rewrite }) => ({
      focus,
      runtime,
      id: rewrite?.id,
      line: rewrite?.line,
      strategy: rewrite?.strategy,
    })),
  ]);
}

function median(values: number[]) {
  const sorted = values.toSorted((a, b) => a - b);
  const mid = Math.floor(values.length / 2);
  return values.length % 2 ? sorted[mid]! : sorted[mid - 1]! / 2 + sorted[mid]! / 2;
}

function consistent(s: Session, t: Timing) {
  const runs = t.samples.base.length;
  const start = s.request.runs ?? s.scan.runs;
  if (t.extendedFrom !== undefined && (s.request.runs !== undefined || t.extendedFrom >= runs))
    return false;
  // A verdict settled early took fewer rounds than planned. It is only possible without a fixed count.
  if (
    t.settled &&
    (s.request.runs !== undefined || t.extendedFrom !== undefined || t.settled.after !== runs)
  )
    return false;
  if ((t.extendedFrom ?? t.settled?.planned ?? runs) !== start || runs < 3 || runs > 100) return false;
  const close = (x: number, y: number) => positive(y) && Math.abs(x - y) <= 1e-10 * Math.max(x, y);
  return (
    t.minGain === (s.request.gain ?? s.scan.gain) &&
    [t.before, t.after, t.speedup, t.low, t.high, t.noise].every(positive) &&
    t.low <= t.speedup &&
    t.speedup <= t.high &&
    (t.memoryRatio === null || positive(t.memoryRatio)) &&
    [t.samples.base, t.samples.trial, t.samples.control].every(
      (row) => Array.isArray(row) && row.length === runs && row.every(positive),
    ) &&
    close(t.before, median(t.samples.base)) &&
    close(t.after, median(t.samples.trial)) &&
    close(t.speedup, t.before / t.after) &&
    (t.recheck === undefined || t.recheck.agrees === true) &&
    // A stored round count must be the one the saved runs give.
    (t.paired === undefined || recountRounds(t)?.matches === true)
  );
}

// Only the latest measured result counts. In particular a rejected build,
// behavior mismatch or unavailable counter is not evidence of a slowdown.
function evidence(s: Session, a: Attempt, desired: Objective, since: number, until: number) {
  const { goal, slowdown } = desired;
  const result = a.result;
  const at = timestamp(a.verifiedAt);
  if (!result?.timing || (result.status !== 'keep' && result.status !== 'rejected')) return;
  const { status, level, replay, observed, timing: t } = result;
  if (
    !(at >= since && at <= until) ||
    a.implementation !== 'builtin' ||
    // A recheck can follow an interrupted first run, before the original
    // implementation was sealed. Only first-pass measurements may vote.
    a.previous !== undefined ||
    !digest(a.patch) ||
    !sameObjective(a.objective, desired) ||
    !isDeepStrictEqual(a.reviewPlan, s.reviewPlan) ||
    (status === 'keep' && !passedReview(s.reviewPlan, a)) ||
    t.goal !== goal ||
    t.maxSlowdown !== slowdown ||
    !consistent(s, t)
  )
    return;
  if (level !== (s.scan.level === 'replay' ? 'replay' : 'workload')) return;
  if (level === 'replay' && !(replay && Number.isSafeInteger(replay.recorded) && replay.recorded > 0))
    return;
  if (!observed || !['exact', 'filtered', 'ignored', 'empty'].includes(observed.stdout)) return;
  if (![observed.files, observed.state].every((n) => Number.isSafeInteger(n) && n >= 0)) return;
  if (
    level === 'workload' &&
    !['exact', 'filtered'].includes(observed.stdout) &&
    !observed.files &&
    !observed.state
  )
    return;
  for (const { focus } of [a, ...(a.additional ?? [])]) {
    const pair = a.files?.[focus.file];
    if (!Array.isArray(pair) || pair.length !== 2 || !pair.every(digest) || pair[0] === pair[1]) return;
  }
  const limits = trialLimits(desired, t);
  if (!isDeepStrictEqual(limits, t.limits) || limits?.status === 'inconclusive') return;
  if (limits?.status === 'exceeded') return status === 'rejected' ? status : undefined;
  const clears = (low: number, noise: number) => low > Math.max(1 + noise, 1 / (1 - t.minGain));
  if (goal === 'speed' || goal === 'balanced') {
    // A change kept on the rounds it won counts too, once the count is confirmed from the runs.
    const rounds = t.paired?.proves ? recountRounds(t) : undefined;
    if (status === 'keep' && (clears(t.low, t.noise) || (rounds?.proves && rounds.matches))) return status;
    if (status === 'rejected' && t.high < 1 / (1 + t.noise)) return status;
  } else {
    if (slowdown === undefined) return;
    const time = intervalStatus(t.low, t.high, t.noise, slowdown);
    const metric = judgeResource(t, goal, 0);
    const reading = t.resources?.[goal];
    if (metric.runs === undefined || reading?.low == null || reading.noise == null) return;
    if (status === 'keep' && time === 'pass' && clears(reading.low, reading.noise)) return status;
    if (status === 'rejected' && (time === 'regression' || metric.status === 'regression')) return status;
  }
}

export function rankWithMemory(
  vault: Vault,
  session: Session,
  queue: Experiment[],
): { queue: Experiment[]; memory?: PerformanceMemory } {
  const o = session.request;
  if (
    queue.length < 2 ||
    o.noMemory ||
    o.session ||
    o.agent ||
    o.focus ||
    o.also ||
    o.bundle ||
    o.target ||
    o.strategy ||
    o.calls ||
    o.mode === 'port' ||
    o.goal === 'size' ||
    o.goal === 'cost' ||
    session.root !== vault.root ||
    !/^[a-f0-9]{40}(?:[a-f0-9]{24})?$/.test(session.tree)
  )
    return { queue };
  const desired = objective(session.objective ?? session.search ?? o);
  const match = workload(session);
  const until = timestamp(session.created);
  const oldest = Date.now() - horizon;
  if (!match || !(until >= oldest && until <= Date.now())) return { queue };
  const runtimeTargets = new Map(
    session.scan.hot.filter((h) => h.runtime).map((h) => [symbolId(h.symbol), h.runtime]),
  );
  const rows = queue.map((trial) => {
    const { plan, choice } = trial;
    const runtime = runtimeTargets.get(symbolId(plan.focus));
    return {
      trial,
      id: key({ ...plan, choice, runtime }),
      storage: desired.goal === 'memory' && savesStorage(choice.rewrite),
      kept: 0,
      rejected: 0,
    };
  });
  const index = new Map(rows.map((row) => [row.id, row]));
  if (index.has(undefined) || index.size !== rows.length) return { queue };
  const memory: PerformanceMemory = { sessions: 0, kept: 0, rejected: 0, matched: 0, moved: 0 };
  try {
    for (const prior of recent(vault, session.id)) {
      try {
        const since = timestamp(prior.created);
        if (
          !(since >= oldest && since < until) ||
          !sameObjective(prior.objective, desired) ||
          workload(prior) !== match ||
          !Array.isArray(prior.attempts) ||
          !Array.isArray(prior.comparison)
        )
          continue;
        const compared = new Set(prior.comparison.slice(-64));
        // Collect first. A record that throws part-way must not leave votes
        // that depend on where the damaged attempt happens to sit.
        const votes = new Map<(typeof rows)[number], 'kept' | 'rejected'>();
        for (const a of prior.attempts.slice(-64).reverse()) {
          if (!a || typeof a.id !== 'string' || !/^a[1-9]\d*$/.test(a.id) || !compared.has(a.id)) continue;
          const row = index.get(key(a));
          if (!row || votes.has(row)) continue;
          const outcome = evidence(session, a, desired, since, until);
          if (outcome) votes.set(row, outcome === 'keep' ? 'kept' : 'rejected');
        }
        if (votes.size) memory.sessions++;
        for (const [row, count] of votes) {
          row[count]++;
          memory[count]++;
        }
      } catch {
        // A malformed saved record cannot block a fresh optimization.
      }
    }
  } catch {
    return { queue };
  }
  if (!memory.sessions) return { queue };

  // Two neutral votes temper a one-off result. Ties keep the planner's order.
  // For memory goals, preserve the slots reserved for storage-saving edits.
  const score = (r: (typeof rows)[number]) => (r.kept - r.rejected) / (r.kept + r.rejected + 2);
  const ranked = queue.slice();
  for (const storage of [true, false]) {
    const group = rows.filter((r) => r.storage === storage).sort((a, b) => score(b) - score(a));
    let next = 0;
    rows.forEach((row, i) => {
      if (row.storage === storage) ranked[i] = group[next++]!.trial;
    });
  }
  memory.matched = rows.filter((r) => r.kept || r.rejected).length;
  memory.moved = ranked.filter((trial, i) => trial !== queue[i]).length;
  return { queue: ranked, memory };
}
