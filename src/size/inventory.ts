import type { BigIntStats } from 'node:fs';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, opendir } from 'node:fs/promises';
import { relative, resolve, isAbsolute, sep } from 'node:path';
import type { Progress } from '../model.js';
import { safe } from '../workspace.js';

export type Entry = { file: string; path: string; bytes: number; stamp: string; links: bigint };
export type Asset = { file: string; bytes: number };
export type Inventory = { artifact: string; entries: Entry[]; total: number; directories: number };
const maxEntries = 200_000;
const maxDepth = 96;

export function projectPath(root: string, path: string) {
  const local = isAbsolute(path) ? relative(root, path) : path;
  const file = local
    .split(sep)
    .join('/')
    .replace(/^(\.\/)+/, '')
    .replace(/\/+$/, '');
  if (
    !file ||
    file === '.' ||
    /^[/\\]/.test(local) ||
    file.includes('\\') ||
    isAbsolute(file) ||
    file.split('/').includes('..') ||
    /[\x00-\x1f\x7f]/.test(file)
  )
    throw new Error('Choose a build file or directory inside the project, for example --artifact dist.');
  safe(root, file);
  return file;
}

export async function inspect(
  root: string,
  requested: string,
  progress: Progress,
  signal?: AbortSignal,
): Promise<Inventory> {
  const artifact = projectPath(root, requested);
  const entries: Entry[] = [];
  let total = 0,
    directories = 0;
  async function visit(file: string, depth: number, known?: BigIntStats): Promise<void> {
    signal?.throwIfAborted();
    if (depth > maxDepth || entries.length + directories >= maxEntries)
      throw new Error('This build has too many paths. Select a smaller artifact.');
    const path = resolve(root, file);
    const stat =
      known ??
      (await lstat(path, { bigint: true }).catch((error: NodeJS.ErrnoException) => {
        if (error.code !== 'ENOENT' || depth) throw error;
        throw new Error(
          'There is no build at ' +
            requested +
            '. Build the project first, or name another file or folder.',
        );
      }));
    if (stat.isSymbolicLink() || (!stat.isDirectory() && !stat.isFile()))
      throw new Error(
        'Build contains a link or special file. Choose an artifact made up of regular files.',
      );
    if (known && !stat.isFile()) throw new Error('The build changed during measurement.');
    if (stat.isDirectory()) {
      directories++;
      // Bound outstanding metadata requests independently of the size and depth
      // of the tree. Process results in directory order, including failures.
      const names: string[] = [];
      const flush = async () => {
        signal?.throwIfAborted();
        const stats = await Promise.allSettled(
          names.map((name) => lstat(resolve(root, name), { bigint: true })),
        );
        for (const [i, result] of stats.entries()) {
          if (result.status === 'rejected') throw result.reason;
          await visit(names[i]!, depth + 1, result.value);
        }
        names.length = 0;
      };
      const dir = await opendir(path);
      for await (const child of dir) {
        if (/[\x00-\x1f\x7f\\:\ufffd]/.test(child.name) || /^\.git$/i.test(child.name))
          throw new Error('Choose a separate build output with portable paths and no Git metadata.');
        const name = file + '/' + child.name;
        if (child.isFile()) {
          names.push(name);
          if (names.length === 16) await flush();
        } else {
          if (names.length) await flush();
          await visit(name, depth + 1);
        }
      }
      if (names.length) await flush();
    } else {
      const bytes = Number(stat.size);
      total += bytes;
      if (!Number.isSafeInteger(total)) throw new Error('Build is too large to measure exactly.');
      entries.push({
        file,
        path,
        bytes,
        stamp: [stat.dev, stat.ino, stat.mtimeNs, stat.ctimeNs, stat.size].join('/'),
        links: stat.nlink,
      });
      if (entries.length % 1000 === 0) progress('Indexing build · ' + entries.length + ' files');
    }
  }
  await visit(artifact, 0);
  entries.sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0));
  return { artifact, entries, total, directories };
}

