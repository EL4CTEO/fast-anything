import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { Vault, git } from '../dist/workspace.js';
import { hash } from '../dist/system.js';
import { packedSnapshot } from '../dist/snapshot.js';
import { snapshotFiles } from '../dist/regression/git.js';
import { relative as policyPath } from '../dist/pr/policy.js';
import { snapshot } from '../dist/checkout.js';

function fixture(t) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'v4-snapshot-'));
  const root = join(dir, 'source files');
  mkdirSync(root);
  const before = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'vault');
  t.after(() => {
    if (before === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = before;
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const put = (path, data) => {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), data);
  };
  return { root, put, vault: new Vault(root) };
}

test('local comparisons and snapshots share credential exclusions, including tracked files', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  const names = [
    '.NETRC',
    '_netrc',
    '.htpasswd',
    '.dockercfg',
    '.AWS/credentials',
    '.ssh/config',
    '.kube/config',
    '.gnupg/private-keys-v1.d/key-1',
    'keys/signing.PPK',
    'keys/keystore.jks',
    'keys/keystore.keystore',
    'vault.kdbx',
    'terraform.tfstate',
    'network.tfstate.backup',
    '.git-credentials',
    '.envrc',
    'id_ed25519',
    'id_ecdsa',
    'id_rsa',
    '.pypirc',
    'cert.PFX',
    'keys/id_ecdsa_sk',
    'keys/id_ed25519_sk',
    'id_dsa',
    '.env.local',
  ];
  for (const name of names) put('app/' + name, 'fixture');
  put('app/id_rsa.pub', 'public');
  git(root, ['add', '-f', '--', '.']);
  const files = await snapshotFiles(root);
  const snap = await vault.snapshot();
  for (const name of names) {
    const file = 'app/' + name;
    assert.equal(files.has(file), false, file);
    assert.equal(policyPath.safeParse(file).success, false, file);
    assert.equal(existsSync(join(snap.base, file)), false, file);
  }
  assert.ok(files.has('app/id_rsa.pub'));
  assert.ok(policyPath.safeParse('app/id_rsa.pub').success);
  assert.ok(existsSync(join(snap.base, 'app/id_rsa.pub')));
});

test('a project without a repository keeps public examples but omits private stores', async (t) => {
  const { put, vault } = fixture(t);
  const hidden = ['.ssh/config', 'cloud/.aws/credentials', '_NETRC', 'android/debug.keystore'];
  const publicFiles = [
    'example.tfstate.json',
    'keys/example.pub',
    'lib/aws/config.js',
    'src/KeyStore.java',
  ];
  for (const file of [...hidden, ...publicFiles]) put(file, 'fixture');
  const { base } = await vault.snapshot();
  for (const file of hidden) assert.ok(!existsSync(join(base, file)), file);
  for (const file of publicFiles) assert.ok(existsSync(join(base, file)), file);
});

test('small Git snapshots match a fresh private index and notice same-size edits with identical times', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  const source = 'tools/è [1].ts';
  put('.gitattributes', '*.ts text eol=lf\n');
  put(source, 'staged\n');
  put('.env.local', 'secret');
  put('gone/package.json', '{}');
  put('tools/package.json', '{}');
  git(root, ['add', '-f', '--', '.']);
  const index = readFileSync(join(root, '.git', 'index'));
  unlinkSync(join(root, 'gone/package.json'));
  put('gone/node_modules/skip/package.json', '{}');
  put('tools/node_modules/keep/package.json', '{}');
  const binary = Buffer.alloc(1024 * 1024 + 39, 43);
  binary[1024 * 1024] = 0;
  binary[binary.length - 1] = 255;
  put('binary.dat', binary);
  put(source, 'one\r\ntwo\n');
  const at = new Date('2024-01-03T00:00:00Z');
  utimesSync(join(root, source), at, at);
  const snap = await vault.snapshot();
  assert.deepEqual(snap.modules, ['tools/node_modules']);
  assert.deepEqual(readFileSync(join(snap.base, 'binary.dat')), binary);
  assert.equal(readFileSync(join(snap.base, source), 'utf8'), 'one\r\ntwo\n');
  assert.equal(git(snap.base, ['config', '--local', 'core.autocrlf']).trim(), 'false');
  assert.equal(git(snap.base, ['config', '--local', 'core.longpaths']).trim(), 'true');
  assert.equal(git(snap.base, ['diff-files', '--name-only']), '');
  assert.equal(existsSync(join(snap.base, '.env.local')), false);
  assert.equal(existsSync(join(snap.base, 'gone')), false);

  // Use Git's ordinary file staging as an independent byte/mode reference.
  const env = { GIT_INDEX_FILE: join(snap.state, 'reference-index') };
  const expected = ['.gitattributes', source, 'binary.dat', 'tools/package.json'];
  git(
    root,
    [
      '--git-dir=' + join(snap.base, '.git'),
      '--work-tree=' + root,
      'update-index',
      '--add',
      '-z',
      '--stdin',
    ],
    Buffer.from(expected.join('\0') + '\0'),
    env,
  );
  assert.equal(git(snap.base, ['write-tree'], undefined, env).trim(), snap.tree);
  put(source, 'ONE\r\nTWO\n');
  utimesSync(join(root, source), at, at);
  const next = await vault.snapshot();
  assert.notEqual(snap.tree, next.tree);
  assert.equal(readFileSync(join(next.base, source), 'utf8'), 'ONE\r\nTWO\n');
  assert.equal(readFileSync(join(snap.base, source), 'utf8'), 'one\r\ntwo\n');
  assert.deepEqual(readFileSync(join(root, '.git', 'index')), index);
});

