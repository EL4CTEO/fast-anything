import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { parse } from 'smol-toml';
import { configText, execution, inspectProject } from '../dist/ts/project.js';

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'fa-project-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const put = (name, value) => {
    const file = join(root, name);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, typeof value === 'string' ? value : JSON.stringify(value));
  };
  return { root, put };
}

test('direct workloads do not require a valid manifest in an unrelated workspace', (t) => {
  const { root, put } = fixture(t);
  put('package.json', {
    name: 'main',
    workspaces: ['packages/*'],
    scripts: { build: 'tsc', typecheck: 'tsc --noEmit', test: 'node checks.js' },
  });
  put('packages/editing/package.json', '{');
  put('tsconfig.json', '{"compilerOptions":{"outDir":"dist"}}');
  const argv = ['node', '--import', 'tsx', 'src/main.ts'];
  const command = execution(root, { argv });
  assert.deepEqual(command.argv, argv);
  assert.deepEqual(command.build, ['npm', '--silent', 'run', 'build']);
  assert.deepEqual(command.typecheck, ['npm', '--silent', 'run', 'typecheck']);
  assert.deepEqual(command.test, ['npm', '--silent', 'run', 'test']);
  assert.deepEqual(command.imports, ['tsx']);
  assert.equal(command.config, 'tsconfig.json');
  assert.deepEqual(execution(root, { argv, noInfer: true }), { argv, test: undefined });

  put('fast.toml', '[[workload]]\nname="app"\nrun=["node","--import","tsx","src/main.ts"]\n');
  const explicit = execution(root, { workload: 'app', test: ['node', 'chosen.js'] });
  assert.deepEqual(explicit, {
    argv: undefined,
    test: ['node', 'chosen.js'],
    imports: ['tsx'],
    config: 'tsconfig.json',
  });
  assert.throws(() => inspectProject(root), /packages.*editing.*package\.json/);
  assert.throws(() => execution(root, { script: 'bench' }), /packages.*editing.*package\.json/);
});

test('only inferred placeholder tests are skipped, with a warning and precedence for real checks', (t) => {
  const { root, put } = fixture(t);
  const argv = ['node', '--import', 'tsx', 'bench.mjs'];
  const test = 'node -e "console.error(\'Run a test script: ./check.sh --run <file>.\'); process.exit(1)"';
  const manifest = (more = {}) =>
    put('package.json', { scripts: { bench: 'node bench.mjs', test, ...more } });
  manifest();
  const plan = execution(root, { argv });
  assert.equal(plan.test, undefined);
  assert.match(plan.testWarning, /placeholder.*explicit test.*checks\.test/);
  assert.ok(inspectProject(root).warnings.includes(plan.testWarning));
  assert.equal(execution(root, { script: 'bench' }).testWarning, plan.testWarning);
  assert.equal(execution(root, { argv, noInfer: true }).testWarning, undefined);
  const explicit = ['npm', 'test'];
  const chosen = execution(root, { argv, test: explicit });
  assert.deepEqual(chosen.test, explicit);
  assert.equal(chosen.testWarning, undefined);
  assert.deepEqual(parse(configText(chosen)).checks.test, explicit);
  manifest({ 'test:unit': 'node --test' });
  assert.deepEqual(execution(root, { argv }).test, ['npm', '--silent', 'run', 'test:unit']);
  assert.equal(execution(root, { argv }).testWarning, undefined);
  manifest();
  put('fast.toml', '[[workload]]\nname="app"\nrun=["node","bench.mjs"]\n[checks]\ntest=["npm","test"]\n');
  assert.equal(execution(root, { workload: 'app' }).testWarning, undefined);
  assert.ok(!inspectProject(root).warnings.includes(plan.testWarning));
});