// A build in progress must not be reported as a stable baseline.
export async function recheck(root: string, old: Inventory, signal?: AbortSignal) {
  const current = await inspect(root, old.artifact, () => {}, signal);
  if (
    current.directories !== old.directories ||
    current.total !== old.total ||
    current.entries.length !== old.entries.length ||
    current.entries.some((e, i) => e.file !== old.entries[i]!.file || e.stamp !== old.entries[i]!.stamp)
  )
    throw new Error('The build changed during measurement. Finish the build and try again.');
}

export async function digest(path: string, signal?: AbortSignal) {
  const hash = createHash('sha256');
  for await (const data of createReadStream(path, { signal })) hash.update(data);
  return hash.digest('hex');
}

export type Duplicates = { bytes: number; copies: number; examples: string[] };
export async function duplicates(entries: Entry[], signal?: AbortSignal) {
  // Never identify duplicates by name, file size or prefix alone.
  const bySize = new Map<number, Entry[]>();
  for (const entry of entries) {
    if (!entry.bytes) continue;
    const a = bySize.get(entry.bytes);
    if (a) a.push(entry);
    else bySize.set(entry.bytes, [entry]);
  }
  const groups: Duplicates[] = [];
  for (const [bytes, peers] of bySize) {
    if (peers.length < 2) continue;
    const seen = new Map<string, Duplicates>();
    for (const entry of peers) {
      const key = await digest(entry.path, signal);
      const group = seen.get(key) ?? { bytes, copies: 0, examples: [] };
      group.copies++;
      if (group.copies === 2) groups.push(group);
      if (group.examples.length < 4) group.examples.push(entry.file);
      seen.set(key, group);
    }
  }
  const extra = (g: Duplicates) => g.bytes * (g.copies - 1);
  groups.sort((a, b) => extra(b) - extra(a));
  return {
    groups: groups.length,
    logicalBytes: groups.reduce((sum, g) => sum + extra(g), 0),
    largest: groups.slice(0, 12),
  };
}

// Pair by exact relative path. A renamed file is an addition and a removal.
// Retain the largest positive and negative changes separately, even if they cancel out.
export function compareBuilds(old: Inventory, current: Inventory) {
  const summary = {
    artifact: old.artifact,
    bytes: old.total,
    files: old.entries.length,
    changeBytes: current.total - old.total,
  };
  if (old.directories === 0 || current.directories === 0) return summary;
  type Delta = { file: string; before: number; after: number; changeBytes: number };
  const increases: Delta[] = [],
    decreases: Delta[] = [];
  const remaining = new Map(old.entries.map((e) => [e.file.slice(old.artifact.length + 1), e.bytes]));
  let added = 0,
    removed = 0,
    resized = 0,
    sameSize = 0;
  function record(file: string, before: number, after: number) {
    if (before === after) return;
    const changeBytes = after - before,
      rows = changeBytes > 0 ? increases : decreases;
    if (rows.length === 12 && Math.abs(changeBytes) <= Math.abs(rows[11]!.changeBytes)) return;
    rows.push({ file, before, after, changeBytes });
    rows.sort((a, b) => Math.abs(b.changeBytes) - Math.abs(a.changeBytes));
    if (rows.length > 12) rows.pop();
  }
  for (const entry of current.entries) {
    const file = entry.file.slice(current.artifact.length + 1);
    const prior = remaining.get(file);
    if (prior === undefined) added++;
    else if (prior === entry.bytes) sameSize++;
    else resized++;
    remaining.delete(file);
    record(file, prior ?? 0, entry.bytes);
  }
  for (const [file, before] of remaining) {
    removed++;
    record(file, before, 0);
  }
  return { ...summary, paths: { added, removed, resized, sameSize, increases, decreases } };
}

export function overview(inventory: Inventory) {
  return {
    artifact: inventory.artifact,
    bytes: inventory.total,
    files: inventory.entries.length,
    largest: inventory.entries
      .toSorted((a, b) => b.bytes - a.bytes)
      .slice(0, 12)
      .map(({ file, bytes }) => ({ file, bytes })),
  };
}