test(
  'a Windows Git snapshot keeps indexed modes and current bytes in a nested project',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const { root, put } = fixture(t);
    git(root, ['init', '-q', '--template=']);
    for (const file of ['app/bin/é [1]', 'app/large', 'app/removed', 'app/.npmrc', 'other/tool'])
      put(file, 'staged');
    git(root, ['add', '-f', 'app', 'other']);
    git(root, [
      'update-index',
      '--chmod=+x',
      'app/bin/é [1]',
      'app/large',
      'app/removed',
      'app/.npmrc',
      'other/tool',
    ]);
    put('app/bin/é [1]', 'current');
    put('app/large', Buffer.alloc(300000, 42));
    put('app/new file', 'new');
    unlinkSync(join(root, 'app/removed'));
    const index = readFileSync(join(root, '.git', 'index'));
    const snap = await new Vault(join(root, 'app')).snapshot();
    const entries = git(snap.base, ['ls-tree', '-r', '-z', 'HEAD']).split('\0').filter(Boolean);
    assert.deepEqual(
      entries.map((row) => [row.slice(0, 6), row.split('\t')[1]]),
      [
        ['100755', 'bin/é [1]'],
        ['100755', 'large'],
        ['100644', 'new file'],
      ],
    );
    assert.equal(readFileSync(join(snap.base, 'bin/é [1]'), 'utf8'), 'current');
    assert.deepEqual(readFileSync(join(snap.base, 'large')), Buffer.alloc(300000, 42));
    assert.deepEqual(readFileSync(join(root, '.git', 'index')), index);
  },
);

test(
  'a Git snapshot outside Windows is packed and keeps working-tree modes and unusual names',
  { skip: process.platform === 'win32' },
  async (t) => {
    const { root, put, vault } = fixture(t);
    git(root, ['init', '-q', '--template=']);
    put('bin/"é" [1]', 'run');
    chmodSync(join(root, 'bin/"é" [1]'), 0o755);
    put('large', Buffer.alloc(1024 * 1024 + 1, 42));
    put('plain', 'text');
    git(root, ['add', '.']);
    // The index says executable, the working tree does not.
    git(root, ['update-index', '--chmod=+x', 'plain']);
    const list = (dir) =>
      git(dir, ['ls-tree', '-r', '-z', 'HEAD'])
        .split('\0')
        .filter(Boolean)
        .map((row) => [row.slice(0, 6), row.slice(row.indexOf('\t') + 1)]);
    const loose = (dir) => Number.parseInt(git(dir, ['count-objects']), 10);
    const expected = [
      ['100755', 'bin/"é" [1]'],
      ['100644', 'large'],
      ['100644', 'plain'],
    ];
    const packed = await vault.snapshot();
    assert.deepEqual(list(packed.base), expected);
    assert.equal(loose(packed.base), 0);

    // Windows cannot have these names, so the packed stream refuses them.
    put('a\\b:c\td', 'other');
    const other = await vault.snapshot();
    assert.deepEqual(list(other.base), [['100644', 'a\\b:c\td'], ...expected]);
    assert.equal(readFileSync(join(other.base, 'a\\b:c\td'), 'utf8'), 'other');
  },
);

test('stream inventory drops duplicate stages and deleted paths, rejecting growth in a pending batch', async (t) => {
  const { root, put } = fixture(t);
  put('a', '1');
  put('b', '2');
  const names = [];
  await Array.fromAsync(packedSnapshot(root, 'a\0gone\0a\0b\0', () => {}, names));
  assert.deepEqual(names, ['a', 'b']);
  const changing = packedSnapshot(root, 'a\0b\0', (msg) => {
    if (msg.startsWith('Reading')) put('a', 'longer');
  });
  await assert.rejects(Array.fromAsync(changing), /Source changed/);
});

