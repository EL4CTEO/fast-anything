import { toolPath } from './tool-path.js';
import { privateComponent, privateNames } from './private-files.js';
import { keepLibraries, lendLibraries, takeLibraries } from './cargo.js';
import { hasWriter, locked } from './session-lock.js';
import { confirmationRequired, readSession, saveSession, sessionFile } from './session-storage.js';
import { projectRoot } from './project-root.js';
import { packedSnapshot, snapshotReader } from './snapshot.js';
import { dependencyFolders, mountDependencies } from './ts/dependencies.js';
import { homedir } from 'node:os';
import { AsyncLocalStorage } from 'node:async_hooks';
import { rm } from 'node:fs/promises';
import { execFile, execFileSync, spawn, spawnSync } from 'node:child_process';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { promisify } from 'node:util';
import { join, resolve, relative, isAbsolute, dirname, sep } from 'node:path';
import {
  appendFileSync,
  closeSync,
  mkdirSync,
  openSync,
  realpathSync,
  existsSync,
  writeFileSync,
  readFileSync,
  statSync,
  lstatSync,
  readdirSync,
  linkSync,
  renameSync,
  unlinkSync,
  rmSync,
} from 'node:fs';
import { hash, nonce, errorText } from './system.js';
import { idPattern } from './meta.js';
import type { Attempt, Session } from './model.js';
import { createRequire } from 'node:module';

// The checkout thread loads this file for every private copy, three times in one `go`. A valid
// ID needs one pattern, so the schema library (about a hundred files) stays out of that thread.
// An ID that does not match still gets the schema's own error.
const validId = (id: unknown): id is string => typeof id === 'string' && idPattern.test(id);
function checkedId(id: string): string {
  if (validId(id)) return id;
  const { idSchema } = createRequire(import.meta.url)('./model.js') as typeof import('./model.js');
  return idSchema.parse(id);
}

// The store may not exist yet, and Windows may hand us a short (8.3) spelling of its folder
// while the project root is spelled in full. Spell the part that exists the way the root is
// spelled, so "is the store inside the project" compares like with like.
function spelled(path: string): string {
  let known = path;
  const rest: string[] = [];
  for (;;) {
    try {
      return join(realpathSync.native(known), ...rest);
    } catch {
      const parent = dirname(known);
      if (parent === known) return path;
      rest.unshift(known.slice(parent.length).replace(/^[\\/]/, ''));
      known = parent;
    }
  }
}

const settings = [
  '-c',
  'core.autocrlf=false',
  '-c',
  'core.longpaths=true',
  '-c',
  'core.hooksPath=' + (process.platform === 'win32' ? 'NUL' : '/dev/null'),
  '-c',
  'core.safecrlf=false',
  '-c',
  'core.fsmonitor=false',
  '-c',
  'commit.gpgsign=false',
  '-c',
  'user.name=Fast Anything',
  '-c',
  'user.email=local@fast.invalid',
  '-c',
  'core.quotePath=false',
];
const environment = { ...process.env, GIT_TERMINAL_PROMPT: '0' };
for (const key of Object.keys(environment))
  if (
    /^GIT_(DIR|INDEX_FILE|WORK_TREE|COMMON_DIR|OBJECT_DIRECTORY|ALTERNATE_OBJECT_DIRECTORIES|CONFIG.*)$/.test(
      key,
    )
  )
    Reflect.deleteProperty(environment, key);
function failure(cwd: string, e: unknown) {
  // The folder is there (the project root is checked first), so a missing program is Git itself.
  if ((e as { code?: string }).code === 'ENOENT' && existsSync(cwd))
    return new Error('Git was not found on PATH. Fast Anything needs Git to keep its private copies.');
  return new Error(
    'Git failed in ' +
      cwd +
      '. ' +
      errorText((e as { stderr?: string }).stderr || e)
        .trim()
        .slice(-900),
  );
}
export function git(cwd: string, args: string[], input?: Buffer, env: NodeJS.ProcessEnv = {}) {
  return runGit(cwd, args, input, env, 120000);
}

