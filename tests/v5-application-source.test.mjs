import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { applicationSource, projectFiles } from '../dist/languages.js';
import { git } from '../dist/workspace.js';

test('equivalent relative paths cannot turn a workload driver into an edit lead', () => {
  const allowed = applicationSource([
    ['node', './src/./sub/../driver.js'],
    ['python', '.\\lib\\.\\run.py'],
  ]);
  assert.equal(allowed('src/driver.js'), false);
  assert.equal(allowed('lib/run.py'), false);
  assert.equal(allowed('lib/Run.py'), process.platform !== 'win32');
  assert.equal(allowed('other/driver.js'), true);
});

test('direct check arguments and named extra checks stay outside whole-command edits', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-check-files-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
  mkdirSync(join(root, 'src'));
  for (const file of ['app.js', 'verify output.js', 'expected.js', 'driver.js'])
    writeFileSync(join(root, 'src', file), 'console.log(1);');
  writeFileSync(
    join(root, 'fast.toml'),
    [
      '[checks]',
      'lint = ["node", "src/verify output.js"]',
      '[[checks.extra]]',
      'name = "verify result"',
      'run = ["node", "./src/./expected.js"]',
    ].join('\n'),
  );
  git(root, ['init', '--quiet']);
  git(root, ['add', '--', 'src', 'fast.toml']);
  const select = (file) => projectFiles(root, [file], [['node', './src/./driver.js']], true);
  assert.deepEqual(select('src/app.js'), ['src/app.js']);
  for (const file of ['src/verify output.js', 'src/expected.js', 'src/driver.js'])
    assert.throws(() => select(file), /outside workloads, tests and checks/, file);
});
