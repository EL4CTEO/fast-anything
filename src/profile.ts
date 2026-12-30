import { join } from 'node:path';
import { atomic, clean } from './system.js';
import type { Scan, Session } from './model.js';

export type ProfileFormat = 'folded' | 'speedscope';
export type ProfileFile = { format: ProfileFormat; path: string; stacks: number; seconds: number };
type Flame = Scan['flame'];

// Saved stacks hold frame names from the root to the leaf and seconds.
// Merge repeats so each stack is written once.
function stacks(flame: Flame | undefined) {
  const merged = new Map<string, { frames: string[]; seconds: number }>();
  for (const [names, seconds] of flame ?? []) {
    if (!names.length || !(seconds > 0) || !Number.isFinite(seconds)) continue;
    // ';' separates frames. A line break ends a stack in the folded format,
    // and some readers treat the Unicode separators as one too.
    const frames = names.map(
      (name) =>
        clean(name)
          .replace(/[;\n\u2028\u2029]/g, ':')
          .trim() || '(unknown)',
    );
    const key = frames.join(';');
    const row = merged.get(key);
    if (row) row.seconds += seconds;
    else merged.set(key, { frames, seconds });
  }
  return [...merged.values()];
}

// Collapsed stacks, one per line as `root;caller;leaf count`. The count is
// whole microseconds because flame graph tools expect integers.
function lines(flame: Flame | undefined) {
  return stacks(flame)
    .map((row) => [row.frames.join(';'), Math.round(row.seconds * 1e6)] as const)
    .filter(([, count]) => count > 0)
    .map(([stack, count]) => stack + ' ' + count + '\n');
}
export const folded = (flame: Flame | undefined) => lines(flame).join('');

// The speedscope file format with one sampled profile. Each sample lists
// indexes into shared.frames from the root to the leaf. Weights are seconds.
export function speedscope(flame: Flame | undefined, name: string) {
  const index = new Map<string, number>();
  const rows = stacks(flame);
  const samples = rows.map((row) =>
    row.frames.map((frame) => {
      if (!index.has(frame)) index.set(frame, index.size);
      return index.get(frame)!;
    }),
  );
  const weights = rows.map((row) => row.seconds);
  return {
    $schema: 'https://www.speedscope.app/file-format-schema.json',
    exporter: 'fast-anything',
    name,
    activeProfileIndex: 0,
    shared: { frames: [...index.keys()].map((frame) => ({ name: frame })) },
    profiles: [
      {
        type: 'sampled',
        name,
        unit: 'seconds',
        startValue: 0,
        endValue: weights.reduce((sum, weight) => sum + weight, 0),
        samples,
        weights,
      },
    ],
  };
}

// Write next to report.html so one folder holds everything about a session.
// The file names are fixed, so nothing from the profile reaches the path.
export function writeProfile(s: Session, dir: string, format: ProfileFormat): ProfileFile {
  const rows = stacks(s.scan.flame);
  // A stack under half a microsecond has no folded line, so count what is written.
  const text = lines(s.scan.flame);
  const count = format === 'folded' ? text.length : rows.length;
  if (!count) throw new Error('Nothing to export. The scan in ' + s.id + ' saved no stack samples.');
  const path = join(dir, format === 'folded' ? 'profile.folded' : 'profile.speedscope.json');
  atomic(
    path,
    format === 'folded' ? text.join('') : JSON.stringify(speedscope(s.scan.flame, s.scan.command)),
  );
  return {
    format,
    path,
    stacks: count,
    seconds: rows.reduce((sum, row) => sum + row.seconds, 0),
  };
}
