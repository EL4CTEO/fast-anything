import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { join, resolve, dirname } from 'node:path';
import { tmpdir } from 'node:os';
import { parse } from 'smol-toml';
import { inspectProject, execution, configText } from '../dist/ts/project.js';
import { Engine } from '../dist/engine.js';

const tmp = mkdtempSync(join(tmpdir(), 'typescript workspace è-'));
process.env.FAST_ANYTHING_HOME = join(tmp, 'vault');
test.after(() => rmSync(tmp, { recursive: true, force: true, maxRetries: 5 }));
const write = (file, value) => {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, typeof value === 'string' ? value : JSON.stringify(value));
};
const mount = (from, to) => {
  mkdirSync(dirname(to), { recursive: true });
  symlinkSync(from, to, process.platform === 'win32' ? 'junction' : 'dir');
};
function workspace(name) {
  const root = join(tmp, name);
  cpSync(resolve('examples/ts-workspace'), root, {
    recursive: true,
    filter: (f) => !/(?:^|[\\/])node_modules(?:$|[\\/])/.test(f),
  });
  return root;
}
test('read-only project discovery selects a unique workspace and its root checks', async () => {
  const root = workspace('npm');
  const info = inspectProject(root);
  assert.equal(info.manager, 'npm');
  assert.deepEqual(info.suggestion, { workspace: 'apps/report', script: 'bench' });
  assert.equal(info.packages.length, 4);
  const plan = execution(root, {});
  assert.deepEqual(plan.argv, ['npm', '--silent', '--workspace=./apps/report', 'run', 'bench']);
  assert.deepEqual(plan.imports, ['tsx']);
  assert.equal(plan.config, 'apps/report/tsconfig.json');
  assert.deepEqual(plan.test, ['npm', '--silent', 'run', 'test']);
  assert.deepEqual(plan.typecheck, ['npm', '--silent', 'run', 'typecheck']);
  assert.deepEqual(execution(root, { workspace: '@store/report', script: 'bench' }), plan);
  assert.deepEqual(execution(root, { script: 'bench' }), plan);
  assert.deepEqual(execution(root, { workspace: 'apps/report', noInfer: true }).test, undefined);
  const e = new Engine(root);
  const inspected = await e.execute('inspect');
  assert.equal(inspected.project.suggestion.script, 'bench');
  assert.ok(!existsSync(e.vault.home));
  await e.execute('init');
  const settings = parse(readFileSync(join(root, 'fast.toml'), 'utf8'));
  assert.deepEqual(settings.workload[0].run, plan.argv);
  assert.deepEqual(settings.checks.test, plan.test);
  assert.deepEqual(settings.checks.typecheck, plan.typecheck);
  const resumed = execution(root, {});
  assert.equal(resumed.argv, undefined);
  assert.deepEqual(resumed.imports, ['tsx']);
  assert.equal(resumed.workspace, 'apps/report');
  assert.equal(resumed.test, undefined);
  await assert.rejects(e.execute('init'), /already exists/);
});
test('pnpm include and exclude globs, ambiguous scripts and explicit checks', () => {
  const root = workspace('pnpm');
  write(
    join(root, 'pnpm-workspace.yaml'),
    "packages:\n  - 'apps/*'\n  - 'packages/*'\n  - '!packages/normalizers'\n",
  );
  write(join(root, 'apps/batch/package.json'), {
    name: 'batch',
    scripts: { 'bench:small': 'node app.js', 'perf:watch': 'node --watch main.ts' },
  });
  const project = inspectProject(root);
  assert.equal(project.manager, 'pnpm');
  assert.ok(!project.packages.some((p) => p.name === '@store/normalizers'));
  assert.ok(!project.suggestion);
  assert.throws(() => execution(root, {}), /No command to measure was given/);
  assert.throws(() => execution(root, { workspace: '../outside' }), /workspace/);
  assert.throws(() => execution(root, { workspace: 'batch', script: 'does-not-exist' }), /No script/);
  const chosen = execution(root, { workspace: 'batch', test: ['node', 'checks.js'] });
  assert.deepEqual(chosen.argv, ['pnpm', '--dir', './apps/batch', '--silent', 'run', 'bench:small']);
  assert.deepEqual(chosen.test, ['node', 'checks.js']);
  assert.deepEqual(parse(configText(chosen)).checks.test, chosen.test);
});
test('auto-selecting a root benchmark wrapper keeps the workspace test', () => {
  const root = join(tmp, 'wrapper');
  write(join(root, 'package.json'), { workspaces: ['pkg'], scripts: { bench: 'npm run -w pkg bench' } });
  write(join(root, 'pkg/package.json'), {
    name: 'pkg',
    scripts: { bench: 'node main.mjs', test: 'node test.mjs' },
  });
  const plan = execution(root, {});
  assert.deepEqual(plan.argv, ['npm', '--silent', 'run', 'bench']);
  assert.deepEqual(plan.test, ['npm', '--silent', '--workspace=./pkg', 'run', 'test']);
});
test('a root benchmark inherits only missing workspace checks and respects explicit options', () => {
  const root = join(tmp, 'forwarded-checks');
  const scripts = {
    bench: 'npm -w @store/report run bench',
    build: 'npm run -w @store/report build',
    test: 'npm run test -w @store/report',
  };
  write(join(root, 'package.json'), { workspaces: ['apps/*'], scripts });
  write(join(root, 'apps/report/package.json'), {
    name: '@store/report',
    scripts: { bench: 'node main.mjs', build: 'tsc', typecheck: 'tsc --noEmit', test: 'node test.mjs' },
  });
  const plan = execution(root, { script: 'bench' });
  assert.deepEqual(plan.build, ['npm', '--silent', 'run', 'build']);
  assert.deepEqual(plan.test, ['npm', '--silent', 'run', 'test']);
  assert.deepEqual(plan.typecheck, ['npm', '--silent', '--workspace=./apps/report', 'run', 'typecheck']);
  const explicit = ['node', 'chosen-test.js'];
  assert.deepEqual(execution(root, { test: explicit }).test, explicit);
  const disabled = execution(root, { noInfer: true });
  assert.deepEqual(disabled.argv, plan.argv);
  for (const kind of ['build', 'test', 'typecheck']) assert.equal(disabled[kind], undefined);
});
test('npm test workspace checks stop at script arguments and do not expand direct commands', () => {
  const root = join(tmp, 'npm-test');
  const manifest = (test) =>
    write(join(root, 'package.json'), { workspaces: ['apps/*'], scripts: { bench: 'node run.js', test } });
  write(join(root, 'apps/report/package.json'), {
    name: '@store/report',
    scripts: { test: 'node test.js' },
  });
  for (const command of [
    'npm test -w @store/report',
    'npm -w ./apps/report test',
    'npm test -w=@store/report',
    'NPM.CMD -w @store/report test',
  ]) {
    manifest(command);
    assert.deepEqual(execution(root, {}).test, ['npm', '--silent', 'run', 'test'], command);
  }
  for (const command of [
    'npm test -- -w @store/report',
    'npm test -w @store/report -- -w 4',
    'npm test -w @store/report -- -w=4',
    'npm test -w=',
    'npm -w @store/report test -- --watch',
    'npm test -w',
    'npm test -w @store/report && node server.js',
    'pnpm test -w @store/report',
  ]) {
    manifest(command);
    assert.equal(execution(root, {}).test, undefined, command);
  }
  write(join(root, 'apps/editing/package.json'), '{');
  for (const argv of [
    ['npm', 'test'],
    ['npm', 'test', '-w', '@store/report'],
    ['npm', 'exec', '--', 'run', 'bench'],
  ]) {
    assert.deepEqual(execution(root, { argv }), { argv, test: undefined });
  }
});
test('watch mode and development servers are never inferred as a benchmark', () => {
  const root = join(tmp, 'server');
  write(join(root, 'package.json'), {
    name: 'api',
    scripts: {
      start: 'node server.js',
      dev: 'vite',
      benchmark: 'vitest --watch',
      'bench:watch': 'tsc -w src.ts',
      'bench:args': 'npm run bench -- -w pkg',
      'bench:missing': 'npm run bench -w',
      'bench:chain': 'npm run bench && tsc -w src.ts',
      'bench:pnpm': 'pnpm run -w pkg bench',
      'bench:both': 'npm run -w pkg bench -- -w src.ts',
      'bench:ui': 'npm run -w pkg bench -- --ui',
      'bench:compound': 'npm run -w pkg bench && node serve.js',
      'bench:exec': 'npm exec -- tsc -w src.ts',
      'bench:flag': 'npm run bench -w --silent',
      test: 'echo "Error: no test specified" && exit 1',
    },
  });
  const project = inspectProject(root);
  assert.deepEqual(project.packages[0].benchmarks, []);
  assert.ok(!project.suggestion);
  assert.ok(!project.packages[0].checks.test);
  assert.throws(() => execution(root, {}), /No command to measure was given/);
});
test('a configured workload keeps precedence over inferred build and test commands', () => {
  const root = workspace('config');
  write(
    join(root, 'fast.toml'),
    '[[workload]]\nname="jobs"\nrun=["node","tasks.js"]\n[checks]\ntest=["node","unit.js"]\n',
  );
  const selected = execution(root, { workload: 'jobs' });
  assert.equal(selected.test, undefined);
  assert.equal(selected.typecheck, undefined);
  assert.equal(selected.argv, undefined);
  assert.throws(() => execution(root, { workspace: 'apps/report', workload: 'jobs' }), /workload/);
  assert.throws(() => execution(root, { script: 'bench', argv: ['node', 'app.js'] }), /argv/);
});
test('npm workspace with tsx and path aliases is measured, rewritten, typechecked, replayed and timed', async () => {
  const root = workspace('store');
  // No registry access in this test. Use exactly the toolchain installed by npm ci.
  for (const pkg of ['tsx', 'typescript', '@types', '@typescript', '.bin', 'undici-types']) {
    if (existsSync(resolve('node_modules', pkg)))
      mount(resolve('node_modules', pkg), join(root, 'node_modules', pkg));
  }
  mount(join(root, 'packages/catalog'), join(root, 'node_modules/@store/catalog'));
  const e = new Engine(root);
  const file = join(root, 'packages/catalog/src/orders.ts');
  const original = readFileSync(file);
  const run = await e.execute('go', { mode: 'native', limit: 1, runs: 3 });
  const a = run.attempts[0];
  assert.equal(
    a.focus.file,
    'packages/catalog/src/orders.ts',
    JSON.stringify({
      hot: run.scan?.hot,
      issues: run.scan?.issues?.slice(0, 3),
      focus: run.plan?.focus,
    }).slice(0, 6000),
  );
  assert.equal(a.focus.name, 'firstQuotes');
  assert.equal(a.choice.language, 'typescript');
  assert.equal(a.choice.rewrite?.id, 'membership');
  assert.ok(a.result?.timing, JSON.stringify(a.result));
  assert.ok(a.result.replay.recorded > 0);
  assert.deepEqual(a.result.checks, ['typecheck', 'test']);
  assert.equal(a.result.timing.samples.control.length, 3);
  assert.deepEqual(readFileSync(file), original);
  assert.match((await e.execute('diff', { session: run.session, attempt: a.id })).diff, /new Set<string>/);
});
test('raw package-manager argv parses workspace flags, Windows shims, and script passthrough args', () => {
  const root = workspace('raw-argv');
  const rootManifest = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  rootManifest.scripts.bench = 'node --import tsx root-bench.ts';
  write(join(root, 'package.json'), rootManifest);

  for (const argv of [
    ['npm', 'run', '-w', 'apps/report', 'bench'],
    ['npm', 'run', '-w=apps/report', 'bench'],
    ['npm', 'run', '--workspace', '@store/report', 'bench'],
    ['npm', 'run', 'bench', '-w', 'apps/report'],
    ['NPM.CMD', 'run', '-w', 'apps/report', 'bench'],
    ['pnpm', 'run', '--dir', './apps/report', 'bench'],
    ['pnpm', '--dir=./apps/report', 'run', 'bench'],
    ['pnpm', '-C', 'apps/report', 'run', 'bench'],
    ['bun.exe', '--cwd=./apps/report', 'run', 'bench'],
    ['yarn', '--silent', 'workspace', '@store/report', 'run', 'bench'],
    ['npm', 'run', '-w', 'apps/report', 'bench', '--', '-w', '4'],
  ]) {
    const plan = execution(root, { argv });
    assert.equal(plan.workspace, 'apps/report', argv.join(' '));
    assert.equal(plan.script, 'bench', argv.join(' '));
    assert.deepEqual(plan.imports, ['tsx'], argv.join(' '));
    assert.equal(plan.config, 'apps/report/tsconfig.json', argv.join(' '));
  }

  for (const argv of [
    ['npm', 'run', 'bench', '--', '-w', '4'],
    ['npm', 'run', 'bench', '--', '--workspace=other'],
    ['pnpm', '-w', 'run', 'bench'],
    ['pnpm', 'run', 'bench', '--dir', 'fixtures'],
    ['bun', 'run', 'bench', '--cwd', 'fixtures'],
  ]) {
    const plan = execution(root, { argv });
    assert.equal(plan.workspace, '.', argv.join(' '));
    assert.equal(plan.script, 'bench', argv.join(' '));
    assert.deepEqual(plan.imports, ['tsx'], argv.join(' '));
  }

  const execPlan = execution(root, { argv: ['npm', 'exec', '--', 'run', 'bench'] });
  assert.equal(execPlan.script, undefined);
  assert.equal(execPlan.workspace, undefined);
});