test('a nested worktree stays separate when creating the outer snapshot', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  put('source.ts', 'export const count = 1;\n');
  git(root, ['add', 'source.ts']);
  git(root, ['-c', 'user.email=local@fast.invalid', '-c', 'user.name=Local', 'commit', '-qm', 'initial']);
  git(root, ['worktree', 'add', '-q', '--detach', '.worktrees/review', 'HEAD']);
  put('.worktrees/review/extra.ts', 'throw Error("other checkout");');
  const events = [];
  const saved = await vault.snapshot((msg) => events.push(msg));
  assert.ok(events.some((msg) => msg.includes('Skipping nested repositories')));
  assert.equal(git(saved.base, ['ls-files']).trim(), 'source.ts');
  assert.ok(!existsSync(join(saved.base, '.worktrees')));
});

test('an unstaged file replacing a tracked directory supersedes its old children', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  put('settings/old', 'before');
  git(root, ['add', 'settings/old']);
  rmSync(join(root, 'settings'), { recursive: true });
  put('settings', 'now one file');
  const snapshot = await vault.snapshot();
  assert.equal(readFileSync(join(snapshot.base, 'settings'), 'utf8'), 'now one file');
  assert.equal(git(snapshot.base, ['ls-files']).trim(), 'settings');
});

test('an unstaged folder can replace a tracked file without staging the refactor', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  put('config', 'old');
  git(root, ['add', 'config']);
  const index = readFileSync(join(root, '.git', 'index'));
  unlinkSync(join(root, 'config'));
  put('config/settings.json', '{"new":true}');
  put('config/.env.local', 'not for the copy');
  const snap = await vault.snapshot();
  assert.equal(git(snap.base, ['ls-files']).trim(), 'config/settings.json');
  assert.equal(readFileSync(join(snap.base, 'config/settings.json'), 'utf8'), '{"new":true}');
  assert.deepEqual(readFileSync(join(root, '.git', 'index')), index);
});

test('delivery checks the same tree after nested file and folder replacements', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  for (const path of ['pkg/old', 'empty', 'src/nested/tree/a.ts', 'conflict.ts']) put(path, 'staged');
  git(root, ['add', '--', '.']);
  // An unmerged path has three index entries but one working file. An
  // unpopulated submodule has a gitlink and no project files to stage.
  const blob = git(root, ['rev-parse', ':conflict.ts']).trim();
  const records = [
    '0 ' + '0'.repeat(blob.length) + '\tconflict.ts',
    ...[1, 2, 3].map((stage) => '100644 ' + blob + ' ' + stage + '\tconflict.ts'),
    '160000 ' + '1'.repeat(blob.length) + '\tvendor/lib',
  ];
  git(root, ['update-index', '-z', '--index-info'], Buffer.from(records.join('\0') + '\0'));
  const index = readFileSync(join(root, '.git', 'index'));
  unlinkSync(join(root, 'pkg/old'));
  unlinkSync(join(root, 'empty'));
  rmSync(join(root, 'src/nested'), { recursive: true });
  const file = 'pkg/old/deep/é [2].ts';
  const initial = 'export const n = 1;\n';
  const updated = 'export const n = 2;\n';
  put(file, initial);
  put('empty/.env.local', 'excluded');
  put('src/nested', 'now a file');
  put('conflict.ts', 'working bytes');
  const { id, commit, tree, modules, state, base } = await vault.snapshot();
  assert.deepEqual(git(base, ['ls-files', '-z']).split('\0'), ['conflict.ts', file, 'src/nested', '']);
  assert.equal(readFileSync(join(base, 'conflict.ts'), 'utf8'), 'working bytes');

  const a = {
    id: 'a1',
    focus: { file },
    choice: { kind: 'native' },
    result: { status: 'keep', timing: { low: 1.75 } },
  };
  const s = {
    id,
    commit,
    tree,
    modules,
    root: vault.root,
    attempts: [a],
    request: {},
    scan: { level: 'workload' },
  };
  const dir = join(state, a.id);
  const edit = join(dir, 'edit');
  mkdirSync(dir);
  vault.clone(s, edit);
  writeFileSync(join(edit, file), updated);
  const { paths, patch } = vault.patch(s, a);
  assert.deepEqual(paths, [file]);
  writeFileSync(join(dir, 'change.patch'), patch);
  a.patch = hash(patch);
  a.paths = paths;
  a.files = { [file]: [hash(initial), hash(updated)] };
  const proof = join(dir, 'proof-' + a.patch.slice(0, 16), file);
  mkdirSync(dirname(proof), { recursive: true });
  writeFileSync(proof, updated);
  vault.save(s);

  const read = () => readFileSync(join(root, file), 'utf8');
  put('src/nested', 'later edit');
  assert.throws(() => vault.deliver(s, a, false), /Project changed/);
  assert.equal(read(), initial);
  put('src/nested', 'now a file');
  vault.deliver(s, a, false);
  assert.equal(read(), updated);
  put(file, 'later edit');
  assert.throws(() => vault.deliver(s, a, true), /Refusing to overwrite/);
  assert.equal(read(), 'later edit');
  put(file, updated);
  vault.deliver(s, a, true);
  assert.equal(read(), initial);
  assert.deepEqual(readFileSync(join(root, '.git', 'index')), index);
});

