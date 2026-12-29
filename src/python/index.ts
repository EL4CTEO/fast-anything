import { execFile } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { protectedSource } from '../languages.js';
import type { Hot, Rewrite, Scan, SymbolRef } from '../model.js';
import { safe } from '../workspace.js';
import { analyzer } from './analyzer.js';

const fileLimit = 512 * 1024;
const scanLimit = 3 * 1024 * 1024;
const rules = {
  'python-split-count': {
    title: 'Count fields without allocating a split list',
    reason:
      'Count non-overlapping literal separators in exact strings or bytes. Keep the original split and length calls for other inputs.',
  },
  'python-split-edge': {
    title: 'Read one field without allocating a split list',
    reason:
      'Locate the first or last literal separator and slice only the requested field. Keep the original call and indexing for other inputs.',
  },
  'python-group-join': {
    title: 'Group rows by key in one pass',
    reason:
      'Index exact dict rows by an exact string or integer key instead of rescanning them for every parent. Keep the original nested loop for other inputs.',
  },
  'python-histogram': {
    title: 'Count scalar frequencies in one pass',
    reason:
      'Replace repeated count scans on exact lists or tuples of primitive values with dictionary increments. Keep the original calls for other inputs.',
  },
  'python-matrix-chain': {
    title: 'Multiply the smaller matrix pair first',
    reason:
      'Reduce integer matrix operations without growing the temporary buffer. Keep the original order for floating point, mixed types and custom operators.',
  },
  'python-dedupe': {
    title: 'Deduplicate scalar values in insertion order',
    reason:
      'Use an ordered dictionary for exact lists and tuples of primitive values. Keep the original loop for other inputs.',
  },
  'python-membership': {
    title: 'Index repeated membership checks',
    reason:
      'Build one set for an unmodified local list of exact integers or strings. Keep list comparison for other values.',
  },
  'python-append': {
    title: 'Grow a private list in place',
    reason: 'Append or extend a fresh list without copying its entire prefix on each iteration.',
  },
  'python-range': {
    title: 'Iterate over a range directly',
    reason:
      'Avoid allocating a temporary list of integer indices. Keep the original loop input for unusual bounds.',
  },
  'python-regex': {
    title: 'Compile the loop pattern once',
    reason: 'Compile a constant pattern on first use and call the compiled matcher on later iterations.',
  },
};

type Source = { text: string; targets: Pick<SymbolRef, 'name' | 'line'>[] };
type Match = { id: keyof typeof rules; line: number };

// Use a single bounded stdlib process for a scan. The only program passed
// to -c is the static analyzer. Source bytes and selections go through stdin.
async function analyze(files: Source[], select?: Rewrite): Promise<unknown> {
  const input = JSON.stringify({ files, select: select && { id: select.id, line: select.line } });
  const programs = process.platform === 'win32' ? ['python', 'python3'] : ['python3', 'python'];
  for (const program of programs) {
    const result = await new Promise<{ missing?: boolean; output?: string }>((resolve) => {
      const child = execFile(
        program,
        ['-I', '-S', '-B', '-X', 'utf8', '-c', analyzer],
        {
          encoding: 'utf8',
          cwd: dirname(process.execPath),
          timeout: 4500,
          killSignal: 'SIGKILL',
          maxBuffer: 2 * 1024 * 1024,
          windowsHide: true,
        },
        (error, output) => resolve(error ? { missing: error.code === 'ENOENT' } : { output }),
      );
      // A timeout or missing executable can close the pipe before input drains.
      child.stdin?.on('error', () => {}).end(input);
    });
    if (result.missing) continue;
    return result.output ? JSON.parse(result.output) : undefined;
  }
}

function eligible(symbol: SymbolRef) {
  return (
    symbol.file.endsWith('.py') &&
    !protectedSource(symbol.file) &&
    symbol.name.length <= 512 &&
    Number.isSafeInteger(symbol.line) &&
    symbol.line > 0
  );
}

export async function catalogPython(scan: Scan, root: string): Promise<void> {
  const groups = new Map<string, Hot[]>();
  for (const h of scan.hot.slice(0, 192)) {
    // A census can establish a real call even when the CPU sampler missed
    // a short-lived allocation. Waiting sites alone have no such evidence.
    const callsOnly = h.self === 0 && h.total === 0 && (h.calls ?? 0) > 0;
    if (
      !eligible(h.symbol) ||
      !h.known ||
      (h.sampled === false && !callsOnly) ||
      !(h.self > 0 || h.total > 0 || (h.calls ?? 0) > 0)
    )
      continue;
    const group = groups.get(h.symbol.file) ?? [];
    group.push(h);
    groups.set(h.symbol.file, group);
  }
  const files: Source[] = [];
  const targets: Hot[][] = [];
  let budget = scanLimit;
  for (const [file, group] of groups) {
    try {
      const path = safe(root, file);
      const stat = statSync(path);
      if (!stat.isFile() || stat.size > Math.min(fileLimit, budget)) continue;
      const bytes = readFileSync(path);
      if (bytes.length > Math.min(fileLimit, budget)) continue;
      budget -= bytes.length;
      const text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
      files.push({ text, targets: group.map(({ symbol: { name, line } }) => ({ name, line })) });
      targets.push(group);
    } catch {
      // An inaccessible file stays available for manual optimization.
    }
  }
  if (!files.length) return;
  try {
    const result = (await analyze(files)) as Match[][][] | undefined;
    targets.forEach((group, i) =>
      group.forEach((hot, j) => {
        const suggestions = (result?.[i]?.[j] ?? [])
          .filter(
            (m) =>
              Object.hasOwn(rules, m.id) &&
              Number.isSafeInteger(m.line) &&
              (m.id !== 'python-matrix-chain' ||
                ![root, dirname(join(root, hot.symbol.file))].some(
                  (dir) =>
                    existsSync(join(dir, 'numpy.py')) || existsSync(join(dir, 'numpy', '__init__.py')),
                )),
          )
          .map(({ id, line }) => ({
            id,
            line,
            strategy:
              id === 'python-dedupe' || id === 'python-group-join' || id === 'python-histogram'
                ? 'algorithm'
                : id,
            ...rules[id],
          }));
        if (suggestions.length) hot.rewrites = suggestions;
      }),
    );
  } catch {
    // Missing or incompatible Python must not invalidate a measurement.
  }
}

export async function transformPython(
  text: string,
  focus: SymbolRef,
  rule: Rewrite,
): Promise<string | undefined> {
  if (
    !eligible(focus) ||
    !rule ||
    !Object.hasOwn(rules, rule.id) ||
    !Number.isSafeInteger(rule.line) ||
    Buffer.byteLength(text) > fileLimit ||
    text.includes('\ufffd')
  )
    return;
  try {
    const result = await analyze([{ text, targets: [{ name: focus.name, line: focus.line }] }], rule);
    if (typeof result === 'string' && result !== text) return result;
  } catch {
    // A parse error, unexpected response or timeout cancels only this edit.
  }
}
