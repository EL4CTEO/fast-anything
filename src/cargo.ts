import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { bin, readyWorker } from './system.js';
import {
  constants,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmdirSync,
  rmSync,
  unlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join, sep } from 'node:path';

// Keep one snapshot per project. The previous cache could still have hard links into older sessions.
const store = (home: string) => join(home, '.cargo-libraries-v2');
const most = 3 * 1024 ** 3;
const info = (path: string) => lstatSync(path, { throwIfNoEntry: false });

/** The packages of a lock file that come from elsewhere, and share no name with one of the project. */
export function externalPackages(lock: string): Set<string> {
  const elsewhere = new Set<string>();
  const own = new Set<string>();
  for (const block of lock.split(/^\[\[package\]\][ \t]*\r?$/m).slice(1)) {
    // Cargo may append [[patch.unused]]. Its source belongs to a different package.
    const end = block.indexOf('\n[');
    const part = end < 0 ? block : block.slice(0, end);
    const name = /^name = "([A-Za-z0-9_-]+)"\s*$/m.exec(part)?.[1];
    if (!name) continue;
    if (/^source = "(?:registry|git|sparse)\+/m.test(part)) elsewhere.add(name);
    else own.add(name.toLowerCase());
  }
  return new Set([...elsewhere].filter((name) => !own.has(name.toLowerCase())));
}

function folders(dir: string) {
  return readdirSync(dir, { withFileTypes: true })
    .filter((item) => item.isDirectory())
    .map((item) => item.name)
    .sort();
}

/** Cargo 1.101 stores units in profile/build/package/hash or triple/profile/build/package/hash. */
function* builds(target: string) {
  for (const name of folders(target)) {
    const build = join(name, 'build');
    if (info(join(target, build))?.isDirectory()) yield build;
    else
      for (const inner of folders(join(target, name))) {
        const nested = join(name, inner, 'build');
        if (info(join(target, nested))?.isDirectory()) yield nested;
      }
  }
}

type Entry = {
  path: string;
  size: number;
  mtime: number;
  intermediate?: boolean;
  shared?: boolean;
  library?: boolean;
};

/** Reject a whole unit if a link or other special file would be lost in transit. */
function collect(root: string, path: string, entries: Entry[]): boolean {
  entries.push({ path, size: -1, mtime: 0 });
  const contents = readdirSync(join(root, path), { withFileTypes: true });
  for (const item of contents.sort((a, b) => (a.name < b.name ? -1 : a.name === b.name ? 0 : 1))) {
    const child = join(path, item.name);
    if (item.isDirectory()) {
      if (!collect(root, child, entries)) return false;
    } else {
      if (!item.isFile()) return false;
      const file = info(join(root, child));
      if (!file?.isFile()) return false;
      entries.push({ path: child, size: file.size, mtime: file.mtimeMs, shared: file.nlink !== 1 });
    }
  }
  return true;
}

/** Cargo creates the fingerprint directory before compiling, and truncates the marker on a rebuild. */
function fingerprint(root: string, unit: string, entries: Entry[]) {
  const fp = join(unit, 'fingerprint');
  const marker = entries.find(
    ({ path, size }) =>
      size === 16 &&
      dirname(path) === fp &&
      /^(?:lib-[\w-]+|(?:run-)?build-script-build-script-build)$/.test(basename(path)),
  );
  if (!marker) return;
  const name = basename(marker.path);
  const has = (file: string, min = 1) => entries.some(({ path, size }) => path === file && size >= min);
  if (!has(marker.path + '.json')) return;
  if (name.startsWith('run-')) {
    const run = join(unit, 'run');
    if (
      !has(join(run, 'stdout'), 0) ||
      !has(join(run, 'root-output')) ||
      !has(join(run, 'invoked.timestamp'))
    )
      return;
  } else {
    if (!has(join(fp, 'dep-' + name)) || !has(join(fp, 'invoked.timestamp'))) return;
    const out = join(unit, 'out');
    const stem = name.slice(4) + '-' + basename(unit);
    const artifacts = name.startsWith('lib-')
      ? ['lib' + stem + '.rlib', stem + '.dll', 'lib' + stem + '.so', 'lib' + stem + '.dylib']
      : ['build_script_build', 'build_script_build.exe'];
    if (!artifacts.some((file) => has(join(out, file)))) return;
    // These are reproducible compiler outputs. Never trim application files,
    // dynamic libraries, or anything written by a build script's run unit.
    const removable = name.startsWith('lib-')
      ? [join(out, 'lib' + stem + '.rlib'), join(out, 'lib' + stem + '.rmeta')]
      : [join(out, 'build_script_build.pdb')];
    for (const file of entries)
      if (file.size >= 0 && removable.includes(file.path)) file.intermediate = true;
    // A standalone rlib unit contains only compiler metadata and its two archives.
    // Transfer it as a directory. Anything else (including extra DLLs, shared
    // output files or a build script) must keep its runtime files in the session.
    const dep = join(out, stem + '.d');
    if (name.startsWith('lib-') && has(dep) && removable.every((path) => has(path))) {
      const generated = new Set([
        unit,
        fp,
        out,
        dep,
        ...removable,
        marker.path,
        marker.path + '.json',
        join(fp, 'dep-' + name),
        join(fp, 'output-' + name),
        join(fp, 'invoked.timestamp'),
      ]);
      if (entries.every((e) => !e.shared && generated.has(e.path))) entries[0]!.library = true;
    }
  }
  const value = readFileSync(join(root, marker.path), 'utf8');
  return /^[a-f0-9]{16}$/.test(value) ? value : undefined;
}

function snapshot(root: string, tree: string, only?: ReadonlySet<string>) {
  const lock = join(tree, 'Cargo.lock');
  if (!info(lock)?.isFile()) return;
  const text = readFileSync(lock, 'utf8');
  const names = externalPackages(text);
  if (!names.size) return;
  const hash = createHash('sha256').update(text);
  const files: Entry[] = [];
  const units = new Set<string>();
  let bytes = 0;
  for (const build of builds(root))
    for (const name of folders(join(root, build))) {
      if (!names.has(name)) continue;
      for (const id of folders(join(root, build, name))) {
        if (!/^[a-f0-9]{16}$/.test(id)) continue;
        const unit = join(build, name, id);
        if (only && !only.has(unit)) continue;
        const entries: Entry[] = [];
        if (!collect(root, unit, entries)) continue;
        const marker = fingerprint(root, unit, entries);
        if (!marker) continue;
        units.add(unit);
        hash.update(marker);
        for (const file of entries) {
          bytes += Math.max(0, file.size);
          if (bytes > most) return;
          hash.update(JSON.stringify([file.path, file.size, Math.round(file.mtime)]));
          files.push(file);
        }
      }
    }
  if (!files.length || (only && units.size !== only.size)) return;
  return { files, units, key: hash.digest('hex') };
}

type Snapshot = NonNullable<ReturnType<typeof snapshot>>;

// Hash every file, including bytes in the middle of large archives. Let
// the private worker stream a bounded number in parallel, in manifest order.
function seal(root: string, cache: Snapshot) {
  const files = cache.files.filter((file) => file.size >= 0).map((file) => [file.path, file.size]);
  readyWorker();
  const result = spawnSync(bin, ['--cargo-seal'], {
    input: JSON.stringify({ root, key: cache.key, files }),
    encoding: 'utf8',
    windowsHide: true,
    timeout: 60_000,
  });
  const digest: unknown = result.status === 0 && JSON.parse(result.stdout);
  if (typeof digest !== 'string' || !/^[0-9a-f]{64}$/.test(digest))
    throw new Error('Incomplete Cargo snapshot');
  return cache.key + digest;
}

// A legacy marker authorizes replacement only. Lending requires the current
// metadata and content seals, and publication checks ownership again.
function generation(root: string) {
  const path = join(root, 'snapshot');
  const file = info(path);
  if (!file?.isFile() || ![64, 128, 192].includes(file.size)) return;
  const key = readFileSync(path, 'utf8');
  if (key.length === file.size && /^[0-9a-f]+$/.test(key)) return key;
}

function saved(root: string) {
  const key = generation(root);
  if (key?.length === 128) return key;
}

// A scan already holds the project's writer lock. It can take ownership of
// a complete snapshot while building. Verification always gets private copies.
// Check every directory, including ones unrelated to a recognized Cargo unit,
// so the fast path cannot introduce unexpected files or shared writable links.
function complete(root: string, cache: Snapshot) {
  const tree = new Set(cache.files.map((file) => file.path));
  tree.add('snapshot');
  for (const { path } of cache.files) {
    let parent = dirname(path);
    while (parent !== '.' && !tree.has(parent)) {
      tree.add(parent);
      parent = dirname(parent);
    }
  }
  const pending = [''];
  for (const dir of pending) {
    for (const item of readdirSync(join(root, dir), { withFileTypes: true })) {
      const path = join(dir, item.name);
      if (!tree.delete(path)) return false;
      if (item.isDirectory()) pending.push(path);
      else if (!item.isFile() || info(join(root, path))?.nlink !== 1) return false;
    }
  }
  return tree.size === 0;
}

function handoff(home: string, tree: string) {
  const root = store(home),
    target = join(tree, 'target');
  if (process.env.CARGO_TARGET_DIR) return;
  if (process.platform !== 'win32') return 'copy' as const;
  try {
    if (!info(root)?.isDirectory() || info(target) || !saved(root)) return;
    const temp = mkdtempSync(join(home, '.cargo-tmp-'));
    const held = join(temp, 'held'),
      marker = join(temp, 'marker');
    try {
      renameSync(root, held);
      if (!info(held)?.isDirectory()) return;
      const key = saved(held);
      if (!key) return;
      const cache = snapshot(held, tree);
      if (!cache || !key.startsWith(cache.key)) return;
      if (!complete(held, cache)) return 'copy' as const;
      if (seal(held, cache) !== key || info(target)) return;
      // No fallible cleanup in the checkout after the target becomes visible.
      renameSync(join(held, 'snapshot'), marker);
      renameSync(held, target);
      return { key, units: cache.units };
    } finally {
      try {
        if (info(held)) {
          if (info(marker)) renameSync(marker, join(held, 'snapshot'));
          if (!info(root)) renameSync(held, root);
        } else if (info(marker)) unlinkSync(marker);
        rmdirSync(temp);
      } catch {
        // A locked staging path stays outside the checkout.
      }
    }
  } catch {
    // Busy, moved or changed. A normal copy or a cold build still works.
    return 'copy' as const;
  }
}

// Only retry via a private copy when the move itself was unavailable.
// A mismatched lockfile or content seal is already a definitive miss.
export function takeLibraries(home: string, tree: string, copyIfBusy = false) {
  const result = handoff(home, tree);
  if (result !== 'copy') return result;
  if (copyIfBusy) lendLibraries(home, tree);
}

// Only the freshly built external compiler intermediates of the private
// baseline can change owners. Keep anything linked or used at runtime in place.
function detach(src: string, dest: string, directory = false) {
  const file = info(src);
  if (
    (directory ? !file?.isDirectory() : !file?.isFile() || file.nlink !== 1) ||
    realpathSync.native(src) !== src
  )
    return false;
  try {
    renameSync(src, dest);
    return true;
  } catch {
    return false;
  }
}

const identity = (root: string) => lstatSync(root, { bigint: true, throwIfNoEntry: false });
type Publication = { previous: ReturnType<typeof identity>; retire: boolean };

function install(from: string, to: string, cache: Snapshot, key: string | undefined, write?: Publication) {
  const temp = mkdtempSync(join(dirname(to), '.cargo-tmp-'));
  const ready = join(temp, 'ready');
  const previous = join(temp, 'previous');
  const moved: string[] = [];
  const copied = new Set<string>();
  let installed = false;
  try {
    let transferred: string | undefined;
    for (const { path, size, mtime, intermediate, library } of cache.files) {
      if (transferred && path.startsWith(transferred)) continue;
      const dest = join(ready, path);
      if (size === -1) {
        if (library && write?.retire && process.platform === 'win32') {
          mkdirSync(dirname(dest), { recursive: true });
          if (detach(join(from, path), dest, true)) {
            moved.push(path);
            transferred = path + sep;
            continue;
          }
        }
        mkdirSync(dest, { recursive: true });
      } else {
        const src = join(from, path);
        if (write?.retire && intermediate && detach(src, dest)) {
          moved.push(path);
          continue;
        }
        copyFileSync(src, dest, constants.COPYFILE_FICLONE | constants.COPYFILE_EXCL);
        if (write && intermediate) copied.add(path);
        // Windows preserves 100 ns timestamps on a normal copy.
        if (process.platform !== 'win32') utimesSync(dest, mtime / 1000, mtime / 1000);
      }
    }
    const staged = seal(ready, cache);
    if (key !== undefined && staged !== key) return false;
    if (write) writeFileSync(join(ready, 'snapshot'), staged, { flag: 'wx' });
    if (transferred && !complete(ready, cache)) return false;
    // Never evict a generation that arrived while copying or recovering.
    const current = identity(to);
    if (current) {
      const old = write?.previous;
      if (!old || !current.isDirectory() || current.ino !== old.ino || current.dev !== old.dev)
        return false;
      if (!generation(to)) return false;
      renameSync(to, previous);
    }
    renameSync(ready, to);
    installed = true;
    return copied;
  } finally {
    if (!installed) {
      let failed = false;
      try {
        if (info(previous) && !info(to)) renameSync(previous, to);
      } catch {
        failed = true;
      }
      // A failed cache write may not consume the only usable compiler output.
      // Refuse to overwrite any file or follow a replaced parent during rollback.
      for (const path of moved) {
        try {
          const src = join(from, path);
          if (realpathSync.native(dirname(src)) !== dirname(src)) throw new Error('Cargo directory moved');
          const held = join(ready, path);
          if (info(held)?.isDirectory()) {
            if (info(src)) throw new Error('Cargo directory replaced');
            renameSync(held, src);
          } else {
            copyFileSync(held, src, constants.COPYFILE_EXCL);
            unlinkSync(held);
          }
        } catch {
          // Keep the unresolved entries in staging and recover all other units.
          failed = true;
        }
      }
      if (failed) throw new Error('Incomplete Cargo cache rollback');
    }
    rmSync(temp, { recursive: true, force: true });
  }
}

// A build can replace an intermediate with another file using the same name,
// size and timestamps. Keep the identity of the actual checkout file.
function releasable(root: string, cache: Snapshot) {
  return cache.files.flatMap((file) => {
    if (!file.intermediate) return [];
    const stat = identity(join(root, file.path));
    if (!stat?.isFile() || !stat.ino || stat.nlink !== 1n || stat.size !== BigInt(file.size)) return [];
    const { dev, ino, ctimeNs, mtimeNs, size } = stat;
    return [{ path: file.path, dev, ino, ctimeNs, mtimeNs, size }];
  });
}

/** Puts the compiled libraries into a new copy. A copy without them only takes longer. */
export function lendLibraries(home: string, tree: string) {
  try {
    const root = store(home);
    const target = join(tree, 'target');
    if (process.env.CARGO_TARGET_DIR || !info(root)?.isDirectory() || info(target)) return;
    const key = saved(root);
    if (!key) return;
    const cache = snapshot(root, tree);
    if (cache && key.startsWith(cache.key) && install(root, target, cache, key))
      return releasable(target, cache);
  } catch {
    // Cargo builds what is missing.
  }
}

/** Keeps only the external units of a finished build of the private baseline. */
export function keepLibraries(
  home: string,
  tree: string,
  retire = false,
  recover?: ReturnType<typeof takeLibraries>,
) {
  try {
    const root = store(home);
    const target = join(tree, 'target');
    if (process.env.CARGO_TARGET_DIR || !info(target)?.isDirectory()) return;
    const existing = identity(root);
    if (existing && (recover || !existing.isDirectory() || !generation(root))) return;
    // A cancelled build may have finished new units. Only the original units
    // are eligible for recovery, and their full seal must still match.
    const cache = snapshot(target, tree, recover?.units);
    if (!cache) return;
    if (recover && !recover.key.startsWith(cache.key)) return;
    // Publication can vacate an output path. Never mark a replacement from
    // a concurrent build as ours when deciding which files to retire.
    const originals = releasable(target, cache);
    const key = existing ? seal(target, cache) : recover?.key;
    if (existing && saved(root) === key) {
      const previous = snapshot(root, tree);
      if (previous?.key === cache.key && seal(root, previous) === key) return originals;
    }
    // Successful renames (including entire rlib directories) already vacated
    // their paths. Cleanup must only revisit originals that stayed behind.
    const copied = install(target, root, cache, key, { previous: existing, retire });
    if (copied) return originals.filter((file) => copied.has(file.path));
  } catch {
    // The next copy builds its own.
  }
}
