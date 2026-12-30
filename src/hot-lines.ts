import type { Hot } from './model.js';

/** The part of the run that is over when this function and what it calls take no time. */
export const reach = (h: Hot) => (h.self > 0 ? h.share * Math.max(1, h.total / h.self) : h.share);

// Patterns whose cost is paid on the very line they are found at.
const onItsLine = new Set([
  'linear-search-in-loop',
  'sort-in-loop',
  'regex-compile-in-loop',
  'deep-copy-in-loop',
  'serialize-in-loop',
  'queue-on-array-in-loop',
  'string-concat-in-loop',
]);
/** The part of the run in a function and everything below it, on the scale of its lines. */
export const whole = (h: Hot) => Math.max(reach(h), h.lines?.[0]?.[1] ?? 0);
/**
 * Slow patterns of a function, the one that costs the most first. Where the profile knows the lines, a
 * pattern on a line that took next to nothing is left out: it is real, and it is not what is slow.
 */
export function costly<T extends { kind: string; line: number }>(h: Hot, patterns: T[]): T[] {
  const lines = h.lines;
  // A profile that places little of the time cannot rule a line out.
  if (!lines?.length || lines.reduce((sum, [, share]) => sum + share, 0) < whole(h) * 0.5) return patterns;
  const spent = (p: T) => lines.find(([line]) => line === p.line)?.[1] ?? 0;
  return patterns.filter((p) => !onItsLine.has(p.kind) || spent(p) > 0).sort((a, b) => spent(b) - spent(a));
}
