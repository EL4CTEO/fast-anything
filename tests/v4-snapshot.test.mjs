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
  unlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { Vault, git } from '../dist/workspace.js';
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
    '.git-credentials',
    '.envrc',
    'id_ed25519',
    'id_ecdsa',
    'id_rsa',
    '.pypirc',
    'cert.PFX',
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
  assert.ok(existsSync(join(snap.base, 'app/id_rsa.pub')));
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
    put('large', Buffer.alloc(300000, 42));
    put('plain', 'text');
    // Git keeps an import of fewer than 100 objects loose.
    for (let i = 0; i < 100; i++) put('many/' + i, String(i));
    git(root, ['add', '.']);
    // The index says executable, the working tree does not.
    git(root, ['update-index', '--chmod=+x', 'plain']);
    const list = (dir) =>
      git(dir, ['ls-tree', '-r', '-z', 'HEAD'])
        .split('\0')
        .filter((row) => row && !row.includes('\tmany/'))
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
  vault.clone(snap, trial);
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