// Writing a large working tree can take several minutes on Windows. Keep
// the normal deadline for metadata queries and other Git operations.
function checkoutTree(cwd: string) {
  const args = ['-c', 'checkout.workers=8', 'read-tree', '--reset', '-u', 'HEAD'];
  runGit(cwd, args, undefined, {}, process.platform === 'win32' ? 600000 : 120000);
}
function runGit(
  cwd: string,
  args: string[],
  input: Buffer | undefined,
  env: NodeJS.ProcessEnv,
  timeout: number,
) {
  try {
    return execFileSync(toolPath('git'), [...settings, ...args], {
      cwd,
      input,
      encoding: 'utf8',
      env: { ...environment, ...env },
      maxBuffer: 24 * 1024 * 1024,
      stdio: 'pipe',
      windowsHide: true,
      timeout,
    });
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === 'ETIMEDOUT') {
      const task = args.includes('read-tree') ? 'creating the private copy' : 'running Git';
      throw new Error('Git timed out after ' + timeout / 1000 + ' seconds while ' + task + '.', {
        cause: e,
      });
    }
    throw failure(cwd, e);
  }
}
async function importSnapshot(base: string, data: AsyncIterable<Buffer>) {
  // This is a single tree. Searching for deltas between unrelated adjacent
  // files costs more than it saves, and so does compressing: large projects are mostly pictures,
  // models and archives that do not get smaller. Nothing waits for the disk either: a power cut in
  // the next seconds can cost this session, which a new scan makes again. The working files of the
  // copy were never forced to the disk, and Git checks every object it reads.
  const child = spawn(
    toolPath('git'),
    [
      ...settings,
      '-c',
      'pack.compression=0',
      '-c',
      'core.fsync=none',
      // Git takes a pack of fewer than 100 objects apart again, into one file for each.
      '-c',
      'fastimport.unpackLimit=0',
      'fast-import',
      '--depth=0',
      '--big-file-threshold=1048576',
      '--quiet',
      '--done',
    ],
    {
      cwd: base,
      env: environment,
      timeout: 600000,
      windowsHide: true,
      stdio: ['pipe', 'ignore', 'pipe'],
    },
  );
  let message = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => {
    message = (message + chunk).slice(-900);
  });
  const exit = new Promise<void>((resolve, reject) => {
    child.once('error', reject);
    child.once('close', (code) => {
      if (code === 0) resolve();
      else if (child.killed)
        reject(new Error('Git timed out after 600 seconds while saving the snapshot.'));
      else reject(new Error('Git snapshot failed. ' + message.trim()));
    });
  });
  // Prepare one bounded batch while Git drains the previous one.
  const stream = Readable.from(data, { highWaterMark: 1 });
  const [delivery, importer] = await Promise.allSettled([pipeline(stream, child.stdin), exit]);
  if (delivery.status === 'rejected' && delivery.reason?.code !== 'EPIPE') throw delivery.reason;
  if (importer.status === 'rejected') throw importer.reason;
  if (delivery.status === 'rejected') throw delivery.reason;
}

// The same command without holding the thread, for two questions that do not wait for each other.
const execute = promisify(execFile);
async function ask(cwd: string, args: string[]) {
  try {
    const { stdout } = await execute(toolPath('git'), [...settings, ...args], {
      cwd,
      encoding: 'utf8',
      env: environment,
      maxBuffer: 24 * 1024 * 1024,
      windowsHide: true,
      timeout: 120000,
    });
    return stdout;
  } catch (e) {
    throw failure(cwd, e);
  }
}

/**
 * Makes `dest` a repository that reads its objects from `base` and has the same commit on its branch,
 * as `git clone --shared --no-checkout` does with five more processes. False, with nothing made,
 * when the repository keeps its branch in another way than one file.
 */
function shareObjects(base: string, dest: string) {
  const from = join(base, '.git'),
    to = join(dest, '.git');
  let head, branch, config;
  try {
    head = readFileSync(join(from, 'HEAD'), 'utf8');
    if (head !== 'ref: refs/heads/baseline\n') return false;
    branch = readFileSync(join(from, 'refs', 'heads', 'baseline'), 'utf8');
    if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})\n$/.test(branch)) return false;
    // Our own settings and the ones `git init` found out about this disk.
    config = readFileSync(join(from, 'config'));
  } catch {
    return false;
  }
  mkdirSync(join(to, 'objects', 'info'), { recursive: true });
  mkdirSync(join(to, 'objects', 'pack'));
  mkdirSync(join(to, 'refs', 'heads'), { recursive: true });
  writeFileSync(
    join(to, 'objects', 'info', 'alternates'),
    join(from, 'objects').replaceAll('\\', '/') + '\n',
  );
  writeFileSync(join(to, 'config'), config);
  writeFileSync(join(to, 'refs', 'heads', 'baseline'), branch);
  writeFileSync(join(to, 'HEAD'), head);
  return branch.trim();
}

/**
 * Marks a private copy as exactly what Git wrote. The worker compares the change time of each file,
 * which no program can set back, with the time of this mark: a file older than it was not touched,
 * so the worker needs neither Git nor the file to know its content (crates/fa-sys/src/git/sealed.rs).
 * Call it when Git is done and before anything of the project runs in the copy.
 * The copy must have the attributes that `configure` writes: a filter or a line-ending rule would make
 * the file differ from the object in the index.
 */
export function sealCopy(tree: string) {
  const file = join(tree, '.git', 'fast-anything-sealed');
  const changed = (path: string) => statSync(path, { bigint: true }).ctimeNs;
  // Git writes its index last. The clock of the file system goes in steps, so a mark made right after
  // it can carry the same time and would vouch for nothing. Where the steps are whole seconds, the
  // worker asks Git instead.
  const last = changed(join(tree, '.git', 'index'));
  for (let left = 20; left > 0; left--) {
    rmSync(file, { force: true });
    writeFileSync(file, '', { flag: 'wx' });
    if (changed(file) > last) return;
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1);
  }
}

