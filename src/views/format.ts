import { uncertainTiming } from '../meta.js';
import type { Attempt, Result } from '../model.js';
import { pct } from '../terminal.js';
import { homedir } from 'node:os';

/** How long ago a session was saved, in the largest unit that fits. Older than a month reads as its date. */
export function age(created: string, now = Date.now()) {
  const then = Date.parse(created);
  if (!Number.isFinite(then)) return '';
  const seconds = Math.max(0, (now - then) / 1000);
  if (seconds < 60) return 'just now';
  if (seconds < 3600) return Math.floor(seconds / 60) + ' min ago';
  if (seconds < 86400) return Math.floor(seconds / 3600) + ' h ago';
  const days = Math.floor(seconds / 86400);
  if (days <= 30) return days === 1 ? '1 day ago' : days + ' days ago';
  return new Date(then).toISOString().slice(0, 10);
}
export const shortenHome = (path: string) =>
  path.startsWith(homedir()) ? '~' + path.slice(homedir().length) : path;

// Describe the difference between medians. Only the worker decides whether it
// is reliable enough to accept, and a zero baseline has no percentage change.
export function difference(before: number, after: number, format: (n: number) => string) {
  const delta = Math.abs(before - after);
  if (!delta) return 'No change';
  const amount = format(delta) + (after < before ? ' less' : ' more');
  if (!before) return amount;
  const share = delta / before;
  return amount + ' (' + (share < 0.0005 ? '<0.1%' : pct(share)) + ')';
}

// A port can also deliver build outputs which don't appear in the source diff.
export function buildOutputs(a: Attempt) {
  const patch = new Set(a.paths);
  return Object.keys(a.files ?? {}).filter((path) => !patch.has(path));
}

/**
 * The line of a failed check that says what went wrong. A compiler first prints what it is doing, and
 * "build failed. Compiling app v0.1.0" sends the reader back to an edit that may be fine.
 */
export function failureLine(reason: string) {
  const [first = '', ...rest] = reason.split('\n');
  const failed = /^(.*?\b(?:build|lint|typecheck|test) failed\.) (.*)$/.exec(first);
  const error = /^\s*(?:\S+: )?(?:fatal )?error\b.*:/i;
  if (!failed || error.test(failed[2]!)) return first;
  const line = rest.find((text) => error.test(text));
  return line ? failed[1] + ' ' + line.trim() : first;
}

export function why(result: Result) {
  const reason = failureLine(result.reason);
  const timing = uncertainTiming(result);
  if (timing)
    return timing.promising
      ? 'The typical run was faster, but the improvement varied too much to verify.'
      : 'The timings did not show a reliable improvement above the required minimum.';
  if (/^candidate output, state or exit status differs from original$/i.test(reason))
    return 'The output, state or exit status changed. Compare both versions with the same input before retrying.';
  if (/^(base|control) output, state or exit status differs from original$/i.test(reason))
    return 'The original command gave different results across runs. Use repeatable inputs and output.';
  switch (reason) {
    case 'insufficient whole-workload evidence. Print a deterministic result or declare outputs or state in fast.toml':
      return 'No result to compare. Print a repeatable result or declare output files or state in fast.toml.';
    case 'missing peak memory samples':
      return 'Peak memory could not be checked. Try a longer command before verifying again.';
    case 'memory budget exceeded':
      return 'Peak memory grew beyond the allowed limit. Reduce the memory used by the edit.';
    case 'slower than baseline':
      return 'The edited command took longer. Try a different change.';
    case 'timing uncertainty crosses the slowdown limit':
      return 'The command may be slower than allowed. Measure again on a quiet machine.';
    case 'control timing noise exceeds the slowdown limit. Repeat with a steadier workload':
      return 'The original command varied more than the allowed slowdown. Keep inputs and machine load steady.';
    case 'elapsed time exceeds the requested slowdown limit':
      return 'The command ran slower than allowed. Reduce the extra work in the edited version.';
    case 'resource savings did not clear noise and the minimum gain':
      return 'The measurements did not show a reliable saving above the required minimum.';
    case 'GPU counters cover only the direct process and the workload started children':
      return 'Child processes were outside the GPU measurement. Run the GPU program directly.';
    default:
      return reason;
  }
}
