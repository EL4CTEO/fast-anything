import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { Vault, git, sealCopy } from '../dist/workspace.js';
import { copy, snapshot } from '../dist/checkout.js';

function fixture(t, repository = true) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'v5-private-copy-'));
  const root = join(dir, 'project');
  mkdirSync(root);
  // Keep the enclosing repository of these tests out of the project.
  const before = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'vault');
  t.after(() => {
    if (before === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = before;
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const put = (path, data, place = root) => {
    mkdirSync(dirname(join(place, path)), { recursive: true });
    writeFileSync(join(place, path), data);
  };
  if (repository) git(root, ['init', '-q', '--template=']);
  return { root, put, vault: new Vault(root) };
}
const seal = (tree) => statSync(join(tree, '.git', 'fast-anything-sealed'), { bigint: true });

test('a trial copy is a repository of its own that Git finds in order', async (t) => {
  const { put, vault } = fixture(t);
  put('.gitattributes', '* text eol=crlf\n');
  put('src/à b.js', 'one\ntwo\r\n');
  put('binary', Buffer.from([0, 13, 10, 255]));
  const taken = await snapshot(vault, () => {});
  const dest = join(taken.state, 'a1');
  await copy(vault, taken, dest, () => {});
  assert.equal(git(dest, ['rev-parse', 'HEAD', 'HEAD^{tree}']), taken.commit + '\n' + taken.tree + '\n');
  assert.equal(git(dest, ['symbolic-ref', 'HEAD']).trim(), 'refs/heads/baseline');
  assert.equal(git(dest, ['status', '--porcelain']), '');
  assert.equal(git(dest, ['config', '--local', 'core.autocrlf']).trim(), 'false');
  git(dest, ['fsck', '--connectivity-only']);
  assert.equal(readFileSync(join(dest, 'src/à b.js'), 'utf8'), 'one\ntwo\r\n');
  assert.deepEqual(readFileSync(join(dest, 'binary')), Buffer.from([0, 13, 10, 255]));
  // A commit in the copy stays there.
  put('src/à b.js', 'changed\n', dest);
  git(dest, ['commit', '--no-verify', '-qam', 'trial']);
  assert.notEqual(git(dest, ['rev-parse', 'HEAD']).trim(), taken.commit);
  assert.equal(git(taken.base, ['rev-parse', 'HEAD']).trim(), taken.commit);
  assert.equal(git(taken.base, ['status', '--porcelain']), '');
});

test('a copy is still made when Git keeps the branch in another way', async (t) => {
  const { put, vault } = fixture(t);
  put('a.js', '1\n');
  const taken = await snapshot(vault, () => {});
  git(taken.base, ['pack-refs', '--all', '--prune']);
  assert.equal(existsSync(join(taken.base, '.git/refs/heads/baseline')), false);
  const dest = join(taken.state, 'a1');
  await copy(vault, taken, dest, () => {});
  assert.equal(git(dest, ['rev-parse', 'HEAD']).trim(), taken.commit);
  assert.equal(readFileSync(join(dest, 'a.js'), 'utf8'), '1\n');
});

test('the seal is newer than everything Git wrote, and a new seal is a new file', async (t) => {
  const { put, vault } = fixture(t);
  for (let i = 0; i < 120; i++) put('m' + (i % 7) + '/f' + i + '.js', 'export default ' + i + ';\n');
  const taken = await snapshot(vault, () => {});
  const dest = join(taken.state, 'a1');
  await copy(vault, taken, dest, () => {});
  for (const tree of [taken.base, dest]) {
    const at = seal(tree).ctimeNs;
    for (const file of [
      ...git(tree, ['ls-files', '-z']).split('\0').filter(Boolean),
      '.git/index',
      '.git/HEAD',
    ])
      assert.ok(statSync(join(tree, file), { bigint: true }).ctimeNs < at, file);
  }
  const first = seal(dest).ctimeNs;
  await new Promise((done) => setTimeout(done, 30));
  sealCopy(dest);
  assert.ok(seal(dest).ctimeNs > first);
});

test('a folder in no repository is copied with its ignore rules, and a nested repository is refused', async (t) => {
  // An ignored folder of a repository counts as a project of its own, as in target/ of this one.
  const { root, put, vault } = fixture(t, false);
  put('.gitignore', 'cache/\n*.log\n');
  put('cache/x', 'omit');
  put('sub/run.log', 'omit');
  put('sub/.env', 'SECRET=1');
  put('sub/node_modules/dep/index.js', 'omit');
  put('sub/keep.txt', 'a\r\nb\n');
  put('main.py', 'print(1)\n');
  const taken = await vault.snapshot();
  assert.deepEqual(git(taken.base, ['ls-files']).trim().split('\n'), [
    '.gitignore',
    'main.py',
    'sub/keep.txt',
  ]);
  assert.equal(readFileSync(join(taken.base, 'sub/keep.txt'), 'utf8'), 'a\r\nb\n');
  assert.equal(git(taken.base, ['status', '--porcelain']), '');
  assert.equal(existsSync(join(root, '.git')), false);
  mkdirSync(join(root, 'inner'));
  git(join(root, 'inner'), ['init', '-q', '--template=']);
  put('inner/a.js', '1\n');
  git(join(root, 'inner'), ['add', '-A']);
  git(join(root, 'inner'), ['commit', '--no-verify', '-qm', 'x']);
  await assert.rejects(
    vault.snapshot(),
    /Linked sources or submodules require a narrower project root\. inner/,
  );
  for (const id of readdirSync(vault.home)) assert.match(id, /^[a-z0-9]+-[a-f0-9]+$/);
});