const inside = (dir: string, file: string) => {
  const rel = relative(dir, file);
  return !!rel && !isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep);
};
export class MissingEdit extends Error {
  constructor(
    readonly file: string,
    other?: string,
  ) {
    super(
      file +
        ' is unchanged in the trial copy. Edit it there, then verify again.' +
        (other ? ' To change ' + other + ', prepare a copy for a function in it with --focus.' : ''),
    );
  }
}
export function safe(dir: string, file: string) {
  dir = resolve(dir);
  if (
    !file ||
    file.includes('\\') ||
    isAbsolute(file) ||
    file.split('/').some((s) => ['', '.', '..', '.git'].includes(s.toLowerCase()) || s.includes(':'))
  )
    throw new Error('Invalid candidate path');
  const dest = resolve(dir, file);
  if (!inside(dir, dest)) throw new Error('Path escapes checkout');
  let part = dest;
  while (part !== dir) {
    try {
      if (lstatSync(part).isSymbolicLink()) throw new Error('Refusing linked path ' + file);
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== 'ENOENT') throw e;
    }
    const next = dirname(part);
    if (next === part) throw new Error('Path escapes checkout');
    part = next;
  }
  return dest;
}
const ignored = [...privateNames, '__pycache__/', '*.pyc', 'target/', '.DS_Store'];
function configure(tree: string) {
  const info = join(tree, '.git', 'info');
  mkdirSync(info, { recursive: true });
  writeFileSync(join(info, 'exclude'), ignored.join('\n') + '\n');
  // Mirror the current files exactly, including mixed CRLF and LF repositories.
  // Never run clean/smudge filters when snapshotting the user's working tree.
  writeFileSync(join(info, 'attributes'), '* -text -crlf -filter -ident !working-tree-encoding\n');
}
const exclusions = privateNames.flatMap((name) => [
  ':(exclude,icase,glob)**/' + name,
  ':(exclude,icase,glob)**/' + name + '/**',
]);

type Inventory = { paths: string; executable: Set<string> };

// Ask the real repository for its inventory, including ignore rules inherited
// from parent folders. Stage only working-tree bytes into our private index.
// update-index reads literal NUL-delimited paths, so glob-like filenames stay literal.
function projectFiles(root: string, progress?: (message: string) => void): Inventory | undefined {
  let dir = root;
  while (!existsSync(join(dir, '.git'))) {
    const parent = dirname(dir);
    if (parent === dir) return;
    dir = parent;
  }
  // Windows has no POSIX execute bit. Read stage-zero modes in the same
  // inventory as the paths. The working files still supply every byte.
  // The modes also tell a submodule from a file.
  const windows = process.platform === 'win32';
  const list = git(root, [
    'ls-files',
    '--cached',
    '--others',
    '--stage',
    '-t',
    '--exclude-standard',
    ...ignored.map((name) => '--exclude=' + name),
    '-z',
    '--',
    '.',
    ...exclusions,
  ]);
  if (!list && dir !== root) {
    // A standalone project explicitly selected under an ignored parent
    // (e.g. a scratch checkout under target/) still owns its local ignore file.
    const ignored = spawnSync(toolPath('git'), [...settings, 'check-ignore', '-q', '--', '.'], {
      cwd: root,
      env: environment,
      timeout: 120000,
      windowsHide: true,
    });
    if (ignored.error) throw failure(root, ignored.error);
    if (ignored.status === 0) return;
  }
  // Git reports a visible untracked nested repository or worktree as a
  // directory ending in '/'. It has its own files and index. Never stage
  // it as a gitlink or include its content in the outer project.
  const executable = new Set<string>();
  let excluded = 0;
  let submodules = 0;
  const files: string[] = [];
  for (const entry of list.split('\0')) {
    if (!entry) continue;
    let path = entry;
    if (entry.startsWith('? ')) path = entry.slice(2);
    else {
      const match = /^[A-Z] (\d{6}) [0-9a-f]+ ([0-3])\t/.exec(entry);
      if (!match) throw new Error('Unexpected Git inventory record.');
      path = entry.slice(match[0].length);
      // Another repository at one commit of it, often not even downloaded.
      if (match[1] === '160000') {
        submodules++;
        continue;
      }
      if (windows && match[1] === '100755' && match[2] === '0') executable.add(path);
    }
    if (path.endsWith('/')) excluded++;
    else files.push(path);
  }
  if (excluded) progress?.('Skipping nested repositories · ' + excluded);
  if (submodules) progress?.('Skipping submodules · ' + submodules);
  return { paths: files.length ? files.join('\0') + '\0' : '', executable };
}
// A folder that is in no repository: the files `git add` would take, found with the ignore rules of
// the folder and of the new private repository. One pack is much faster to write than an object each.
function folderFiles(root: string, base: string): Inventory {
  const flags = ['--git-dir=' + join(base, '.git'), '--work-tree=' + root];
  const list = ['ls-files', '--others', '--exclude-standard', '-z', '--', '.', ...exclusions];
  const paths = git(root, [...flags, ...list]);
  const nested = paths.split('\0').find((path) => path.endsWith('/'));
  if (nested)
    throw new Error('Linked sources or submodules require a narrower project root. ' + nested.slice(0, -1));
  return { paths, executable: new Set() };
}
// Commit without asking for the new ID: one git process fewer for a caller that does not read it.
export function writeCommit(dir: string, message: string) {
  git(dir, ['commit', '--no-verify', '--allow-empty', '-qm', message]);
}
export function commit(dir: string, message: string) {
  writeCommit(dir, message);
  return git(dir, ['rev-parse', 'HEAD']).trim();
}
function stage(root: string, base: string, indexFile: string, source: Inventory | undefined) {
  const flags = ['--git-dir=' + join(base, '.git'), '--work-tree=' + root];
  const env = { GIT_INDEX_FILE: indexFile };
  if (source === undefined) git(root, [...flags, 'add', '-A', '--', '.', ...exclusions], undefined, env);
  else {
    const update = (paths: string) =>
      git(root, [...flags, 'update-index', '--add', '--remove', '-z', '--stdin'], Buffer.from(paths), env);
    try {
      update(source.paths);
    } catch (error) {
      // Git accepts deleted paths but refuses a tracked file that has become a
      // directory. Only on failure inspect the working tree for this refactor.
      const read = snapshotReader(root, source.executable);
      const entries = new Set(source.paths.split('\0').filter(Boolean));
      const files = [...entries].filter((path) => read(path) !== 'directory');
      if (files.length === entries.size) throw error;
      update(files.length ? files.join('\0') + '\0' : '');
    }
  }
  const records = git(root, [...flags, 'ls-files', '--stage', '-z'], undefined, env).split('\0');
  const link = records.find((item) => /^(120000|160000) /.test(item));
  if (link)
    throw new Error(
      'Linked sources or submodules require a narrower project root. ' + link.split('\t').at(-1),
    );
  const paths = records.filter(Boolean).map((record) => record.slice(record.indexOf('\t') + 1));
  // The delivery check stages into an empty private index. Apply only modes
  // belonging to files that still exist, without touching the user's index.
  if (source?.executable.size) {
    const current = paths.filter((p) => source.executable.has(p));
    if (current.length)
      git(
        root,
        [...flags, 'update-index', '--chmod=+x', '-z', '--stdin'],
        Buffer.from(current.join('\0') + '\0'),
        env,
      );
  }
  return paths;
}
function index(root: string, base: string, indexFile: string) {
  stage(root, base, indexFile, projectFiles(root));
  return git(base, ['write-tree'], undefined, { GIT_INDEX_FILE: indexFile }).trim();
}
// Disposable pull request reviews must never read or train a user's history.
const temporaryHome = new AsyncLocalStorage<string>();
export function withTemporaryHome<T>(home: string, run: () => Promise<T>): Promise<T> {
  return temporaryHome.run(home, run);
}

