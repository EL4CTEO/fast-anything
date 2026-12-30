import { toolPath } from '../tool-path.js';
import { privateComponent } from '../private-files.js';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { delimiter, join } from 'node:path';
import { clean } from '../system.js';
import { sealCopy } from '../workspace.js';
import { dependencyFolders, mountDependencies } from '../ts/dependencies.js';

const sha = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/;

function visible(path: string) {
  const parts = path.split('/');
  if (/[\\:\x00-\x1f]/.test(path) || parts.some((p) => ['', '.', '..', '.git'].includes(p.toLowerCase())))
    throw new Error('Invalid path in Git revision.');
  return !parts.some(privateComponent);
}

// Only local object reads against the source repository. Disable lazy fetching
// in partial clones, replace refs, hooks, global filters and optional locks.
async function local(
  cwd: string,
  args: string[],
  signal?: AbortSignal,
  input?: string,
  objects?: string[],
) {
  signal?.throwIfAborted();
  const env = { ...process.env };
  for (const key of Object.keys(env)) if (/^git_/i.test(key)) delete env[key];
  const off = process.platform === 'win32' ? 'NUL' : '/dev/null';
  Object.assign(env, {
    GIT_ALLOW_PROTOCOL: '',
    GIT_NO_LAZY_FETCH: '1',
    GIT_NO_REPLACE_OBJECTS: '1',
    GIT_OPTIONAL_LOCKS: '0',
    // Reading core.autocrlf needs the user's actual setting. Only 'config'
    // receives it. Checkout and all operations on objects keep filters off.
    ...(args[0] === 'config' ? {} : { GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: off }),
    GIT_TERMINAL_PROMPT: '0',
  });
  if (objects) env.GIT_ALTERNATE_OBJECT_DIRECTORIES = objects.map((p) => JSON.stringify(p)).join(delimiter);
  const settings = [
    'core.hooksPath=' + off,
    'core.fsmonitor=false',
    'core.longpaths=true',
    'gc.auto=0',
    'user.name=Fast Anything',
    'user.email=local@fast.invalid',
  ].flatMap((c) => ['-c', c]);
  return new Promise<string>((resolve, reject) => {
    const child = execFile(
      toolPath('git'),
      [...settings, ...args],
      {
        cwd,
        env,
        signal,
        encoding: 'buffer',
        timeout: 120000,
        windowsHide: true,
        maxBuffer: 24 * 1024 * 1024,
      },
      (error, stdout, stderr) => {
        if (signal?.aborted) return reject(new Error('Operation cancelled.'));
        if (error && /not a git repository/i.test(stderr.toString()))
          return reject(
            new Error('This folder is not inside a Git repository. Comparing commits needs one: ' + cwd),
          );
        if (error)
          return reject(
            new Error(
              'Git ' + args[0] + ' failed. ' + clean(stderr.toString().trim() || error.message).slice(-600),
            ),
          );
        try {
          resolve(new TextDecoder('utf-8', { fatal: true }).decode(stdout));
        } catch {
          reject(new Error('Expected UTF-8 paths and metadata in the Git repository.'));
        }
      },
    );
    child.stdin?.on('error', () => {}).end(input);
  });
}

// For local snapshot operations only. Never pass a program supplied by a project.
export { local as localGit, visible as visibleGitPath };

export function validateRevision(name: string) {
  if (!/^[\w][\w./+-]*(?:[~^]\d*)*$/.test(name) || name.includes('..') || name.length > 512)
    throw new Error('Invalid Git ref. Use a local branch, tag, commit hash or ancestor such as HEAD~2.');
}
export async function resolveCommit(root: string, name: string, signal?: AbortSignal) {
  validateRevision(name);
  const commit = (
    await local(root, ['rev-parse', '--verify', '--end-of-options', name + '^{commit}'], signal).catch(
      (error: Error) => {
        if (!/^Git rev-parse failed/.test(error.message)) throw error;
        throw new Error(
          'Git does not know the revision ' +
            name +
            '. ' +
            (name === 'HEAD'
              ? 'Commit the version you want to compare with first.'
              : 'Use a local branch, tag or commit.'),
        );
      },
    )
  ).trim();
  if (!sha.test(commit)) throw new Error('Invalid Git commit.');
  return commit;
}

export async function firstParents(root: string, base: string, tip: string, signal?: AbortSignal) {
  if (!sha.test(base) || !sha.test(tip)) throw new Error('Expected resolved Git commits.');
  const list = (await local(root, ['rev-list', '--first-parent', '--max-count=10001', tip], signal))
    .trim()
    .split(/\r?\n/);
  const index = list.indexOf(base);
  if (index < 1 || !list.every((id) => sha.test(id)))
    throw new Error(
      'Choose a distinct --base on the first-parent history of --head, within 10,000 local commits.',
    );
  return list.slice(0, index + 1).reverse();
}

export async function changes(root: string, good: string, bad: string, signal?: AbortSignal) {
  if (!sha.test(good) || !sha.test(bad)) throw new Error('Expected resolved Git commits.');
  const list = await local(
    root,
    [
      'diff',
      '--no-ext-diff',
      '--no-textconv',
      '--relative',
      '--name-only',
      '--no-renames',
      '-z',
      good,
      bad,
      '--',
      '.',
    ],
    signal,
  );
  const paths = list.split('\0').filter(Boolean).filter(visible);
  const subject = (
    await local(root, ['show', '--no-show-signature', '-s', '--format=%s', bad], signal)
  ).trim();
  return { files: paths.slice(0, 25), fileCount: paths.length, subject: clean(subject).slice(0, 180) };
}

