import { mkdir, rm } from 'node:fs/promises';
import { join } from 'node:path';
import type { Hot, Scan } from '../model.js';
import { symbolId } from '../meta.js';
import { firstParents, localGit } from '../regression/git.js';
import { compareAll, type Check, type Metric } from './measure.js';
import { inScope, relative, type Workload } from './policy.js';
import { planReview, privatePair, type Plan } from './revisions.js';

export type Fault = { workload: Workload; metric: Metric };
export type Boundary = {
  from: string;
  to: string;
  adjacent: boolean;
  probes: { commit: string; status: 'pass' | 'regression' | 'inconclusive' }[];
};
export type Hotspot = {
  file: string;
  line: number;
  name: string;
  share: number;
  calls?: number;
};
export function primaryFault(plan: Plan, checks: Check[]): Fault | undefined {
  const failures = checks.flatMap((c) =>
    c.rows
      .filter((r) => r.status === 'regression')
      .map((row) => ({ row, id: c.id, excess: (row.low ?? 0) - (row.limit ?? 0) })),
  );
  const top = failures.sort((a, b) => b.excess - a.excess)[0];
  const workload = plan.policy.workloads.find((w) => w.id === top?.id);
  if (top && workload) return { workload, metric: top.row.metric };
}

// Keep the workload, metric and original baseline fixed. Never move a bound
// when a midpoint is noisy, changes the policy, or fails a behavior check.
export async function locate(
  plan: Plan,
  fault: Fault,
  folder: string,
  signal: AbortSignal,
): Promise<Boundary | undefined> {
  const { baseline, head, base } = plan.range;
  const chain = await firstParents(plan.root, baseline, head, signal);
  let lo = 0,
    hi = chain.length - 1;
  const probes: Boundary['probes'] = [];
  while (hi - lo > 1 && probes.length < 4) {
    signal.throwIfAborted();
    const mid = Math.floor((lo + hi) / 2);
    const commit = chain[mid]!;
    const tmp = join(folder, 'probe-' + probes.length);
    await mkdir(tmp, { mode: 0o700 });
    let status: Boundary['probes'][number]['status'] = 'inconclusive';
    try {
      const snapshot = await planReview(plan.repo, base, commit, signal);
      if (
        !snapshot.protectedInput &&
        snapshot.range.baseline === baseline &&
        snapshot.range.policyHash === plan.range.policyHash
      ) {
        if (!snapshot.changed.size) status = 'pass';
        else {
          const pair = await privatePair(snapshot, tmp, signal);
          const [trial] = await compareAll(pair, snapshot, pair.head, signal, [fault.workload]);
          const row = trial?.rows.find((r) => r.metric === fault.metric);
          if (row?.status === 'pass' || row?.status === 'regression') status = row.status;
        }
      }
    } catch {
      signal.throwIfAborted();
    } finally {
      await rm(tmp, { recursive: true, force: true, maxRetries: 4 });
    }
    probes.push({ commit, status });
    if (status === 'inconclusive') break;
    if (status === 'pass') lo = mid;
    else hi = mid;
  }
  return { from: chain[lo]!, to: chain[hi]!, adjacent: hi === lo + 1, probes };
}

function changedRegions(diff: string) {
  const lines: [number, number][] = [];
  const deletedAfter: number[] = [];
  for (const match of diff.matchAll(/^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/gm)) {
    const removed = Number(match[1] ?? 1);
    const start = Number(match[2]);
    const count = Number(match[3] ?? 1);
    if (start > 0 && count > 0) lines.push([start, start + count - 1]);
    else if (start > 0 && removed > 0 && count === 0) deletedAfter.push(start);
  }
  return { lines, deletedAfter };
}

export function changedLines(diff: string): [number, number][] {
  return changedRegions(diff).lines;
}

export async function findHotspot(plan: Plan, scan: Scan, signal: AbortSignal): Promise<Hot | undefined> {
  const hunks = new Map<string, ReturnType<typeof changedRegions>>();
  const hot = scan.hot
    .filter(
      (h) =>
        h.known &&
        h.self > 0 &&
        h.share > 0 &&
        h.share <= 1 &&
        plan.changed.has(h.symbol.file) &&
        relative.safeParse(h.symbol.file).success &&
        /^[A-Za-z_$][\w.$]{0,119}$/.test(h.symbol.name) &&
        !inScope(h.symbol.file.toLowerCase(), plan.inputs.paths),
    )
    .sort((a, b) => b.self - a.self);
  for (const h of hot.slice(0, 40)) {
    const { file, line } = h.symbol;
    const end = scan.links?.[symbolId(h.symbol)]?.endLine ?? line;
    if (!Number.isSafeInteger(line) || line < 1 || !Number.isSafeInteger(end) || end < line) continue;
    if (!hunks.has(file)) {
      const diff = await localGit(
        plan.root,
        [
          'diff',
          '--no-ext-diff',
          '--no-textconv',
          '--no-color',
          '--no-renames',
          '--relative',
          '--unified=0',
          '--inter-hunk-context=0',
          plan.range.baseline,
          plan.range.head,
          '--',
          file,
        ],
        signal,
      );
      hunks.set(file, changedRegions(diff));
    }
    const { lines, deletedAfter } = hunks.get(file)!;
    if (lines.some(([a, b]) => line <= b && end >= a)) return h;
    // Git represents a deletion as a gap after a surviving line. Both sides
    // must lie in this measured function. A boundary between functions, or
    // a symbol without a known extent, cannot identify the changed function.
    if (deletedAfter.some((gap) => line <= gap && gap < end)) return h;
  }
}