/**
 * Rewrites `<place>/<session>/base/...` in `text` as `<root>/...`. The path may be written with either
 * slash or with doubled backslashes, as inside a quoted or JSON string; the answer keeps that spelling.
 * Only the copy of the original is renamed: a trial copy holds edited files the project does not have.
 */
export function ownPaths(text: string, root: string, place: string) {
  if (!text || !/base/i.test(text)) return text;
  const slash = String.raw`(?:\\\\|\\|/)`;
  const literal = (part: string) => part.replace(/[.*+?^${}()|[\]\\]/g, String.raw`\$&`);
  const parts = place.split(/[\\/]+/).filter(Boolean);
  if (parts.length < 2) return text;
  const copy = new RegExp(
    '(?:file:///?)?' +
      parts.map(literal).join(slash) +
      String.raw`(\\\\|\\|/)` +
      '[a-z0-9-]{1,48}' +
      slash +
      String.raw`base(?![\w.-])`,
    process.platform === 'win32' ? 'gi' : 'g',
  );
  return text.replace(copy, (_match, used: string) =>
    used === '/' ? root.replaceAll('\\', '/') : used.length === 2 ? root.replaceAll('\\', '\\\\') : root,
  );
}
export type CopyPurpose = 'build' | 'draft';
export type CheckoutIdentity = { dev: bigint; ino: bigint };

type Source = Pick<Session, 'id' | 'commit' | 'modules'> & {
  cargo?: boolean;
  scan?: Pick<Session['scan'], 'cargoTarget'>;
};
export function cargoCopy(s: Source) {
  return s.scan ? !!s.scan.cargoTarget : s.cargo !== false;
}

// Only files selected by the compiler's fingerprint, in this particular new
// checkout. Nothing is selected by walking a trial's post-execution target.
export function releaseLibraries(state: string, dir: string, items: ReturnType<typeof lendLibraries>) {
  for (const file of items ?? []) {
    try {
      const path = safe(state, dir + '/target/' + file.path.split(sep).join('/'));
      const stat = lstatSync(path, { bigint: true });
      if (
        stat.isFile() &&
        stat.nlink === 1n &&
        stat.dev === file.dev &&
        stat.ino === file.ino &&
        stat.size === file.size &&
        stat.mtimeNs === file.mtimeNs &&
        stat.ctimeNs === file.ctimeNs
      )
        unlinkSync(path);
    } catch {
      // Another process may have a file open. Leave that copy intact.
    }
  }
}

