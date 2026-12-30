import { toolPath } from '../tool-path.js';
import { deflateSync } from 'node:zlib';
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
  'python-filter': {
    title: 'Index a list used to filter another collection',
    reason:
      'Build one set for exact lists or tuples of strings and integers. Preserve probe order and duplicates, with the original membership operation for other inputs.',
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
  'python-memo': {
    title: 'Keep the answers for texts and numbers seen before',
    reason:
      'Remember up to 1,024 answers of a function that only works on its text and number arguments. Other inputs run the original body.',
  },
  'python-pattern': {
    title: 'Name the compiled patterns once',
    reason: 'Compile constant patterns when the module loads instead of looking each one up on every call.',
  },
  'python-delimited-scan': {
    title: 'Scan directly to the next delimiter',
    reason:
      'Use a negated character class in a text or offset loop. Keep the original matcher for changed patterns and custom objects.',
  },
  'python-regex-dispatch': {
    title: 'Select the first matching lexer rule with one alternation',
    reason:
      'Use an ordered alternation to select the original matcher. Keep callbacks and state changes in the loop, and try every rule as before for unsupported inputs.',
  },
  'python-stream': {
    title: 'Read the values without a temporary list',
    reason:
      'Hand the values to the call one by one instead of building a list of them first. This saves memory and can take a little longer.',
  },
  'python-regex': {
    title: 'Compile the loop pattern once',
    reason: 'Compile a constant pattern on first use and call the compiled matcher on later iterations.',
  },
};

type Source = {
  text: string;
  squares?: number;
  targets: (Pick<SymbolRef, 'name' | 'line'> & { select?: Pick<Rewrite, 'id' | 'line'> })[];
};
type Match = { id: keyof typeof rules; line: number; lines?: number[] };

// Windows limits the entire command line to 32,767 characters. Compress
// only the bundled analyzer. Project source stays on the JSON stdin pipe.
export const analyzerCommand =
  process.platform === 'win32'
    ? "import base64,zlib;exec(zlib.decompress(base64.b64decode('" +
      deflateSync(analyzer, { level: 9 }).toString('base64') +
      "')))"
    : analyzer;

// Use a single bounded stdlib process for a scan. The only program passed
// to -c is the static analyzer. Source bytes and selections go through stdin.
async function analyze(files: Source[], apply = false): Promise<unknown> {
  const input = JSON.stringify({ files, apply });
  const programs = process.platform === 'win32' ? ['python', 'python3'] : ['python3', 'python'];
  for (const program of programs) {
    const result = await new Promise<{ missing?: boolean; output?: string }>((resolve) => {
      const child = execFile(
        toolPath(program),
        ['-I', '-S', '-B', '-X', 'utf8', '-c', analyzerCommand],
        {
          encoding: 'utf8',
          cwd: dirname(process.execPath),
          timeout: 4500,
          killSignal: 'SIGKILL',
          maxBuffer: apply ? Math.max(2 * 1024 * 1024, 2 * files.length * fileLimit) : 2 * 1024 * 1024,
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

/** The least part of the run that lines must take before a small change to them can be measured. */
const LINE_SHARE = 0.01;

/**
 * Rules that only pay off over many calls need the count of the calls, and one also of the repeats.
 * `spent` has the part of the run each line of the file takes, where the profiler could tell.
 */
function worthwhile({ id, line, lines }: Match, hot: Hot, spent: Map<number, number>) {
  const { calls, distinct } = hot;
  // One generator call can run thousands of rule checks. Require time
  // on the actual matcher line, even when the call count is high.
  if (id === 'python-regex-dispatch')
    return (
      hot.sampled === true &&
      hot.self > 0 &&
      (calls ?? 0) > 0 &&
      !!hot.lines?.some(([n, share]) => n === line && share >= LINE_SHARE)
    );
  if (id === 'python-memo') return !!calls && !!distinct && calls >= 1000 && calls >= distinct * 4;
  if (id !== 'python-pattern') return true;
  const share = (lines ?? []).reduce((sum, line) => sum + (spent.get(line) ?? 0), 0);
  return (calls ?? 0) >= 1000 && (!spent.size || share >= LINE_SHARE);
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
    targets.forEach((group, i) => {
      const spent = new Map(group.flatMap((h) => h.lines ?? []));
      group.forEach((hot, j) => {
        const suggestions = (result?.[i]?.[j] ?? [])
          .filter(
            (m) =>
              Object.hasOwn(rules, m.id) &&
              Number.isSafeInteger(m.line) &&
              worthwhile(m, hot, spent) &&
              ((m.id !== 'python-delimited-scan' && m.id !== 'python-regex-dispatch') ||
                ![root, dirname(join(root, hot.symbol.file))].some(
                  (dir) =>
                    existsSync(join(dir, 're.py')) ||
                    existsSync(join(dir, 're', '__init__.py')) ||
                    (m.id === 'python-regex-dispatch' &&
                      (existsSync(join(dir, 'operator.py')) ||
                        existsSync(join(dir, 'operator', '__init__.py')))),
                )) &&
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
              id === 'python-dedupe' || id === 'python-histogram' || id === 'python-filter'
                ? 'algorithm'
                : id,
            ...rules[id],
          }));
        // Usually a little slower, so only somebody who asked for less memory is offered it.
        const general = suggestions.filter((s) => s.id !== 'python-stream');
        if (general.length) hot.rewrites = general;
        if (general.length < suggestions.length)
          hot.lean = suggestions.filter((s) => s.id === 'python-stream');
      });
    });
  } catch {
    // Missing or incompatible Python must not invalidate a measurement.
  }
}

// The legacy formula and native port both start with a textual match.
// Validate the complete declaration and the built-ins before either writes.
export async function squaresDeclaration(text: string, focus: SymbolRef, line: number) {
  if (!eligible(focus) || Buffer.byteLength(text) > fileLimit || text.includes('\ufffd')) return false;
  try {
    return (
      (await analyze([{ text, squares: line, targets: [{ name: focus.name, line: focus.line }] }])) === true
    );
  } catch {
    return false;
  }
}

export async function transformPython(
  text: string,
  focus: SymbolRef,
  rule: Rewrite,
): Promise<string | undefined> {
  return (await transformPythonBatch([{ text, changes: [{ focus, rewrite: rule }] }]))?.[0];
}

// One isolated interpreter and one parse of each original file. A missing
// selection invalidates the batch before any source is written.
export async function transformPythonBatch(
  batch: { text: string; changes: { focus: SymbolRef; rewrite: Rewrite }[] }[],
): Promise<string[] | undefined> {
  if (!batch.length || batch.reduce((sum, b) => sum + b.changes.length, 0) > 8) return;
  const files: Source[] = [];
  for (const { text, changes } of batch) {
    if (!changes.length || Buffer.byteLength(text) > fileLimit || text.includes('\ufffd')) return;
    const targets: Source['targets'] = [];
    for (const { focus, rewrite: rule } of changes) {
      if (
        !eligible(focus) ||
        focus.file !== changes[0]!.focus.file ||
        !rule ||
        !Object.hasOwn(rules, rule.id) ||
        !Number.isSafeInteger(rule.line)
      )
        return;
      targets.push({ name: focus.name, line: focus.line, select: { id: rule.id, line: rule.line } });
    }
    files.push({ text, targets });
  }
  try {
    const result = await analyze(files, true);
    if (
      Array.isArray(result) &&
      result.length === files.length &&
      result.every((source, i) => typeof source === 'string' && source && source !== files[i]!.text)
    )
      return result;
  } catch {
    // A parse error, unexpected response or timeout cancels only this edit.
  }
}
