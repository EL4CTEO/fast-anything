import { readFileSync, statSync } from 'node:fs';
import { protectedSource } from '../languages.js';
import type { Scan } from '../model.js';
import { safe } from '../workspace.js';

// Module frames are sampled project code, but they are not callable targets.
// Rank the full profile before reducing the list of functions for display.
export function importSites(scan: Scan, base: string): Scan['importSites'] {
  const { interval, profileSeconds: wall } = scan;
  if (
    scan.level !== 'replay' ||
    !interval ||
    !Number.isFinite(interval) ||
    interval <= 0 ||
    !wall ||
    !Number.isFinite(wall) ||
    wall <= 0 ||
    Object.values(scan.stdoutChecks ?? {}).includes(false)
  )
    return;
  const candidates = [];
  for (const { symbol, sampled, charged, total, lines } of scan.hot) {
    const { file, name } = symbol;
    if (
      name !== '<module>' ||
      !sampled ||
      !lines?.length ||
      !charged ||
      !(charged > 0 && charged <= total && total <= wall) ||
      !/^[\w. /-]{1,240}\.py$/.test(file) ||
      protectedSource(file) ||
      /(^|[\/._-])(?:bench(?:mark)?s?|perf|workload|checks?|setup|conftest)(?:[\/._-]|$)/i.test(file)
    )
      continue;
    for (const [line, share] of lines) {
      if (!Number.isSafeInteger(line) || line < 1 || !(share > 0 && share <= 1)) continue;
      // An import chain can place the same samples on several lines. Discount
      // all time in downstream project frames for ranking only. As in scale,
      // require about ten samples before naming a line.
      const score = share * wall - (total - charged);
      if (score >= 10 * interval && share * wall <= total + interval)
        candidates.push({ file, line, share, score });
    }
  }
  const sites: NonNullable<Scan['importSites']> = [];
  const files = new Map<string, string[]>();
  let bytes = 2_000_000;
  for (const { file, line, share } of candidates.sort((a, b) => b.score - a.score)) {
    if (sites.length === 3) break;
    try {
      if (!files.has(file)) {
        if (files.size >= 12) continue;
        files.set(file, []);
        const path = safe(base, file);
        const stat = statSync(path);
        if (!stat.isFile() || stat.nlink !== 1 || stat.size > bytes) continue;
        bytes -= stat.size;
        const text = readFileSync(path, 'utf8');
        if (!/[\0\ufffd]/.test(text)) files.set(file, text.split('\n'));
      }
      const text = files.get(file)?.[line - 1];
      if (!text || text.length > 512) continue;
      // Only a module identifier leaves the snapshot. Never quote arbitrary
      // source, aliases, strings or comments as instructions to an agent.
      const source = text.split('#', 1)[0]!.trim();
      const match = /^(?:from\s+([.\w]+)\s+import\s+(?:\(|\w+)|import\s+([.\w]+))(?:\s+as\s+\w+)?$/.exec(
        source,
      );
      const module = match?.[1] ?? match?.[2];
      if (!module || module.length > 96 || !/^\.*[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*$/.test(module)) continue;
      if (!sites.some((s) => s.module === module || (s.file === file && s.line === line)))
        sites.push({ file, line, module, inclusiveShare: Number(share.toPrecision(4)) });
    } catch {
      // A stale or linked source cannot establish an import site.
    }
  }
  return sites.length ? sites : undefined;
}