export class Vault {
  readonly root: string;
  private readonly place: string;
  private readonly misplaced?: string;
  private readonly earlierHome?: string;
  private readonly earlierSessions = new Map<string, string>();
  // `inventory` is for commands that read the machine and never the project's saved data (doctor, languages).
  // A folder that contains the saved data stops every other command here, and says why when they first use it.
  constructor(
    cwd: string,
    readonly temporaryStore = temporaryHome.getStore(),
    inventory = false,
  ) {
    const found = statSync(cwd, { throwIfNoEntry: false });
    if (!found) throw new Error('No project folder at ' + cwd + '. Check the path given with --cwd.');
    if (!found.isDirectory())
      throw new Error(
        '--cwd takes the project folder, and ' + cwd + ' is a file. Give the folder it is in.',
      );
    const spelling = realpathSync(cwd);
    this.root = projectRoot(cwd);
    const store = resolve(
      temporaryStore || process.env.FAST_ANYTHING_HOME || join(homedir(), '.fast-anything'),
    );
    this.place = resolve(store, 'v4', hash(this.root).slice(0, 16));
    if (spelling !== this.root) this.earlierHome = join(dirname(this.place), hash(spelling).slice(0, 16));
    if (inside(this.root, spelled(this.place)) || spelled(this.place) === this.root) {
      const reason =
        'Fast Anything keeps its saved data in ' +
        store +
        ', which is inside the folder you are in (' +
        this.root +
        '). Run it from a project folder that does not contain that data, or set FAST_ANYTHING_HOME to a folder outside this one.';
      if (!inventory) throw new Error(reason);
      this.misplaced = reason;
    }
  }
  get home() {
    if (this.misplaced) throw new Error(this.misplaced);
    return this.place;
  }
  dir(id: string) {
    return safe(this.earlierSessions.get(id) ?? this.home, checkedId(id));
  }
  /**
   * A failure of the project's own command names files in the private copy of the original, a folder the
   * person never made. The copy mirrors the project file for file, so the same text can name their file.
   */
  own(text: string) {
    return ownPaths(text, this.root, this.place);
  }
  hasWriter() {
    return hasWriter(this.home);
  }
  async locked<T>(task: () => Promise<T>) {
    return locked(this.home, task);
  }
  list() {
    const ids = new Set<string>();
    for (const dir of [this.home, this.earlierHome]) {
      if (!dir || !existsSync(dir)) continue;
      for (const id of readdirSync(dir)) {
        if (!validId(id) || ids.has(id) || !sessionFile(join(dir, id))) continue;
        if (dir !== this.home) this.earlierSessions.set(id, dir);
        ids.add(id);
      }
    }
    return [...ids].sort().reverse();
  }
  load(id?: string) {
    const key = id ?? this.list()[0];
    if (!key) throw new Error('No session yet.');
    // Resolve a pre-canonicalization ID even if the spelling changed since
    // the session started. Never inspect a sibling's unrelated session files.
    if (!existsSync(this.dir(key)) && (process.platform === 'win32' || process.platform === 'darwin')) {
      const parent = dirname(this.home);
      if (existsSync(parent))
        for (const item of readdirSync(parent, { withFileTypes: true })) {
          if (!item.isDirectory() || !/^[a-f0-9]{16}$/.test(item.name)) continue;
          const candidate = join(parent, item.name);
          const dir = join(candidate, key);
          if (!lstatSync(dir, { throwIfNoEntry: false })?.isDirectory()) continue;
          const file = sessionFile(dir);
          if (!file || !lstatSync(file, { throwIfNoEntry: false })?.isFile()) continue;
          const saved = readSession(dir);
          if (
            !saved ||
            saved.id !== key ||
            !isAbsolute(saved.root) ||
            !existsSync(saved.root) ||
            projectRoot(saved.root) !== this.root
          )
            continue;
          this.earlierSessions.set(key, candidate);
          break;
        }
    }
    const s = readSession(this.dir(key));
    if (!s) throw new Error('No session ' + key + ' in this project.');
    if (
      s.id !== key ||
      (s.root !== this.root &&
        (!isAbsolute(s.root) || !existsSync(s.root) || projectRoot(s.root) !== this.root))
    )
      throw new Error('Session belongs to a different project');
    s.root = this.root;
    return s;
  }
  save(s: Session) {
    saveSession(this.dir(s.id), s);
  }
  reserve() {
    const id = Date.now().toString(36) + '-' + nonce();
    mkdirSync(this.home, { recursive: true, mode: 0o700 });
    mkdirSync(this.dir(id), { mode: 0o700 });
    return id;
  }
  // An interrupted checkout can be large and never reaches session history.
  // Limit cleanup to a new direct child, before metadata or a trial exists.
  async discardPending(id: string) {
    const state = join(this.home, checkedId(id));
    if (!existsSync(state)) return;
    if (
      !/^[a-z0-9]+-[a-f0-9]{10}$/.test(id) ||
      lstatSync(state).isSymbolicLink() ||
      realpathSync(state) !== join(realpathSync(this.home), id) ||
      sessionFile(state) ||
      readdirSync(state).some((name) => /^a[0-9]+$/.test(name))
    )
      return;
    await rm(state, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
  async snapshot(
    progress: (message: string) => void = () => {},
    id = this.reserve(),
    useCargo: boolean | 'scan' = true,
    beforeLoan?: () => Promise<void>,
  ) {
    const state = this.dir(id),
      base = join(state, 'base');
    mkdirSync(base, { mode: 0o700 });
    // Git finds the project's files while it prepares the new repository.
    const made = ask(base, ['init', '-q', '--template=', '-b', 'baseline']);
    made.catch(() => {});
    let source: Inventory | undefined;
    try {
      source = projectFiles(this.root, progress);
    } finally {
      await made;
    }
    // This repository is new and private. Persist both fixed settings in one
    // write so later Git invocations (including the worker) see them too.
    appendFileSync(join(base, '.git', 'config'), '\n[core]\n\tautocrlf = false\n\tlongpaths = true\n');
    configure(base);
    if (process.platform === 'win32') source ??= folderFiles(this.root, base);
    let paths: string[] = [];
    // A pack is much faster than one loose object for each file. Outside Windows
    // the slower route still takes names that are not valid there, and copies on
    // a disk without executable bits: Git ignores the bits in the delivery check.
    const packed =
      process.platform === 'win32' ||
      (!/[\\:\x01-\x1f]/.test(source?.paths ?? '') &&
        !/^\s*filemode = false$/m.test(readFileSync(join(base, '.git', 'config'), 'utf8')));
    if (packed && source?.paths) {
      await importSnapshot(
        base,
        packedSnapshot(this.root, source.paths, progress, paths, source.executable),
      );
      progress('Creating the isolated copy');
      checkoutTree(base);
    } else {
      paths = stage(this.root, base, join(base, '.git/index'), source);
      git(base, ['checkout-index', '-a']);
      writeCommit(base, 'Snapshot');
    }
    if (!paths.length) throw new Error('No source files found in ' + this.root);
    // A long synchronous checkout can outlive an in-flight Git query's timer
    // and discard its stdout before Node drains the pipe. Start the query here.
    const [sha, tree] = (await ask(base, ['rev-parse', 'HEAD', 'HEAD^{tree}'])).trim().split(/\r?\n/);
    if (!sha || !tree) throw new Error('Git did not return a snapshot and tree.');
    sealCopy(base);
    const modules = dependencyFolders(this.root, paths);
    mountDependencies(this.root, base, modules);
    // Never compact a target that came from the user's snapshot. Even a directory
    // named "target" can be tracked source in a mixed-language repository.
    const cargo =
      !!useCargo &&
      existsSync(join(base, 'Cargo.lock')) &&
      !lstatSync(join(base, 'target'), { throwIfNoEntry: false });
    // Nothing that can reject the checkout may run after we take the only warm copy.
    if (cargo && useCargo === 'scan' && process.platform === 'win32') await beforeLoan?.();
    const loan = cargo && useCargo === 'scan' ? takeLibraries(this.home, base, true) : undefined;
    if (cargo && useCargo !== 'scan') lendLibraries(this.home, base);
    return { id, state, base, tree, modules, commit: sha, cargo, loan };
  }
  saveLibraries(id: string, recover?: ReturnType<typeof takeLibraries>) {
    const state = this.dir(id);
    const base = safe(state, 'base');
    const items = keepLibraries(this.home, base, true, recover);
    releaseLibraries(state, 'base', items);
  }
  clone(s: Source, dest: string, purpose: CopyPurpose = 'build', reserved?: CheckoutIdentity) {
    const state = this.dir(s.id);
    const base = safe(state, 'base');
    if (!inside(state, dest) || (!reserved && existsSync(dest)))
      throw new Error('Expected a new private checkout');
    // A previous attempt can leave a junction in a parent component. Do not follow
    // it or merge our checkout with a folder created after the existence check.
    dest = safe(state, relative(state, dest).split(sep).join('/'));
    if (reserved) {
      const stat = lstatSync(dest, { bigint: true });
      if (
        !stat.isDirectory() ||
        stat.dev !== reserved.dev ||
        stat.ino !== reserved.ino ||
        readdirSync(dest).length
      )
        throw new Error('The reserved checkout changed.');
    } else {
      mkdirSync(dirname(dest), { recursive: true, mode: 0o700 });
      mkdirSync(dest, { mode: 0o700 });
    }
    const shared = shareObjects(base, dest);
    if (!shared)
      git(this.dir(s.id), [
        'clone',
        '--shared',
        '--no-checkout',
        '--config',
        'core.autocrlf=false',
        '--config',
        'core.longpaths=true',
        '-q',
        base,
        dest,
      ]);
    configure(dest);
    if ((shared || git(dest, ['rev-parse', 'HEAD']).trim()) !== s.commit)
      throw new Error('Snapshot changed. Scan again.');
    checkoutTree(dest);
    sealCopy(dest);
    // Advice and editing use sources. Verification builds the patch on fresh copies.
    const borrowed = purpose !== 'draft' && cargoCopy(s) ? lendLibraries(this.home, dest) : undefined;
    const modules = s.modules ?? dependencyFolders(this.root, git(dest, ['ls-files', '-z']).split('\0'));
    mountDependencies(this.root, dest, modules);
    return borrowed;
  }
  patch(s: Session, a: Attempt, extra?: string) {
    const dir = safe(this.dir(s.id), checkedId(a.id) + '/edit');
    // Inspect the entire trial without staging or unstaging the editor's work.
    const index = join(this.dir(s.id), a.id, 'trial-index-' + nonce());
    const env = { GIT_INDEX_FILE: index };
    try {
      git(dir, ['read-tree', s.commit], undefined, env);
      git(dir, ['add', '-A', '--', '.', ...exclusions], undefined, env);
      const flags = [
        'diff',
        '--cached',
        '--no-ext-diff',
        '--no-textconv',
        '--no-renames',
        '--no-color',
        '--src-prefix=a/',
        '--dst-prefix=b/',
        '--no-relative',
        s.commit,
      ];
      const paths = git(dir, [...flags, '--name-only', '-z'], undefined, env)
        .split('\0')
        .filter(Boolean);
      this.follow(s, a, paths);
      const allowed = new Set([a.focus.file, ...(a.additional ?? []).map((h) => h.focus.file)]);
      for (const file of allowed) if (!paths.includes(file)) throw new MissingEdit(file, paths[0]);
      const base = join(this.dir(s.id), 'base');
      for (const p of paths) {
        if (
          !allowed.has(p) &&
          !(
            a.choice.kind === 'port' &&
            (/^native\/[A-Za-z0-9_./-]+\.(?:py|rs|zig|c|cpp|h|go|toml|js|mjs|json|md|lock|cc|hpp|ts|cjs)$/.test(
              p,
            ) ||
              (extra && p.startsWith('native/') && p.endsWith('.' + extra))) &&
            !existsSync(safe(base, p))
          )
        )
          throw new Error(
            `Out of scope change to ${p}. This trial covers ${[...allowed].join(' and ')} only. Undo the rest there, then verify again.`,
          );
        const file = safe(dir, p);
        if (!statSync(file).isFile() || statSync(file).size > 2_000_000 || readFileSync(file).includes(0))
          throw new Error('Only small text sources may be submitted');
      }
      const patch = git(dir, [...flags, '--full-index', '--binary'], undefined, env);
      if (
        patch.length > 500000 ||
        /^(?:old mode |new mode |new file mode (?!100644|100755)|deleted file mode |GIT binary patch)/m.test(
          patch,
        )
      )
        throw new Error('Invalid patch size or mode change');
      return { paths, patch };
    } finally {
      rmSync(index, { force: true });
    }
  }
  /**
   * The cause of a slow function often lies in one it calls. When the whole command is compared and the edit
   * is in one other file with a measured function, the trial is about that function. Nothing else gets into
   * the patch, and a replay keeps to the function whose calls were recorded.
   */
  private follow(s: Session, a: Attempt, paths: string[]) {
    const [file] = paths;
    if (paths.length !== 1 || !file || file === a.focus.file) return;
    if (a.choice.kind === 'port' || a.additional?.length || s.scan.level === 'replay' || s.scan.callReplay)
      return;
    const { protectedSource } = createRequire(import.meta.url)(
      './languages.js',
    ) as typeof import('./languages.js');
    const row = s.scan.hot.find((h) => h.known && h.symbol.file === file);
    if (!row || protectedSource(file)) return;
    a.focus = row.symbol;
    a.runtime = row.runtime;
  }
  deliver(s: Session, a: Attempt, undo: boolean) {
    if (!a.patch || !a.files || a.result?.status !== 'keep')
      throw new Error('Only verified winners can be applied');
    // Apply the current exclusion policy even to sessions from older versions.
    // Check the whole set before reading destinations or starting delivery.
    const sealed = Object.keys(a.files);
    if (sealed.some((file) => file.split('/').some(privateComponent)))
      throw new Error('Refusing to change a private project file. Review the file list and rescan.');
    // Undo must cover the whole verified change before it can clear a recovery record.
    // Older sessions can have file digests without a separate list of patch paths.
    const expected = a.paths && new Set([...a.paths, ...(a.build ? (a.artifacts ?? []) : [])]);
    if (
      !sealed.length ||
      (expected && (expected.size !== sealed.length || sealed.some((p) => !expected.has(p))))
    )
      throw new Error(
        'The saved file list does not match the verified patch. ' +
          (undo ? 'Restore the original session before running undo.' : 'Verify again.'),
      );
    if (!undo) {
      // The checkout threads never deliver, so keep the recount out of their startup.
      const load = createRequire(import.meta.url);
      if (confirmationRequired(s)) {
        const { choose } = load('./optimizer.js') as typeof import('./optimizer.js');
        if (choose(s) !== a) throw new Error('Only the confirmed winner can be applied.');
      } else {
        const { confirmedTiming } = load('./calibration.js') as typeof import('./calibration.js');
        if (!a.result.timing || !confirmedTiming(a.result.timing))
          throw new Error('Only verified winners can be applied');
      }
    }
    const dir = this.dir(s.id),
      base = safe(dir, 'base');
    const proof = safe(dir, checkedId(a.id) + '/proof-' + a.patch.slice(0, 16));
    const diff = readFileSync(join(dir, a.id, 'change.patch'));
    if (hash(diff) !== a.patch) throw new Error('Patch changed. Verify again.');
    const checkRoot = () => {
      if (projectRoot(this.root) !== this.root)
        throw new Error('The project folder moved since it was opened. Refusing to change files.');
    };
    checkRoot();
    if (!undo) {
      const tmp = join(dir, 'index-' + nonce());
      try {
        if (index(this.root, base, tmp) !== s.tree)
          throw new Error('Project changed since scan. Rescan before applying.');
      } finally {
        rmSync(tmp, { force: true });
      }
    }
    const pending = s.delivery;
    if (pending && (!undo || pending.attempt !== a.id || pending.patch !== a.patch))
      throw new Error('An interrupted delivery needs undo with its original attempt.');
    const digest = (data: Buffer | null) => (data === null ? null : hash(data));
    const bytes = (path: string) => {
      const file = lstatSync(path, { throwIfNoEntry: false });
      if (!file) return null;
      if (!file.isFile()) throw new Error('Refusing to overwrite a non-file ' + path);
      return readFileSync(path);
    };
    const changes = Object.entries(a.files).flatMap(([path, digests]) => {
      const dst = safe(this.root, path);
      const src = safe(undo ? base : proof, path);
      const before = bytes(dst),
        after = bytes(src);
      if (digest(after) !== digests[undo ? 0 : 1])
        throw new Error('Saved source changed. Refusing to overwrite ' + path);
      if (pending && digest(before) === digests[0]) return [];
      if (digest(before) !== digests[undo ? 1 : 0])
        throw new Error('Refusing to overwrite changed file ' + path);
      return [{ path, dst, before, after, mode: statSync(before === null ? src : dst).mode & 0o777 }];
    });
    const put = (item: (typeof changes)[number], revert = false) => {
      const dst = item.dst;
      const expected = digest(revert ? item.after : item.before);
      const check = () => {
        checkRoot();
        if (safe(this.root, item.path) !== dst || digest(bytes(dst)) !== expected)
          throw new Error('Refusing to overwrite changed file ' + item.path);
      };
      check();
      const data = revert ? item.before : item.after;
      if (data === null) return unlinkSync(dst);
      mkdirSync(dirname(dst), { recursive: true, mode: 0o700 });
      const suffix = '.' + nonce() + '.tmp';
      const tmp = dst + suffix;
      const fd = openSync(tmp, 'wx', item.mode);
      let cleanup = true;
      try {
        try {
          writeFileSync(fd, data);
        } finally {
          closeSync(fd);
        }
        // The editor may have saved while a large artifact was being staged.
        // New paths need exclusive publication even after this last check.
        check();
        if (expected === null) {
          try {
            linkSync(tmp, dst);
          } catch (error) {
            if ((error as NodeJS.ErrnoException).code === 'EEXIST')
              throw new Error('Refusing to overwrite changed file ' + item.path);
            throw error;
          }
        } else {
          renameSync(tmp, dst);
          cleanup = false;
        }
      } finally {
        if (cleanup)
          try {
            checkRoot();
            unlinkSync(safe(this.root, item.path + suffix));
          } catch {
            // Cleanup must not hide a write failure or invalidate a completed update.
          }
      }
    };
    // Persist the recovery intent before touching any user file. Recovery
    // accepts only exact originals or exact delivered bytes, never later edits.
    const snapshot = { ...s };
    const intent = {
      attempt: a.id,
      patch: a.patch,
      operation: undo ? ('undo' as const) : ('apply' as const),
    };
    this.save({ ...s, delivery: intent });
    const done: typeof changes = [];
    try {
      for (const item of changes) {
        put(item);
        done.push(item);
      }
      const complete = { ...s };
      delete complete.delivery;
      if (undo) {
        complete.undone = a.id;
        delete complete.applied;
      } else {
        complete.applied = a.id;
        delete complete.undone;
      }
      this.save(complete);
      delete s.applied;
      delete s.undone;
      delete s.delivery;
      Object.assign(s, complete);
    } catch (error) {
      let failed = false;
      for (const item of done.reverse()) {
        try {
          put(item, true);
        } catch {
          failed = true;
        }
      }
      if (!failed) {
        this.save(snapshot);
        throw error;
      }
      s.delivery = intent;
      throw new Error('Interrupted file update. Review local edits before running undo.', { cause: error });
    }
  }
}