test('test hooks, command chains, expansions and real failing tests retain the inferred command', (t) => {
  const { root, put } = fixture(t);
  const test = 'node -e "console.error(\'Run tests\'); process.exit(1)"';
  const npm = 'echo "Error: no test specified" && exit 1';
  for (const scripts of [
    { test, pretest: 'node before.js' },
    { test, posttest: 'node after.js' },
    { test: npm, pretest: 'node checks.js' },
    { test: 'node suite.js && ' + npm },
    { test: 'node suite.js && ' + test },
    { test: test + ' || node fallback.js' },
    { test: test.replace('Run tests', 'Run tests $(node check.js)') },
    { test: test.replace('Run tests', 'Run tests %CHECK%') },
    { test: test.replace('Run tests', 'Release blocked') },
    { test: test.replace('Run tests', 'Tests failed') },
    { test: test.replace('Run tests', 'Tests blocked by policy') },
    { test: test.replace('process.exit', "require('./suite'); process.exit") },
    { test: 'node -e "process.exit(1)"' },
  ]) {
    put('package.json', { scripts });
    const plan = execution(root, { argv: ['node', 'bench.mjs'] });
    assert.deepEqual(plan.test, ['npm', '--silent', 'run', 'test'], scripts.test);
    assert.equal(plan.testWarning, undefined);
  }
});

test('a placeholder in one workspace cannot override a real suite or leak into another workload', (t) => {
  const { root, put } = fixture(t);
  const test = 'echo "Error: no test specified" && exit 1';
  put('package.json', { workspaces: ['apps/*'], scripts: { test } });
  put('apps/a/package.json', { scripts: { bench: 'node bench.js', test: 'node checks.js' } });
  put('apps/b/package.json', { scripts: { bench: 'node bench.js', test } });
  const plan = execution(root, { workspace: 'apps/a', script: 'bench' });
  assert.deepEqual(plan.test, ['npm', '--silent', '--workspace=./apps/a', 'run', 'test']);
  assert.equal(plan.testWarning, undefined);
  assert.match(execution(root, { workspace: 'apps/b', script: 'bench' }).testWarning, /placeholder/);
});

test('npm checks cover every named workspace in a forwarded benchmark', (t) => {
  const { root, put } = fixture(t);
  const args = ['npm', '-w', '@app/a', 'run', 'bench', '--workspace=./pkg/b', '-w', 'pkg/a'];
  const manifest = { name: 'root', workspaces: ['pkg/*'], scripts: { bench: args.join(' ') } };
  put('package.json', manifest);
  const project = (id, testName = 'test') => {
    put('pkg/' + id + '/package.json', {
      name: '@app/' + id,
      version: '1.0.0',
      scripts: { bench: 'node bench.js', [testName]: 'node check.js' },
    });
    put(
      'pkg/' + id + '/check.js',
      'console.log("checked-' + id + '");process.exitCode = ' + (id === 'b' ? 7 : 0),
    );
  };
  for (const id of ['a', 'b', 'c']) project(id);
  const tests = ['npm', '--silent', '--workspace=./pkg/a', '--workspace=./pkg/b', 'run', 'test'];
  for (const options of [{}, { script: 'bench' }, { argv: args }]) {
    assert.deepEqual(execution(root, options).test, tests);
    assert.equal(execution(root, { ...options, noInfer: true }).test, undefined);
  }
  const result = spawnSync(
    process.platform === 'win32' ? 'cmd.exe' : 'npm',
    process.platform === 'win32' ? ['/d', '/c', ...tests] : tests.slice(1),
    {
      cwd: root,
      env: { ...process.env, npm_config_offline: 'true' },
      timeout: 30000,
      windowsHide: true,
      encoding: 'utf8',
    },
  );
  assert.notEqual(result.status, 0);
  assert.match(result.stdout, /checked-a/);
  assert.match(result.stdout, /checked-b/);
  assert.doesNotMatch(result.stdout, /checked-c/);
  project('b', 'test:ci');
  assert.throws(() => execution(root, { script: 'bench' }), /different test scripts/i);
  assert.deepEqual(execution(root, { script: 'bench', test: ['node', 'all.js'] }).test, ['node', 'all.js']);
  manifest.scripts.test = 'node combined.js';
  put('package.json', manifest);
  assert.deepEqual(execution(root, { script: 'bench' }).test, ['npm', '--silent', 'run', 'test']);
});

