import { createReadStream, existsSync, lstatSync } from 'node:fs';
import { open } from 'node:fs/promises';
import { dirname, join } from 'node:path';

// Keep more small reads in flight so Git gets fewer, fuller writes on a
// large checkout. The byte limit still bounds a batch independently of count.
const block = 1024 * 1024;
const batch = 96;
const batchBytes = 3 * 1024 * 1024;
const newline = Buffer.from('\n');
type File = { full: string; path: string; size: number; executable: boolean };
const header = (file: File) =>
  Buffer.from(
    'M ' +
      (file.executable ? '100755' : '100644') +
      ' inline ' +
      JSON.stringify(file.path) +
      '\ndata ' +
      file.size +
      '\n',
  );
const changed = () => new Error('Source changed during snapshot. Retry the scan.');

// Keep at most one small group of files in memory. An extra byte catches a
// growing file without an unbounded allocation if a writer appends to it.
async function small(file: File) {
  const fd = await open(file.full, 'r');
  try {
    const input = Buffer.allocUnsafe(file.size + 1);
    let at = 0;
    // The requested length already extends past the expected end, even
    // for an empty source. Retry partial reads without an extra EOF read.
    do {
      const { bytesRead } = await fd.read(input, at, input.length - at, null);
      if (!bytesRead) break;
      at += bytesRead;
    } while (at < file.size);
    if (at !== file.size) throw changed();
    input[at] = 10;
    return [header(file), input];
  } finally {
    await fd.close();
  }
}

async function* large(file: File) {
  yield header(file);
  let remaining = file.size;
  for await (const chunk of createReadStream(file.full, { highWaterMark: block })) {
    remaining -= chunk.length;
    if (remaining < 0) throw changed();
    yield chunk as Buffer;
  }
  if (remaining) throw changed();
  yield newline;
}

// Git can list stale tracked paths alongside their replacements. Inspect each
// parent once per pass, using the same rules for copying and checking delivery.
export function snapshotReader(root: string, executable: ReadonlySet<string>) {
  const parents = new Set([root]);
  function checkParent(dir: string): boolean {
    if (parents.has(dir)) return true;
    if (dir === dirname(dir) || !checkParent(dirname(dir))) return false;
    const stat = lstatSync(dir, { throwIfNoEntry: false });
    if (!stat || stat.isFile()) return false;
    if (!stat.isDirectory() || stat.isSymbolicLink() || existsSync(join(dir, '.git')))
      throw new Error('Linked sources or submodules require a narrower project root. ' + dir);
    parents.add(dir);
    return true;
  }
  return (path: string): File | 'directory' | undefined => {
    if (
      /[\\:\x00-\x1f]/.test(path) ||
      path.split('/').some((part) => ['', '.', '..', '.git'].includes(part.toLowerCase()))
    )
      throw new Error('Invalid snapshot path');
    const full = join(root, path);
    if (!checkParent(dirname(full))) return;
    const stat = lstatSync(full, { throwIfNoEntry: false });
    if (!stat) return;
    // The new directory's visible children have their own entries.
    if (stat.isDirectory() && !stat.isSymbolicLink() && !existsSync(join(full, '.git'))) return 'directory';
    if (stat.isSymbolicLink() || !stat.isFile())
      throw new Error('Linked sources or submodules require a narrower project root. ' + path);
    const runs = process.platform === 'win32' ? executable.has(path) : (stat.mode & 0o100) !== 0;
    return { full, path, size: stat.size, executable: runs };
  };
}

// Git reads the stream while the next files are opened. Writing the ordered
// batches through a pipeline honors backpressure. The only persisted copy of
// the input stream is Git's own pack in the freshly initialized private tree.
export async function* packedSnapshot(
  root: string,
  source: string,
  progress: (message: string) => void,
  included: string[] = [],
  executable: ReadonlySet<string> = new Set(),
): AsyncGenerator<Buffer> {
  const inventory = [...new Set(source.split('\0').filter(Boolean))];
  const read = snapshotReader(root, executable);
  yield Buffer.from(
    'commit refs/heads/baseline\ncommitter Fast Anything <local@fast.invalid> ' +
      Math.floor(Date.now() / 1000) +
      ' +0000\ndata 9\nSnapshot\n\n',
  );
  let scanned = 0;
  const pending: File[] = [];
  let bytes = 0;
  async function flush() {
    bytes = 0;
    // All reads start together, and Promise.all preserves Git's original order.
    return Buffer.concat((await Promise.all(pending.splice(0).map(small))).flat());
  }
  for (const path of inventory) {
    if (++scanned % 256 === 0 || scanned === inventory.length)
      progress('Reading project files · ' + scanned + ' / ' + inventory.length);
    const file = read(path);
    if (!file || file === 'directory') continue;
    if (file.size > block) {
      if (pending.length) yield await flush();
      yield* large(file);
    } else {
      if (bytes + file.size > batchBytes) yield await flush();
      pending.push(file);
      bytes += file.size;
      if (pending.length === batch) yield await flush();
    }
    // Keep only accepted paths. The original Git inventory can include deleted
    // files and duplicate stages; neither should influence workspace discovery.
    included.push(path);
  }
  if (pending.length) yield await flush();
  if (!included.length) throw new Error('No source files found in ' + root);
  progress('Saving the working tree');
  yield Buffer.from('\ndone\n');
}
