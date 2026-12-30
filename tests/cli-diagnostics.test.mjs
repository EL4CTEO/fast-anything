import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { Engine } from '../dist/engine.js';
import { diagnoseExcludedProgram } from '../dist/ignored.js';
import { problem } from '../dist/problems.js';
import { git } from '../dist/workspace.js';

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-cli-diag-'));
  const previous = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'home');
  t.after(() => {
    if (previous === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = previous;
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const root = join(dir, 'project');
  mkdirSync(root);
  git(root, ['init', '-q', '--template=', '-b', 'main']);
  return { root, dir };
}

test('verify, apply, and undo immediately refresh PROOF.md, report.html, and report.json', async (t) => {
  const { root } = fixture(t);
  const original = `export function pairSum(nums) {
  let acc = 0;
  for (let i = 0; i < nums.length; i++) {
    for (let j = 0; j < nums.length; j++) acc += nums[i] + nums[j];
  }
  return acc;
}
`;
  const source = join(root, 'math.mjs');
  writeFileSync(source, original);
  writeFileSync(
    join(root, 'main.mjs'),
    `import { pairSum } from './math.mjs';
for (let r = 0; r < 24; r++) {
  const arr = Array.from({ length: 4000 + (r % 5) }, (_, i) => (i + r) % 7);
  console.log(pairSum(arr));
}`,
  );
  const engine = new Engine(root);
  const { session } = await engine.execute('scan', { argv: ['node', 'main.mjs'] });
  const { workspace, attempt } = await engine.execute('prepare', {
    session,
    mode: 'native',
    strategy: 'algorithm',
    focus: 'math.mjs::pairSum',
  });
  const state = engine.vault.dir(session);
  const read = (name) => readFileSync(join(state, name), 'utf8');
  const json = () => JSON.parse(read('report.json'));
  await engine.execute('report', { session });
  assert.match(read('PROOF.md'), /No verified winner/);
  assert.equal(json().winner, undefined);

  const fast = `  if (Array.isArray(nums) && nums.length < 1000000 &&
      nums.every(x => Number.isInteger(x) && Math.abs(x) < 1000)) {
    let sum = 0;
    for (let i = 0; i < nums.length; i++) sum += nums[i];
    return 2 * nums.length * sum;
  }
`;
  const edited = original.replace('  let acc', fast + '  let acc');
  writeFileSync(join(workspace, 'math.mjs'), edited);
  // No explicit report command between verification, application, and restoration.
  const checked = await engine.execute('verify', { session, attempt: attempt.id, runs: 3 });
  assert.equal(checked.attempt.result.status, 'keep', checked.attempt.result.reason);
  assert.doesNotMatch(read('PROOF.md'), /No verified winner|\| prepared \|/);
  assert.match(read('report.html'), /Ready for review/);
  assert.equal(json().winner, attempt.id);
  assert.equal(json().attempts[0].result.status, 'keep');
  await engine.execute('apply', { session });
  for (const name of ['report.html', 'PROOF.md']) assert.ok(read(name).includes('Applied ' + attempt.id));
  assert.equal(json().applied, attempt.id);
  assert.equal(json().undone, undefined);
  assert.equal(readFileSync(source, 'utf8'), edited);
  await engine.execute('undo', { session });
  for (const name of ['report.html', 'PROOF.md']) assert.match(read(name), /Original files restored/);
  assert.equal(json().applied, undefined);
  assert.equal(json().undone, attempt.id);
  assert.equal(readFileSync(source, 'utf8'), original);

  // A report destination that cannot be replaced must not undo a successful delivery.
  const html = join(state, 'report.html');
  renameSync(html, html + '.saved');
  mkdirSync(html);
  const applied = await engine.execute('apply', { session });
  assert.equal(applied.applied, attempt.id);
  assert.match(applied.message, /report could not be updated.*fast report/);
  assert.equal(readFileSync(source, 'utf8'), edited);
  assert.equal((await engine.execute('status', { session })).applied, attempt.id);
  rmSync(html, { recursive: true });
  await engine.execute('undo', { session });
  assert.match(read('report.html'), /Original files restored/);
  assert.equal(readFileSync(source, 'utf8'), original);

  // An unsuccessful recheck must not leave the former winner on display.
  writeFileSync(join(workspace, 'math.mjs'), original);
  const rechecked = await engine.execute('verify', { session, attempt: attempt.id, runs: 3 });
  assert.equal(rechecked.attempt.result.status, 'rejected');
  assert.equal(json().winner, undefined);
  assert.equal(json().undone, undefined);
  assert.equal(json().attempts[0].result.status, 'rejected');
  assert.match(read('report.html'), /Patch withheld/);
  assert.match(read('PROOF.md'), /No verified winner/);
});

test('an ignored executable missing after the configured build names the exact rule', async (t) => {
  const { root } = fixture(t);
  mkdirSync(join(root, 'sub', 'out'), { recursive: true });
  writeFileSync(join(root, 'sub', '.gitignore'), '# local build\nout/\n');
  writeFileSync(join(root, 'sub', 'out', 'runner.exe'), '');
  writeFileSync(join(root, 'build.js'), 'console.log("build finished")');
  writeFileSync(
    join(root, 'fast.toml'),
    '[[workload]]\nname="app"\nrun=["./sub/out/runner.exe"]\n[checks]\nbuild=["node","build.js"]\n',
  );
  await assert.rejects(new Engine(root).execute('scan', {}), (error) => {
    assert.match(error.message, /sub\/out\/runner\.exe/);
    assert.match(error.message, /excluded by \.gitignore \(sub\/\.gitignore:2:out\/\)/);
    assert.match(error.message, /after running \[checks\]\.build/);
    const p = problem(error);
    assert.equal(p.code, 'excluded_artifact');
    assert.match(p.hint, /\[checks\]\.build/);
    return true;
  });
});

test('a missing build tool does not imply the build ran', async (t) => {
  const { root } = fixture(t);
  mkdirSync(join(root, 'out'));
  writeFileSync(join(root, '.gitignore'), 'out/\n');
  writeFileSync(join(root, 'out', 'builder.exe'), '');
  writeFileSync(join(root, 'main.js'), 'console.log(42)');
  writeFileSync(
    join(root, 'fast.toml'),
    '[[workload]]\nname="app"\nrun=["node","main.js"]\n[checks]\nbuild=["./out/builder.exe"]\n',
  );
  await assert.rejects(new Engine(root).execute('scan', {}), (error) => {
    assert.equal(problem(error).code, 'excluded_artifact');
    assert.match(error.message, /tools needed by \[checks\]\.build/);
    assert.doesNotMatch(error.message, /after running/);
    return true;
  });
});

test('excluded program diagnosis requires a missing relative project artifact', (t) => {
  const { root, dir } = fixture(t);
  const base = join(dir, 'base');
  mkdirSync(base);
  mkdirSync(join(root, 'target', 'release'), { recursive: true });
  const name = 'target/release/work';
  writeFileSync(join(root, name), '');
  writeFileSync(join(root, 'local'), '');
  const diagnose = (path) => diagnoseExcludedProgram(root, base, 'cannot find the program ' + path, false);
  assert.match(diagnose('./' + name), /excluded from isolated snapshots/);
  writeFileSync(join(root, '.gitignore'), '/target\n');
  assert.match(diagnose('./' + name), /\.gitignore:1:\/target/);
  assert.match(diagnose('"./' + name + '"'), /\.gitignore:1:\/target/);
  assert.match(diagnose('./' + name), /\[checks\]\.build/);
  for (const path of ['work', './local', 'target/release/missing', '../project/' + name, join(root, name)])
    assert.equal(diagnose(path), undefined, path);
  mkdirSync(join(base, 'target', 'release'), { recursive: true });
  writeFileSync(join(base, name), '');
  assert.equal(diagnose('./' + name), undefined);
});
