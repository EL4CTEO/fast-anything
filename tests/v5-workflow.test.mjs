import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';

const windows = process.platform === 'win32';
const spin = (name, n) =>
  `function ${name}(n) {\n  let x = 0;\n  for (let i = 0; i < n; i++) x = (x * 31 + i) % 9973;\n  return x;\n}\nconsole.log(${name}(${n}));\n`;

function project(t) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const top = mkdtempSync(join(tmp, 'v5-workflow-'));
  t.after(() => {
    assert.equal(dirname(top), tmp);
    rmSync(top, { recursive: true, force: true, maxRetries: 5 });
  });
  const dir = join(top, 'project');
  mkdirSync(join(dir, 'tools'), { recursive: true });
  writeFileSync(join(dir, 'tools/types.mjs'), spin('resolveTypes', 4e7));
  writeFileSync(join(dir, 'tools/small.mjs'), spin('squeeze', 2e7));
  writeFileSync(
    join(dir, 'build.mjs'),
    `import { spawnSync } from 'node:child_process';
function checkTypes() {
  return String(spawnSync(process.execPath, ['tools/types.mjs', '--token', 'hunter2secret']).stdout);
}
console.log(checkTypes().trim());
`,
  );
  // One line a shell reads: two programs, one after the other.
  writeFileSync(
    join(dir, windows ? 'steps.cmd' : 'steps.sh'),
    windows
      ? '@echo off\r\nnode tools\\types.mjs\r\nnode tools\\small.mjs\r\n'
      : 'node tools/types.mjs\nnode tools/small.mjs\n',
  );
  const env = { ...process.env, FAST_ANYTHING_HOME: join(top, 'home') };
  return (...command) => {
    const run = spawnSync(process.execPath, [resolve('dist/cli.js'), 'scan', '--json', '--', ...command], {
      cwd: dir,
      encoding: 'utf8',
      env,
    });
    assert.equal(run.status, 0, run.stderr + run.stdout);
    return { text: run.stdout, scan: JSON.parse(run.stdout).scan };
  };
}

test('a wait for a program is named without its arguments and its time is told once', (t) => {
  const { text, scan } = project(t)('node', 'build.mjs');
  const at = (name) => scan.hot.find((h) => h.symbol.name === name);
  const [wait] = at('checkTypes').waits;
  assert.equal(wait.command, 'node tools/types.mjs');
  assert.equal(wait.profiled, true);
  assert.ok(wait.seconds > 0);
  assert.doesNotMatch(text, /hunter2secret/);
  // The program's own function has the time. The one that waited for it did nothing meanwhile.
  assert.equal(scan.hot[0].symbol.name, 'resolveTypes');
  assert.ok(at('checkTypes').charged < at('resolveTypes').charged / 2);
  assert.ok(!scan.notes.some((note) => /not watched in this process|not seen from inside/.test(note)));
});

test('a script of a shell is measured by the functions of the programs it starts', (t) => {
  const scanOf = project(t);
  const { scan } = windows ? scanOf('./steps.cmd') : scanOf('sh', 'steps.sh');
  assert.equal(scan.level, 'replay');
  assert.deepEqual(
    scan.hot.slice(0, 2).map((h) => h.symbol.file + '::' + h.symbol.name),
    ['tools/types.mjs::resolveTypes', 'tools/small.mjs::squeeze'],
  );
});

test('a shell that starts nothing to time is still measured as a whole', (t) => {
  const { scan } = windows
    ? project(t)('cmd', '/c', 'echo', 'ready')
    : project(t)('sh', '-c', 'echo ready');
  assert.equal(scan.level, 'workload');
});
