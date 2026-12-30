import { existsSync, lstatSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { nonce } from './system.js';

// The OS holds this lock for a live database connection. The file stays in
// place permanently. Removing or replacing it would let two writers win.
function database(home: string, readOnly = false) {
  const dir = join(dirname(home), '.writers');
  if (!readOnly) mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (!lstatSync(dir).isDirectory()) throw new Error('Expected a private lock directory.');
  const file = join(dir, basename(home) + '.sqlite');
  const current = lstatSync(file, { throwIfNoEntry: false });
  if (current && !current.isFile()) throw new Error('Invalid project lock file.');
  const { DatabaseSync } = process.getBuiltinModule('node:sqlite');
  return new DatabaseSync(file, { timeout: 0, allowExtension: false, readOnly });
}

function marker(path: string) {
  const info = lstatSync(path, { throwIfNoEntry: false });
  if (!info) return;
  if (!info.isFile() || info.size > 128) throw new Error('Invalid session lock file.');
  return readFileSync(path, 'utf8');
}
function legacyBusy(value: string | undefined) {
  if (value === undefined || /^v4-[a-f0-9]+$/.test(value)) return false;
  const pid = Number(value);
  if (!Number.isSafeInteger(pid) || pid <= 0) return true;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code !== 'ESRCH';
  }
}
function busy(error: unknown) {
  const n = (error as { errcode?: number }).errcode;
  return n === 5 || n === 6;
}
export function hasWriter(home: string) {
  if (!existsSync(home)) return false;
  try {
    if (!existsSync(join(dirname(home), '.writers', basename(home) + '.sqlite')))
      return legacyBusy(marker(join(home, 'session.lock')));
    const db = database(home, true);
    try {
      // A read cannot take the writer's slot while testing for a live owner.
      db.prepare('SELECT count(*) FROM sqlite_schema').get();
      return legacyBusy(marker(join(home, 'session.lock')));
    } finally {
      db.close();
    }
  } catch {
    return true;
  }
}

export async function locked<T>(home: string, task: () => Promise<T>) {
  mkdirSync(home, { recursive: true, mode: 0o700 });
  const db = database(home);
  const lock = join(home, 'session.lock');
  const token = 'v4-' + nonce();
  const running = (file = '') => new Error('Another comparison is running for this project.' + file);
  try {
    try {
      db.exec('BEGIN EXCLUSIVE');
    } catch (e) {
      if (busy(e)) throw running();
      throw e;
    }
    // Older clients use a PID file. Keep them out of the transaction, too.
    // The exclusive lock, never an old PID or its age, owns V4 markers.
    const previous = marker(lock);
    // Only an older version leaves a file that can outlive its process: name it.
    if (legacyBusy(previous)) throw running(' Lock file ' + lock);
    if (previous !== undefined && marker(lock) === previous) unlinkSync(lock);
    writeFileSync(lock, token, { flag: 'wx', mode: 0o600 });
    try {
      return await task();
    } finally {
      if (marker(lock) === token) unlinkSync(lock);
    }
  } finally {
    db.close();
  }
}
