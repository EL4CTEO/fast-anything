import { privateNames } from './private-files.js';
import { hasWriter, locked } from './session-lock.js';
import { projectRoot } from './project-root.js';
import { packedSnapshot } from './snapshot.js';
import { dependencyFolders, mountDependencies } from './ts/dependencies.js';
import { homedir } from 'node:os';
import { AsyncLocalStorage } from 'node:async_hooks';
import { rm } from 'node:fs/promises';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { join, resolve, relative, isAbsolute, dirname, sep } from 'node:path';
import {
  appendFileSync,
  mkdirSync,
  realpathSync,
  existsSync,
  writeFileSync,
  readFileSync,
  statSync,
  lstatSync,
  readdirSync,
  unlinkSync,
  rmSync,
} from 'node:fs';
import { atomic, hash, nonce, read, errorText, programPath } from './system.js';
import { idSchema, type Attempt, type Session } from './model.js';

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
export function git(cwd: string, args: string[], input?: Buffer, env: NodeJS.ProcessEnv = {}) {
  try {
    return execFileSync(programPath('git'), [...settings, ...args], {
      cwd,
      input,
      encoding: 'utf8',
      env: { ...environment, ...env },
      maxBuffer: 24 * 1024 * 1024,
      stdio: 'pipe',
      windowsHide: true,
      timeout: 120000,
    });
  } catch (e) {
    throw new Error(
      'Git failed in ' +
        cwd +
        '. ' +
        errorText((e as { stderr?: string }).stderr || e)
          .trim()
          .slice(-900),
    );
  }
}
async function importSnapshot(base: string, data: AsyncIterable<Buffer>) {
  // This is a single tree. Searching for deltas between unrelated adjacent
  // files costs more than it saves. Keep light compression on the private pack.
  const child = spawn(
    programPath('git'),
    [
      ...settings,
      '-c',
      'pack.compression=1',
      'fast-import',
      '--depth=0',
      '--big-file-threshold=1048576',
      '--quiet',
      '--done',
    ],
    {
      cwd: base,
      env: environment,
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

const inside = (dir: string, file: string) => {
  const rel = relative(dir, file);
  return !!rel && !isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep);
};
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
  const modes = process.platform === 'win32';
  const list = git(root, [
    'ls-files',
    '--cached',
    '--others',
    ...(modes ? ['--stage', '-t'] : []),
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
    const ignored = spawnSync(programPath('git'), [...settings, 'check-ignore', '-q', '--', '.'], {
      cwd: root,
      env: environment,
      windowsHide: true,
    });
    if (ignored.status === 0) return;
  }
  // Git reports a visible untracked nested repository or worktree as a
  // directory ending in '/'. It has its own files and index. Never stage
  // it as a gitlink or include its content in the outer project.
  const executable = new Set<string>();
  if (!modes && !list.includes('/\0')) return { paths: list, executable };
  let excluded = 0;
  const files: string[] = [];
  for (const entry of list.split('\0')) {
    if (!entry) continue;
    let path = entry;
    if (modes) {
      if (entry.startsWith('? ')) path = entry.slice(2);
      else {
        const match = /^[A-Z] (\d{6}) [0-9a-f]+ ([0-3])\t/.exec(entry);
        if (!match) throw new Error('Unexpected Git inventory record.');
        path = entry.slice(match[0].length);
        if (match[1] === '100755' && match[2] === '0') executable.add(path);
      }
    }
    if (path.endsWith('/')) excluded++;
    else files.push(path);
  }
  if (excluded) progress?.('Skipping nested repositories · ' + excluded);
  return { paths: files.length ? files.join('\0') + '\0' : '', executable };
}
export function diagnoseExcludedProgram(
  root: string,
  base: string,
  message: string,
  hasBuild: boolean,
): string | undefined {
  const match = /cannot find the program\s+([^\r\n]+)/i.exec(message);
  const raw = match?.[1]?.trim().replace(/^['"`]|['"`.,:;]+$/g, '');
  if (!raw || isAbsolute(raw) || (!raw.includes('/') && !raw.includes('\\'))) return;
  const rel = raw.replaceAll('\\', '/').replace(/^\.\//, '');
  if (!rel || rel.split('/').some((part) => !part || part === '..')) return;
  const srcPath = resolve(root, rel);
  const snapPath = resolve(base, rel);
  if (!inside(root, srcPath) || !existsSync(srcPath) || existsSync(snapPath)) return;

  const ignoredBySnapshot = ignored.some((rule) => {
    const cleanRule = rule.replace(/\/$/, '');
    return rel.split('/').includes(cleanRule);
  });
  let ignoredByGit = false;
  let gitIgnoreRule: string | undefined;
  if (
    existsSync(join(root, '.git')) ||
    spawnSync(programPath('git'), [...settings, 'rev-parse', '--git-dir'], {
      cwd: root,
      env: environment,
      windowsHide: true,
    }).status === 0
  ) {
    const check = spawnSync(programPath('git'), [...settings, 'check-ignore', '-v', '--', rel], {
      cwd: root,
      env: environment,
      encoding: 'utf8',
      windowsHide: true,
    });
    ignoredByGit = check.status === 0;
    if (ignoredByGit) {
      const firstLine = (check.stdout ?? '').split(/\r?\n/).find(Boolean);
      const rule = firstLine?.split('\t')[0]?.trim();
      if (rule) gitIgnoreRule = rule;
    }
  }
  if (!ignoredByGit && !ignoredBySnapshot) return;

  const reason = ignoredByGit
    ? gitIgnoreRule
      ? `excluded by .gitignore (${gitIgnoreRule} matching ${rel})`
      : `excluded by .gitignore (${rel})`
    : `excluded from isolated snapshots (${rel})`;
  if (hasBuild) {
    return (
      `Cannot find ${raw} in the isolated snapshot after running [checks].build: ` +
      `it exists in your workspace, but was ${reason} and the build step did not recreate it inside the snapshot.`
    );
  }
  const cargoMatch = /^target\/(?:[^/]+\/)?(release|debug)\/([^/]+?)(?:\.exe)?$/i.exec(rel);
  if (cargoMatch && existsSync(join(root, 'Cargo.toml'))) {
    const profileFlag = cargoMatch[1] === 'release' ? ' --release' : '';
    const binName = cargoMatch[2]!;
    return (
      `Cannot find ${raw} in the isolated snapshot: it exists in your workspace, but ${rel} is ${reason}. ` +
      `Run via Cargo so Fast Anything builds inside the isolated copy ` +
      `(e.g. fast-anything scan -- cargo run${profileFlag} --bin ${binName} -- <args>), ` +
      `or configure [checks].build in fast.toml.`
    );
  }
  return (
    `Cannot find ${raw} in the isolated snapshot: it exists in your workspace, but ${rel} is ${reason}. ` +
    `Configure [checks].build in fast.toml so Fast Anything builds it inside the isolated copy, ` +
    `or run it through its build/runtime launcher.`
  );
}
function writeCommit(dir: string, message: string) {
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
  else
    git(
      root,
      [...flags, 'update-index', '--add', '--remove', '-z', '--stdin'],
      Buffer.from(source.paths),
      env,
    );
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

export class Vault {
  readonly root: string;
  private readonly store: string;
  private readonly earlierHome?: string;
  private readonly earlierSessions = new Map<string, string>();
  constructor(
    cwd: string,
    readonly temporaryStore = temporaryHome.getStore(),
  ) {
    const spelling = realpathSync(cwd);
    this.root = projectRoot(cwd);
    this.store = resolve(
      temporaryStore || process.env.FAST_ANYTHING_HOME || join(homedir(), '.fast-anything'),
      'v4',
      hash(this.root).slice(0, 16),
    );
    if (spelling !== this.root) this.earlierHome = join(dirname(this.store), hash(spelling).slice(0, 16));
  }
  // Commands that never store anything (doctor, languages) work from any folder.
  // Only a command that reaches the session store is refused when that store
  // sits inside the project, where a snapshot would copy it.
  get home(): string {
    if (inside(this.root, spelled(this.store)) || spelled(this.store) === this.root)
      throw new Error(
        'The session folder ' +
          this.store +
          ' is inside the project ' +
          this.root +
          '. Set FAST_ANYTHING_HOME outside the project or run from another folder.',
      );
    return this.store;
  }
  dir(id: string) {
    return join(this.earlierSessions.get(id) ?? this.home, idSchema.parse(id));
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
        if (!idSchema.safeParse(id).success || ids.has(id) || !existsSync(join(dir, id, 'session.json')))
          continue;
        if (dir !== this.home) this.earlierSessions.set(id, dir);
        ids.add(id);
      }
    }
    return [...ids].sort().reverse();
  }
  load(id?: string) {
    const key = id ?? this.list()[0];
    if (!key) throw new Error('No session yet. Run fast-anything scan -- <command>');
    // Resolve a pre-canonicalization ID even if the spelling changed since
    // the session started. Never inspect a sibling's unrelated session files.
    if (!existsSync(this.dir(key)) && (process.platform === 'win32' || process.platform === 'darwin')) {
      const parent = dirname(this.home);
      if (existsSync(parent))
        for (const item of readdirSync(parent, { withFileTypes: true })) {
          if (!item.isDirectory() || !/^[a-f0-9]{16}$/.test(item.name)) continue;
          const candidate = join(parent, item.name);
          const info = lstatSync(join(candidate, key), { throwIfNoEntry: false });
          if (
            !info?.isDirectory() ||
            !lstatSync(join(candidate, key, 'session.json'), { throwIfNoEntry: false })?.isFile()
          )
            continue;
          const saved: Session = read<Session>(join(candidate, key, 'session.json'));
          if (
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
    const file = join(this.dir(key), 'session.json');
    if (!existsSync(file))
      throw new Error('No session ' + key + ' in this project. List them with history.');
    const s = read<Session>(file);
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
    atomic(join(this.dir(s.id), 'session.json'), JSON.stringify(s, null, 2));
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
    const state = this.dir(id);
    if (!existsSync(state)) return;
    if (
      !/^[a-z0-9]+-[a-f0-9]{10}$/.test(id) ||
      lstatSync(state).isSymbolicLink() ||
      realpathSync(state) !== join(realpathSync(this.home), id) ||
      existsSync(join(state, 'session.json')) ||
      readdirSync(state).some((name) => /^a[0-9]+$/.test(name))
    )
      return;
    await rm(state, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
  async snapshot(progress: (message: string) => void = () => {}, id = this.reserve()) {
    const state = this.dir(id),
      base = join(state, 'base');
    mkdirSync(base, { mode: 0o700 });
    git(base, ['init', '-q', '--template=', '-b', 'baseline']);
    // This repository is new and private. Persist both fixed settings in one
    // write so later Git invocations (including the worker) see them too.
    appendFileSync(join(base, '.git', 'config'), '\n[core]\n\tautocrlf = false\n\tlongpaths = true\n');
    configure(base);
    const source = projectFiles(this.root, progress);
    let paths: string[] = [];
    // A pack is much faster than one loose object for each file. Names that
    // are only valid outside Windows still take the slower route.
    if (source?.paths && (process.platform === 'win32' || !/[\\:\x01-\x1f]/.test(source.paths))) {
      await importSnapshot(
        base,
        packedSnapshot(this.root, source.paths, progress, paths, source.executable),
      );
      progress('Creating the isolated copy');
      git(base, ['-c', 'checkout.workers=4', 'read-tree', '--reset', '-u', 'HEAD']);
    } else {
      paths = stage(this.root, base, join(base, '.git/index'), source);
      git(base, ['checkout-index', '-a']);
      writeCommit(base, 'Snapshot');
    }
    if (!paths.length) throw new Error('No source files found in ' + this.root);
    const [sha, tree] = git(base, ['rev-parse', 'HEAD', 'HEAD^{tree}']).trim().split(/\r?\n/);
    if (!sha || !tree) throw new Error('Git did not return a snapshot and tree.');
    const modules = dependencyFolders(this.root, paths);
    mountDependencies(this.root, base, modules);
    return { id, state, base, tree, modules, commit: sha };
  }
  clone(s: Pick<Session, 'id' | 'commit' | 'modules'>, dest: string) {
    const base = join(this.dir(s.id), 'base');
    if (!inside(this.dir(s.id), dest) || existsSync(dest))
      throw new Error('Expected a new private checkout');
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
    if (git(dest, ['rev-parse', 'HEAD']).trim() !== s.commit)
      throw new Error('Snapshot changed. Scan again.');
    git(dest, ['-c', 'checkout.workers=4', 'read-tree', '--reset', '-u', 'HEAD']);
    const modules = s.modules ?? dependencyFolders(this.root, git(dest, ['ls-files', '-z']).split('\0'));
    mountDependencies(this.root, dest, modules);
  }
  patch(s: Session, a: Attempt, extra?: string) {
    const dir = join(this.dir(s.id), idSchema.parse(a.id), 'edit');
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
      const allowed = new Set([a.focus.file, ...(a.additional ?? []).map((h) => h.focus.file)]);
      for (const file of allowed)
        if (!paths.includes(file)) throw new Error('No change to the selected function file ' + file);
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
          throw new Error('Out of scope change to ' + p);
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
  deliver(s: Session, a: Attempt, undo: boolean) {
    if (
      !a.patch ||
      !a.files ||
      a.result?.status !== 'keep' ||
      (!undo && a.result.timing?.recheck?.agrees === false)
    )
      throw new Error('Only verified winners can be applied');
    const dir = this.dir(s.id),
      base = join(dir, 'base');
    const proof = join(dir, idSchema.parse(a.id), 'proof-' + a.patch.slice(0, 16));
    const diff = readFileSync(join(dir, a.id, 'change.patch'));
    if (hash(diff) !== a.patch) throw new Error('Patch changed. Verify again.');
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
    const bytes = (path: string) => (existsSync(path) ? readFileSync(path) : null);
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
      const dst = safe(this.root, item.path);
      if (dst !== item.dst || digest(bytes(dst)) !== digest(revert ? item.after : item.before))
        throw new Error('Refusing to overwrite changed file ' + item.path);
      const data = revert ? item.before : item.after;
      if (data === null) unlinkSync(dst);
      else atomic(dst, data, item.mode);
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
