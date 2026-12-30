import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { Vault, git } from '../dist/workspace.js';
import { idSchema } from '../dist/model.js';
import { snapshot, copy } from '../dist/checkout.js';

function fixture(t) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'v5-checkout-'));
  const root = join(dir, 'project');
  mkdirSync(root);
  const before = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'vault');
  t.after(() => {
    if (before === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = before;
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  writeFileSync(join(root, 'app.js'), 'console.log(1);\n');
  return { dir, root, vault: new Vault(root) };
}

test('the checkout thread still makes a private copy of the snapshot', async (t) => {
  const { vault } = fixture(t);
  const taken = await snapshot(vault, () => {});
  const dest = join(taken.state, 'copy-one');
  await copy(vault, { id: taken.id, commit: taken.commit, modules: taken.modules }, dest, () => {});
  assert.equal(git(dest, ['rev-parse', 'HEAD']).trim(), taken.commit);
  assert.equal(git(dest, ['status', '--porcelain']), '');
  assert.equal(readFileSync(join(dest, 'app.js'), 'utf8'), 'console.log(1);\n');
});

test('a copy of a snapshot that moved is still refused', async (t) => {
  const { vault } = fixture(t);
  const taken = await snapshot(vault, () => {});
  writeFileSync(join(taken.base, 'app.js'), 'console.log(2);\n');
  git(taken.base, ['commit', '--no-verify', '-qam', 'moved']);
  const dest = join(taken.state, 'copy-moved');
  await assert.rejects(
    copy(vault, { id: taken.id, commit: taken.commit, modules: taken.modules }, dest, () => {}),
    /Snapshot changed\. Scan again\./,
  );
  assert.equal(existsSync(join(dest, 'app.js')), false);
});

test('an ID that is not valid gets the same error as the schema gives', (t) => {
  const { vault } = fixture(t);
  assert.match(vault.dir('abc-123'), /abc-123$/);
  for (const bad of ['', 'Bad', 'a/b', '..', 'x'.repeat(49), 'ok\n', 7, undefined]) {
    let expected;
    try {
      idSchema.parse(bad);
    } catch (error) {
      expected = error;
    }
    assert.ok(expected, 'the schema refuses ' + JSON.stringify(bad));
    assert.throws(
      () => vault.dir(bad),
      (error) => error.constructor === expected.constructor && error.message === expected.message,
    );
  }
  // The plain check and the schema agree on what is valid, too.
  for (const good of ['a', 'mxxf3awo-d44d411608', 'a1', '0', '-', 'x'.repeat(48)]) {
    assert.equal(idSchema.parse(good), good);
    assert.ok(vault.dir(good).endsWith(good));
  }
});

test('saved sessions with a valid ID are listed, other folders are not', (t) => {
  const { vault } = fixture(t);
  for (const name of ['mxx-1', 'Bad Name', 'x'.repeat(49)]) {
    mkdirSync(join(vault.home, name), { recursive: true });
    writeFileSync(join(vault.home, name, 'session.json'), '{}');
  }
  assert.deepEqual(vault.list(), ['mxx-1']);
});

test('the checkout thread does not load the schema library', () => {
  // The thread starts for every private copy. Its files are counted in a fresh process.
  const script =
    "import { registerHooks } from 'node:module';" +
    'const seen = [];' +
    'registerHooks({ load(url, context, next) { seen.push(url); return next(url, context); } });' +
    'await import(process.argv.at(-1));' +
    "console.log(JSON.stringify(seen.filter((url) => url.startsWith('file:'))));";
  const out = execFileSync(
    process.execPath,
    ['--input-type=module', '-e', script, pathToFileURL(resolve('dist', 'checkout.js')).href],
    { encoding: 'utf8', windowsHide: true },
  );
  const files = JSON.parse(out.trim().split('\n').at(-1));
  assert.ok(files.some((url) => url.endsWith('/dist/workspace.js')));
  assert.deepEqual(
    files.filter((url) => /\/node_modules\/|\/dist\/model\.js$/.test(url)),
    [],
  );
  assert.ok(files.length <= 12, 'the checkout thread loads ' + files.length + ' files');
});

test('cleanup contention preserves the checkout error', async (t) => {
  const { vault, root } = fixture(t);
  rmSync(join(root, 'app.js'));
  let tried = false;
  vault.discardPending = async () => {
    tried = true;
    throw new Error('EBUSY cleanup');
  };
  await assert.rejects(
    snapshot(vault, () => {}),
    /No source files|no files|empty/i,
  );
  assert.equal(tried, true);
});

test('Git timeouts identify the deadline without leaking arguments', async (t) => {
  const { default: child } = await import('node:child_process');
  const { syncBuiltinESMExports } = await import('node:module');
  const { root } = fixture(t);
  const mock = t.mock.method(child, 'execFileSync', (_file, _args, options) => {
    assert.equal(options.timeout, 120000);
    throw Object.assign(new Error('sensitive argument'), { code: 'ETIMEDOUT' });
  });
  syncBuiltinESMExports();
  try {
    assert.throws(() => git(root, ['status']), {
      message: 'Git timed out after 120 seconds while running Git.',
    });
  } finally {
    mock.mock.restore();
    syncBuiltinESMExports();
  }
});
