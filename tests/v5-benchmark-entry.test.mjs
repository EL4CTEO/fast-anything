import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { mkdtempSync, writeFileSync, mkdirSync, existsSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

import { execution, inspectProject } from '../dist/ts/project.js';
import { Engine } from '../dist/engine.js';
function tree(t, files) {
  const root = mkdtempSync(join(tmpdir(), 'entry-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const [file, text] of Object.entries(files)) writeFileSync(join(root, file), text);
  return root;
}
for (const [file, command] of [
  ['bench.py', 'python'],
  ['benchmark.mjs', 'node'],
  ['perf.ts', 'node'],
  ['orders.bench.cjs', 'node'],
  ['export-workload.py', 'python'],
  ['workload.js', 'node'],
]) {
  test('inspect and run agree on the only local benchmark, ' + file, async (t) => {
    const root = tree(t, { [file]: 'throw new Error("never execute on inspect")', 'app.py': '' });
    const argv = [command, file];
    const info = await new Engine(root).execute('inspect');
    assert.deepEqual(info.project.benchmark, argv);
    assert.ok(
      info.actions.some(
        (a) => a.command === 'scan' && JSON.stringify(a.args?.argv) === JSON.stringify(argv),
      ),
    );
    assert.deepEqual(execution(root, {}).argv, argv);
    assert.deepEqual(execution(root, { argv: ['node', 'else.mjs'] }).argv, ['node', 'else.mjs']);
    assert.equal(existsSync(join(root, 'fast.toml')), false);
  });
}
test('two conventional files, a directory, or no benchmark never pick an entry', (t) => {
  for (const files of [
    { 'bench.py': '', 'benchmark.mjs': '' },
    { 'main.ts': '', 'serve.py': '', 'bench.test.js': '' },
  ]) {
    const root = tree(t, files);
    mkdirSync(join(root, 'perf.py'));
    assert.equal(inspectProject(root).benchmark, undefined);
    assert.throws(() => execution(root, {}), /No command to measure was given/);
  }
});
test('scripts, named workloads and fast.toml retain precedence over standalone files', (t) => {
  const root = tree(t, {
    'bench.mjs': '',
    'package.json': JSON.stringify({ scripts: { bench: 'node other.js', test: 'node unit.js' } }),
  });
  assert.equal(inspectProject(root).benchmark, undefined);
  assert.deepEqual(execution(root, {}).argv, ['npm', '--silent', 'run', 'bench']);
  writeFileSync(join(root, 'fast.toml'), '[[workload]]\nname="saved"\nrun=["node","saved.js"]\n');
  assert.equal(inspectProject(root).benchmark, undefined);
  assert.equal(execution(root, {}).argv, undefined);
});
test('inferred project checks survive selecting a standalone file', (t) => {
  const root = tree(t, {
    'bench.mjs': '',
    'package.json': JSON.stringify({ scripts: { test: 'node unit.mjs', typecheck: 'tsc --noEmit' } }),
  });
  const selected = execution(root, {});
  assert.deepEqual(selected.argv, ['node', 'bench.mjs']);
  assert.deepEqual(selected.test, ['npm', '--silent', 'run', 'test']);
  assert.deepEqual(selected.typecheck, ['npm', '--silent', 'run', 'typecheck']);
  assert.throws(() => execution(root, { workspace: 'no-such-package' }), /workspace/);
});
test('a configured watcher is never bypassed by guessing its entry file', (t) => {
  const root = tree(t, {
    'bench.mjs': '',
    'package.json': '{"scripts":{"bench":"node --watch bench.mjs"}}',
  });
  assert.equal(inspectProject(root).benchmark, undefined);
  assert.throws(() => execution(root, {}), /No command to measure was given/);
});
test('a JS benchmark importing local TypeScript uses the installed runner only for real imports', (t) => {
  const root = tree(t, {
    'bench.mjs': 'import { run } from "./run.ts"; console.log(run());',
    'run.ts': 'export const run = () => 1;',
  });
  assert.deepEqual(execution(root, {}).argv, ['node', 'bench.mjs']);
  mkdirSync(join(root, 'node_modules', 'tsx'), { recursive: true });
  writeFileSync(join(root, 'node_modules', 'tsx', 'package.json'), '{}');
  assert.deepEqual(execution(root, {}).argv, ['node', '--import', 'tsx', 'bench.mjs']);
  for (const source of [
    '// import "./run.ts";',
    'console.log(\'import "./run.ts";\');',
    'import "./run.js";',
    'import "unrelated.ts";',
  ]) {
    writeFileSync(join(root, 'bench.mjs'), source);
    assert.deepEqual(execution(root, {}).argv, ['node', 'bench.mjs']);
  }
});
test('a TypeScript entry uses the installed runner and init keeps its argv', async (t) => {
  const root = tree(t, { 'benchmark.ts': 'throw Error("do not run")' });
  mkdirSync(join(root, 'node_modules', 'tsx'), { recursive: true });
  writeFileSync(join(root, 'node_modules', 'tsx', 'package.json'), '{}');
  const argv = ['node', '--import', 'tsx', 'benchmark.ts'];
  assert.deepEqual(execution(root, {}).argv, argv);
  await new Engine(root).execute('init');
  assert.deepEqual(inspectProject(root).workloads, ['main']);
  assert.equal(execution(root, {}).argv, undefined);
  assert.deepEqual(execution(root, {}).imports, ['tsx']);
});