test('a stale tracked file cannot hide a nested repository or a linked folder', async (t) => {
  const { root, put } = fixture(t);
  put('other/file', 'separate');
  put('repo/.git', 'gitdir: ../other');
  const read = (file) => Array.fromAsync(packedSnapshot(root, file + '\0', () => {}));
  await assert.rejects(read('repo'), /Linked sources or submodules/);
  await assert.rejects(read('repo/file'), /Linked sources or submodules/);
  symlinkSync(join(root, 'other'), join(root, 'link'), process.platform === 'win32' ? 'junction' : 'dir');
  await assert.rejects(read('link'), /Linked sources or submodules/);
  await assert.rejects(read('link/file'), /Linked sources or submodules/);
});

test('snapshot batches preserve file boundaries, order and stream large inputs', async (t) => {
  const { root, put } = fixture(t);
  const files = [];
  for (let i = 0; i < 205; i++) {
    const name = 'lib/' + i + '.bin';
    const data = Buffer.alloc([0, 1, 257, 1024 * 1024 - 1, 1024 * 1024, 1024 * 1024 + 1][i] ?? 73, i);
    files.push({ name, data });
    put(name, data);
  }
  const names = [];
  const chunks = await Array.fromAsync(
    packedSnapshot(root, files.map((f) => f.name).join('\0'), () => {}, names),
  );
  assert.deepEqual(
    names,
    files.map((f) => f.name),
  );
  const body = Buffer.concat(chunks.slice(1, -1));
  let at = 0;
  for (const { name, data } of files) {
    const header = Buffer.from('M 100644 inline ' + JSON.stringify(name) + '\ndata ' + data.length + '\n');
    assert.ok(body.subarray(at, at + header.length).equals(header), name);
    at += header.length;
    assert.ok(body.subarray(at, at + data.length).equals(data), name);
    at += data.length;
    assert.equal(body[at++], 10);
  }
  assert.equal(at, body.length);
  assert.ok(chunks.every((c) => c.length <= 3 * 1024 * 1024 + 16384));
});

test('standalone snapshots retain binary bytes, ignore rules and executable modes', async (t) => {
  const { root, put, vault } = fixture(t);
  put('.gitignore', 'cache/\n');
  put('cache/private', 'omit');
  put('tool', '#!/bin/sh\nexit 0\n');
  if (process.platform !== 'win32') chmodSync(join(root, 'tool'), 0o755);
  const binary = Buffer.from([255, 0, 1, 13, 10]);
  put('raw.dat', binary);
  const snap = await vault.snapshot();
  assert.equal(existsSync(join(snap.base, 'cache')), false);
  assert.deepEqual(readFileSync(join(snap.base, 'raw.dat')), binary);
  if (process.platform !== 'win32') assert.match(git(snap.base, ['ls-tree', 'HEAD', 'tool']), /^100755 /);
  const trial = join(snap.state, 'trial');
  await vault.clone(snap, trial);
  assert.equal(git(trial, ['rev-parse', 'HEAD^{tree}']).trim(), snap.tree);
  assert.deepEqual(readFileSync(join(trial, 'raw.dat')), binary);
});

test('an inventory with only deleted files cannot leave behind a usable private checkout', async (t) => {
  const { root, put, vault } = fixture(t);
  git(root, ['init', '-q', '--template=']);
  put('gone', 'removed');
  git(root, ['add', 'gone']);
  unlinkSync(join(root, 'gone'));
  await assert.rejects(
    snapshot(vault, () => {}),
    /No source files/,
  );
  assert.deepEqual(readdirSync(vault.home), []);
});