test('raw npm run and init inherit the checks of a root benchmark wrapper', (t) => {
  const { root, put } = fixture(t);
  const scripts = {
    bench: 'node dist/bench.js',
    build: 'tsc',
    typecheck: 'tsc --noEmit',
    test: 'node test.js',
  };
  for (const id of ['a', 'b']) put('pkg/' + id + '/package.json', { name: '@app/' + id, scripts });
  for (const ids of [['a'], ['a', 'b']]) {
    const bench = 'npm run bench' + ids.map((id) => ' -w @app/' + id).join('');
    put('package.json', { name: 'root', workspaces: ['pkg/*'], scripts: { bench } });
    const flags = ids.map((id) => '--workspace=./pkg/' + id);
    const check = (name) => ['npm', '--silent', ...flags, 'run', name];
    const checks = { build: check('build'), typecheck: check('typecheck'), test: check('test') };
    for (const argv of [
      ['npm', 'run', 'bench'],
      ['NPM.CMD', 'run', 'bench', '--', '-w', '4'],
    ]) {
      const plan = execution(root, { argv });
      assert.deepEqual(plan.argv, argv);
      for (const [kind, expected] of Object.entries(checks)) assert.deepEqual(plan[kind], expected);
      assert.deepEqual({ ...parse(configText(execution(root, { argv }, true))).checks }, checks);
      assert.deepEqual(execution(root, { argv, test: ['node', 'all.js'] }).test, ['node', 'all.js']);
      const disabled = execution(root, { argv, noInfer: true });
      for (const kind of Object.keys(checks)) assert.equal(disabled[kind], undefined);
    }
  }
});

test('workspace inventories retain include, exclude, recursive and brace patterns', (t) => {
  const { root, put } = fixture(t);
  put('package.json', {
    name: 'root',
    workspaces: ['packages/*', '!packages/skip', 'apps/**', 'tools/{a,b}/pkg', '@scope/*/src'],
  });
  for (const dir of [
    'packages/one',
    'packages/skip',
    'packages/one/more',
    'other/pkg',
    'apps/nested/client',
    'apps/nested/deep/server',
    'tools/a/pkg',
    'tools/b/pkg',
    'tools/c/pkg',
    '@scope/core/src',
  ])
    put(dir + '/package.json', { name: dir });
  assert.deepEqual(
    inspectProject(root).packages.map((p) => p.dir),
    [
      '.',
      '@scope/core/src',
      'apps/nested/client',
      'apps/nested/deep/server',
      'packages/one',
      'tools/a/pkg',
      'tools/b/pkg',
    ],
  );
});

test('plain JSON commands never load the terminal views or compact formatter', (t) => {
  const { root, put } = fixture(t);
  put('package.json', { name: 'root' });
  put(
    'observe.mjs',
    [
      "import { registerHooks } from 'node:module';",
      "import { writeSync } from 'node:fs';",
      'registerHooks({ load(url, ctx, next) {',
      "  if (/\\/dist\\/(?:ui\\.js|views\\/|compact\\.js)/.test(url)) writeSync(2, 'VIEW ' + url + '\\n');",
      '  return next(url, ctx);',
      '} });',
    ].join('\n'),
  );
  const r = spawnSync(
    process.execPath,
    [
      '--import',
      pathToFileURL(join(root, 'observe.mjs')).href,
      resolve('dist/cli.js'),
      'inspect',
      '--json',
    ],
    { cwd: root, encoding: 'utf8', windowsHide: true },
  );
  assert.equal(r.status, 0, r.stderr);
  assert.equal(JSON.parse(r.stdout).project.packages[0].name, 'root');
  assert.doesNotMatch(r.stderr, /VIEW /);
});