export async function snapshotFiles(dir: string, signal?: AbortSignal) {
  const list = await local(dir, ['ls-files', '--stage', '-z'], signal);
  const files = new Map<string, string>();
  for (const row of list.split('\0').filter(Boolean)) {
    const path = row.slice(row.indexOf('\t') + 1);
    if (visible(path)) files.set(path, row.split(' ', 2)[1]!);
  }
  return files;
}

// A checkout with CRLF conversion can differ from its own clean LF source.
// Only substitute an already frozen blob, and only if undoing exactly CRLF
// yields the same blob as both the user's stage 0 and the chosen revision.
// No clean/smudge driver, git diff or mtime-based cleanliness check is used.
async function cleanCrlf(root: string, signal?: AbortSignal) {
  const entries = await local(root, ['ls-files', '-z', '--stage', '--eol', '--', '.'], signal);
  const eligible = new Map<string, string>();
  if (!entries.includes('w/crlf')) return eligible;
  const config = await local(root, ['config', '--default=false', '--get', 'core.autocrlf'], signal);
  const auto = /^(true|yes|on|1)$/i.test(config.trim());
  for (const row of entries.split('\0')) {
    const m = /^100(?:644|755) ([0-9a-f]+) 0\ti\/lf\s+w\/crlf\s+attr\/([^\t]*)\t(.+)$/.exec(row);
    if (!m) continue;
    const attr = m[2]!.trim();
    if (/(^| )eol=crlf$/.test(attr) || (auto && ['', 'text', 'text=auto'].includes(attr)))
      eligible.set(m[3]!, m[1]!);
  }
  if (eligible.size) {
    const keys = ['filter', 'ident', 'working-tree-encoding'];
    const attributes = await local(
      root,
      ['check-attr', '-z', '--stdin', ...keys],
      signal,
      [...eligible.keys()].join('\0') + '\0',
    );
    const values = attributes.split('\0');
    for (let i = 0; i + 2 < values.length; i += 3)
      if (!['unspecified', 'unset'].includes(values[i + 2]!)) eligible.delete(values[i]!);
  }
  return eligible;
}

async function exactCrlf(path: string, oid: string) {
  // Keep the optional text check bounded. Preserve the stored blob if unsure.
  if ((await stat(path)).size > 8 * 1024 * 1024) return false;
  const bytes = await readFile(path);
  const text = bytes.toString('latin1');
  if (!text.includes('\r\n') || /[\0\r\n]/.test(text.replaceAll('\r\n', ''))) return false;
  const lf = text.replaceAll('\r\n', '\n');
  const hash = createHash(oid.length === 40 ? 'sha1' : 'sha256');
  return (
    hash
      .update('blob ' + lf.length + '\0')
      .update(lf, 'latin1')
      .digest('hex') === oid
  );
}

// Use the original object store only during assembly. Repack the selected
// blobs into an independent one-commit repo *before* checking out or running
// code. No user refs, worktrees, index entries or alternates are created.
export async function checkout(
  root: string,
  id: string,
  dest: string,
  signal?: AbortSignal,
  worktree?: { dir: string; files: Map<string, string> },
) {
  if (!sha.test(id)) throw new Error('Expected a resolved Git commit.');
  const objects = (
    await local(root, ['rev-parse', '--path-format=absolute', '--git-path', 'objects'], signal)
  ).trim();
  const listed = await local(root, ['ls-tree', '-r', '-z', id, '--', '.'], signal);
  const files = new Map<string, string>(),
    records: string[] = [];
  const crlf = worktree ? await cleanCrlf(root, signal) : undefined;
  let mirrored = 0;
  for (const entry of listed.split('\0')) {
    if (!entry) continue;
    const tab = entry.indexOf('\t');
    const path = entry.slice(tab + 1);
    if (!visible(path)) continue;
    if (tab < 0 || !/^100(?:644|755) blob [a-f0-9]+$/.test(entry.slice(0, tab)))
      throw new Error('Linked sources or submodules require a narrower project root. ' + path);
    const mode = entry.slice(0, 6);
    let oid = entry.slice(12, tab);
    const frozen = worktree?.files.get(path);
    if (worktree && frozen?.length === oid.length && crlf?.get(path) === oid) {
      signal?.throwIfAborted();
      if (await exactCrlf(join(worktree.dir, path), oid)) {
        oid = frozen;
        mirrored++;
      }
    }
    files.set(path, oid);
    records.push(mode + ' blob ' + oid + '\t' + path);
  }
  if (!records.length) throw new Error('No source files found at ' + id);
  await mkdir(dest, { mode: 0o700 });
  const format = id.length === 64 ? 'sha256' : 'sha1';
  await local(dest, ['init', '-q', '--template=', '--object-format=' + format, '-b', 'comparison'], signal);
  const info = join(dest, '.git', 'info');
  await mkdir(info, { recursive: true });
  await writeFile(join(info, 'attributes'), '* -text -crlf -filter -ident !working-tree-encoding\n');
  const sources = [objects];
  if (mirrored && worktree) sources.push(join(worktree.dir, '.git', 'objects'));
  await local(dest, ['update-index', '-z', '--index-info'], signal, records.join('\0') + '\0', sources);
  await local(dest, ['commit', '--no-verify', '-qm', 'Snapshot'], signal, undefined, sources);
  await local(dest, ['repack', '-aq'], signal, undefined, sources);
  await local(dest, ['-c', 'checkout.workers=8', 'checkout-index', '-a', '-u'], signal);
  sealCopy(dest);
  return { files, mirrored };
}

export function mount(root: string, dest: string, files: Map<string, string>, signal?: AbortSignal) {
  const folders = dependencyFolders(root, [...files.keys()]);
  signal?.throwIfAborted();
  mountDependencies(root, dest, folders);
  return folders;
}
