import { existsSync, readFileSync, statSync } from 'node:fs';
import { dirname, relative, resolve, isAbsolute, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import {
  TraceMap,
  decodedMappings,
  originalPositionFor,
  LEAST_UPPER_BOUND,
  sourceContentFor,
} from '@jridgewell/trace-mapping';
import { getTsconfig } from 'get-tsconfig';
import { git, safe } from '../workspace.js';
import { protectedSource } from '../languages.js';
import type { Scan, SymbolRef } from '../model.js';
import { symbolId } from '../meta.js';
import { findFunction, parseUnit, typedFile, type Unit } from './syntax.js';

function inside(root: string, abs: string) {
  const rel = relative(root, abs);
  return rel && !isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep)
    ? rel.split(sep).join('/')
    : undefined;
}
function checkedFile(base: string, file: string) {
  const rel = inside(base, file);
  if (!rel) return;
  const path = safe(base, rel);
  if (!existsSync(path)) return;
  const stat = statSync(path);
  if (stat.isFile() && stat.size <= 8_000_000) return path;
}
function mapFile(base: string, path: string) {
  const text = readFileSync(path, 'utf8');
  const url = text.match(/(?:^|\n)\s*\/\/[#@]\s*sourceMappingURL=(\S+)\s*$/)?.[1];
  if (url?.startsWith('data:')) {
    const match = /^data:application\/json(?:;charset=[^;,]+)?;base64,([A-Za-z0-9+/=]+)$/i.exec(url);
    if (!match) throw new Error('Unsupported embedded source map');
    return new TraceMap(Buffer.from(match[1]!, 'base64').toString('utf8'), pathToFileURL(path).href);
  }
  const target = url ? new URL(url, pathToFileURL(path)) : undefined;
  if (target && (target.protocol !== 'file:' || target.host))
    throw new Error('Only local source maps are allowed');
  const file = target ? fileURLToPath(target) : path + '.map';
  const allowed = checkedFile(base, file);
  if (url && !allowed) throw new Error('Missing declared source map');
  if (!allowed) return;
  return new TraceMap(readFileSync(allowed, 'utf8'), pathToFileURL(allowed).href);
}

type Lines = NonNullable<Scan['hot'][number]['lines']>;
type Mapped = {
  symbol: SymbolRef;
  via: 'sourcemap' | 'tsconfig';
  /** The source line of a line of the built file. */
  lineOf?: (line: number) => number | undefined;
};
// V8 counts by line. A built line that holds code from distant source lines, as in a bundle, says
// nothing about any of them. A statement that the compiler joined counts for the line it starts on.
const JOINED = 3;
function sourceLines(map: TraceMap, source: string, first: number, last: number) {
  const at = map.resolvedSources.indexOf(source);
  const rows = decodedMappings(map);
  return (line: number) => {
    const from = (rows[line - 1] ?? []).flatMap((s) => (s.length === 1 ? [] : [[s[1], s[2] + 1] as const]));
    const start = from[0];
    if (!start || from.some(([file, row]) => file !== at || Math.abs(row - start[1]) > JOINED)) return;
    return start[1] >= first && start[1] <= last ? start[1] : undefined;
  };
}
function moveLines(lines: Lines | undefined, lineOf: Mapped['lineOf']): Lines | undefined {
  const moved = new Map<number, number>();
  for (const [line, share] of lineOf ? (lines ?? []) : []) {
    const row = lineOf!(line);
    if (row) moved.set(row, (moved.get(row) ?? 0) + share);
  }
  return moved.size ? [...moved].sort((a, b) => b[1] - a[1] || a[0] - b[0]) : undefined;
}
/** Resolve only local, unambiguous original sources. Never fetch maps over the network. */
function resolver(base: string, files: Set<string>) {
  const maps = new Map<string, TraceMap | null>();
  const cache = new Map<string, Unit>();
  const configs = new Map();
  const pathFor = (file: string) => checkedFile(base, resolve(base, file));
  function getUnit(source: string) {
    const rel = inside(base, source);
    if (!rel || !typedFile.test(rel) || !files.has(rel) || protectedSource(rel)) return;
    const path = pathFor(rel);
    if (!path) return;
    if (!cache.has(path)) cache.set(path, parseUnit(rel, readFileSync(path, 'utf8')));
    return cache.get(path);
  }
  return (live: SymbolRef): Mapped | undefined => {
    const path = pathFor(live.file);
    if (!path || !/\.[cm]?jsx?$/i.test(path)) return;
    if (!maps.has(path)) maps.set(path, mapFile(base, path) ?? null);
    const map = maps.get(path);
    if (map) {
      const at = originalPositionFor(map, { line: live.line, column: 0, bias: LEAST_UPPER_BOUND });
      if (!at.source?.startsWith('file:') || new URL(at.source).host || !at.line) return;
      const unit = getUnit(fileURLToPath(at.source));
      if (!unit) return;
      const embedded = sourceContentFor(map, at.source);
      if (embedded != null && embedded.replaceAll('\r\n', '\n') !== unit.text.replaceAll('\r\n', '\n'))
        return;
      const fn = findFunction(unit, { ...live, line: at.line });
      if (!fn) return;
      return {
        symbol: { ...live, line: fn.line, file: unit.file },
        via: 'sourcemap',
        lineOf: sourceLines(map, at.source, fn.line, fn.end),
      };
    }
    // With no map only accept an explicit rootDir/outDir pair, one source
    // with the same relative name, and a single declaration of this symbol.
    const info = getTsconfig(dirname(path), 'tsconfig.json', configs);
    if (!info || !inside(base, info.path)) return;
    const opts = info.config.compilerOptions;
    if (!opts?.rootDir || !opts.outDir) return;
    const suffix = inside(resolve(dirname(info.path), opts.outDir), path);
    if (!suffix) return;
    const stem = resolve(dirname(info.path), opts.rootDir, suffix.replace(/\.[cm]?jsx?$/i, ''));
    const matches = ['.ts', '.tsx', '.cts', '.mts']
      .map((ext) => stem + ext)
      .filter((p) => {
        const rel = inside(base, p);
        return rel && files.has(rel);
      });
    if (matches.length !== 1) return;
    const unit = getUnit(matches[0]!);
    const fn = unit && findFunction(unit, { ...live, line: 0 });
    if (fn && unit) return { symbol: { ...live, line: fn.line, file: unit.file }, via: 'tsconfig' };
  };
}

export function mapEmitted(scan: Scan, base: string) {
  if (!scan.built || scan.level !== 'replay') return;
  const files = new Set(git(base, ['ls-files', '-z']).split('\0').filter(Boolean));
  const lookup = resolver(base, files),
    byId = new Map<string, SymbolRef>();
  const skipped = new Set<string>();
  for (const h of scan.hot) {
    const live = h.symbol;
    if (!h.known || !/\.[cm]?jsx?$/i.test(live.file)) continue;
    try {
      const result = lookup(live);
      if (result) {
        byId.set(symbolId(live), result.symbol);
        h.runtime = live;
        h.mapping = result.via;
        h.symbol = result.symbol;
        const lines = moveLines(h.lines, result.lineOf);
        if (lines) h.lines = lines;
        else delete h.lines;
        continue;
      }
    } catch {
      /* an invalid map can never authorize a change outside the checkout */
    }
    if (!files.has(live.file) || protectedSource(live.file)) {
      h.known = false;
      skipped.add(live.file);
    }
  }
  for (const issue of scan.issues) {
    issue.targets = issue.targets.map((t) => byId.get(symbolId(t)) ?? t);
  }
  if (byId.size)
    scan.notes.push(
      'Mapped ' +
        byId.size +
        ' measured functions to their TypeScript sources. Replays use the rebuilt JavaScript.',
    );
  if (skipped.size)
    scan.notes.push(
      'No editable source for ' +
        skipped.size +
        ' emitted or protected modules. Enable sourceMap in tsconfig.json to locate original TypeScript.',
    );
}
