import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';

import { cargoBuild, useBuilt } from '../dist/ts/built.js';
import { execution, inspectProject } from '../dist/ts/project.js';

function tree(t, files) {
  const root = mkdtempSync(join(tmpdir(), 'built-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), text);
  }
  return root;
}
const manifest = (name, more = '') => '[package]\nname = "' + name + '"\nversion = "0.1.0"\n' + more;

test('a program in target/ brings the cargo command that builds it', (t) => {
  const root = tree(t, { 'Cargo.toml': manifest('app') });
  for (const [program, build] of [
    ['target/release/app.exe', ['cargo', 'build', '--release', '--bin', 'app']],
    ['.\\target\\debug\\app', ['cargo', 'build', '--bin', 'app']],
    ['target/release/examples/load', ['cargo', 'build', '--release', '--example', 'load']],
    ['target/dist/app', ['cargo', 'build', '--profile', 'dist', '--bin', 'app']],
    [
      'target/x86_64-pc-windows-msvc/release/app',
      ['cargo', 'build', '--target', 'x86_64-pc-windows-msvc', '--release', '--bin', 'app'],
    ],
  ])
    assert.deepEqual(
      cargoBuild(root, [program, '9']),
      [...build.slice(0, 2), '--target-dir=target', ...build.slice(2)],
      program,
    );
  for (const program of ['app', 'bin/app', 'target/app', 'target/release/deps/app-1', 'cargo'])
    assert.equal(cargoBuild(root, [program]), undefined, program);
  assert.deepEqual(execution(root, { argv: ['target/release/app'] }).build, [
    'cargo',
    'build',
    '--target-dir=target',
    '--release',
    '--bin',
    'app',
  ]);
  assert.equal(execution(root, { argv: ['target/release/app'], noInfer: true }).build, undefined);
  writeFileSync(join(root, 'fast.toml'), '[checks]\nbuild = "cargo build --release --locked"\n');
  assert.notDeepEqual(execution(root, { argv: ['target/release/app'] }).build?.at(-1), 'app');
  assert.equal(cargoBuild(tree(t, { 'main.c': '' }), ['target/release/app']), undefined);
});

test('a built program the private copy does not hold runs from the project', (t) => {
  const exe = process.platform === 'win32' ? 'out/app.exe' : 'out/app';
  const root = tree(t, { [exe]: '' });
  const base = tree(t, {});
  const selected = { argv: ['./out/app', '9'] };
  useBuilt(root, base, selected);
  assert.deepEqual(selected, { argv: [join(root, exe), '9'], prebuilt: 'out/app' });
  // The copy's own file, a build command, a name for PATH and a missing file all stay as they are.
  mkdirSync(join(base, 'out'));
  copyFileSync(join(root, exe), join(base, exe));
  const empty = tree(t, {});
  for (const [dir, given] of [
    [base, { argv: ['out/app'] }],
    [empty, { argv: ['out/app'], build: ['make'] }],
    [empty, { argv: ['app'] }],
    [empty, { argv: ['out/none'] }],
  ]) {
    const before = structuredClone(given);
    useBuilt(root, dir, given);
    assert.deepEqual(given, before);
  }
});

test('absolute executables in the project run outside the private copy', (t) => {
  const root = tree(t, { 'Cargo.toml': manifest('app') });
  const base = tree(t, {});
  const here = join(root, 'target', 'release', 'app');
  const selected = { argv: [here, '9'] };
  useBuilt(root, base, selected);
  assert.deepEqual(selected, { argv: [here, '9'], prebuilt: 'target/release/app' });
  for (const program of [
    join(base, 'target', 'release', 'app'),
    process.execPath,
    join(root, 'tools', 'cargo'),
  ]) {
    const external = { argv: [program] };
    useBuilt(root, base, external);
    assert.deepEqual(external, { argv: [program] });
  }
});

test('a configured build cannot prove edits against a native executable already in the snapshot', (t) => {
  const config =
    '[checks]\nbuild=["make"]\n[[workload]]\nname="report"\ncwd="app"\nrun=["./out/report.exe"]\n';
  const exe = 'app/out/report.exe';
  const files = { 'fast.toml': config, [exe]: Buffer.from([0x4d, 0x5a, 0, 0]) };
  const root = tree(t, files);
  const copied = tree(t, files);
  const clean = tree(t, { 'fast.toml': config });

  const named = {};
  useBuilt(root, copied, named, 'report');
  assert.deepEqual(named, { prebuilt: exe });
  const fresh = {};
  useBuilt(root, clean, fresh, 'report');
  assert.deepEqual(fresh, {});

  const absolute = { argv: [join(root, exe), '9'], build: ['make'] };
  useBuilt(root, clean, absolute);
  assert.deepEqual(absolute, { argv: [join(root, exe), '9'], build: ['make'], prebuilt: exe });
});

test('TypeScript output in the snapshot stays diagnostic-only for a named script', (t) => {
  const entry = 'dist/report.js';
  const files = {
    'package.json': JSON.stringify({ scripts: { report: 'node ' + entry } }),
    'tsconfig.json': JSON.stringify({ compilerOptions: { outDir: './dist' } }),
    'fast.toml': '[checks]\nbuild=["node", "build.mjs"]\n',
  };
  const root = tree(t, { ...files, [entry]: 'console.log(1)' });
  const copied = tree(t, { ...files, [entry]: 'console.log(1)' });
  const clean = tree(t, files);

  for (const [base, expected] of [
    [copied, entry],
    [clean, undefined],
  ]) {
    const selected = execution(root, { script: 'report' });
    useBuilt(root, base, selected);
    assert.equal(selected.prebuilt, expected);
    assert.equal(selected.script, 'report');
  }
});

test('inspect lists the programs of a Go module and picks only one named as a benchmark', (t) => {
  const main = 'package main\n\nfunc main() {}\n';
  const files = {
    'go.mod': 'module example.com/shop\n',
    'shop.go': 'package shop\n',
    'cmd/shop/main.go': main,
    'cmd/admin/main.go': main,
    'vendor/x/main.go': main,
    'testdata/x/main.go': main,
    'tools/go.mod': 'module example.com/tools\n',
    'tools/main.go': main,
  };
  const info = inspectProject(tree(t, files));
  assert.equal(info.benchmark, undefined);
  assert.match(info.warnings.join('\n'), /2 programs: go run \.\/cmd\/admin, go run \.\/cmd\/shop\. /);
  assert.deepEqual(inspectProject(tree(t, { ...files, 'cmd/shop-bench/main.go': main })).benchmark, [
    'go',
    'run',
    './cmd/shop-bench',
  ]);
});

test('a single Cargo binary is identified by its target name, even in a workspace', (t) => {
  const main = 'fn main() {}\n';
  const files = {
    'Cargo.toml': '[workspace]\nmembers = ["crates/*"]\n',
    'crates/shop/Cargo.toml': manifest('shop'),
    'crates/shop/src/bin/bench.rs': main,
    'crates/other/Cargo.toml': manifest('bench'),
    'crates/other/src/bin/server.rs': main,
  };
  const root = tree(t, files);
  const argv = ['cargo', 'run', '--release', '-p', 'shop', '--bin', 'bench'];
  assert.deepEqual(inspectProject(root).benchmark, argv);
  assert.deepEqual(execution(root, {}).argv, argv);
  const ambiguous = tree(t, { ...files, 'crates/other/examples/perf.rs': main });
  const info = inspectProject(ambiguous);
  assert.equal(info.benchmark, undefined);
  assert.match(info.warnings.join('\n'), /-p bench --bin server/);
  assert.match(info.warnings.join('\n'), /-p shop --bin bench/);
  assert.throws(() => execution(ambiguous, {}), /No command to measure/);
});

test('excluded Cargo members neither supply a benchmark nor obscure the real one', (t) => {
  const main = 'fn main() {}\n';
  const files = {
    'Cargo.toml': '[workspace]\nmembers = ["crates/*"]\nexclude = ["crates/legacy"]\n',
    'crates/legacy/Cargo.toml': manifest('legacy'),
    'crates/legacy/src/bin/bench.rs': main,
    'crates/shop/Cargo.toml': manifest('shop'),
    'crates/shop/src/main.rs': main,
  };
  const root = tree(t, files);
  const info = inspectProject(root);
  assert.equal(info.benchmark, undefined);
  assert.match(info.warnings.join('\n'), /-p shop --bin shop/);
  assert.doesNotMatch(info.warnings.join('\n'), /legacy/);
  assert.throws(() => execution(root, {}), /No command to measure/);

  const actual = tree(t, { ...files, 'crates/shop/examples/perf.rs': main });
  const argv = ['cargo', 'run', '--release', '-p', 'shop', '--example', 'perf'];
  assert.deepEqual(inspectProject(actual).benchmark, argv);
  assert.deepEqual(execution(actual, {}).argv, argv);
});

test('Cargo member globs expand nested folders only inside the project', (t) => {
  const main = 'fn main() {}\n';
  const outer = tree(t, {
    'inside/Cargo.toml': '[workspace]\nmembers = ["../outside/*", "groups/*/crates/*"]\n',
    'outside/other/Cargo.toml': manifest('other'),
    'outside/other/src/bin/bench.rs': main,
    'inside/groups/a/crates/app/Cargo.toml': manifest('app'),
    'inside/groups/a/crates/app/src/bin/bench.rs': main,
  });
  const argv = ['cargo', 'run', '--release', '-p', 'app', '--bin', 'bench'];
  assert.deepEqual(inspectProject(join(outer, 'inside')).benchmark, argv);
});

test('inspect lists the programs and examples of a Cargo workspace', (t) => {
  const main = 'fn main() {}\n';
  const files = {
    'Cargo.toml': '[workspace]\nmembers = ["crates/*"]\n',
    'crates/shop/Cargo.toml': manifest('shop'),
    'crates/shop/src/main.rs': main,
    'crates/shop/src/bin/admin.rs': main,
    'crates/geom/Cargo.toml': manifest('geom'),
    'crates/geom/src/lib.rs': '',
    'target/release/x/Cargo.toml': manifest('x'),
  };
  const info = inspectProject(tree(t, files));
  assert.equal(info.benchmark, undefined);
  assert.match(
    info.warnings.join('\n'),
    /cargo run --release -p shop --bin admin, cargo run --release -p shop --bin shop\. /,
  );
  assert.deepEqual(inspectProject(tree(t, { ...files, 'crates/geom/examples/bench.rs': main })).benchmark, [
    'cargo',
    'run',
    '--release',
    '-p',
    'geom',
    '--example',
    'bench',
  ]);
});

test('Cargo renames consume each source path and retain unrelated modern targets', (t) => {
  const declarations =
    '[[bin]]\nname="serve"\npath="./src/bin/bench.rs"\n' +
    '[[example]]\nname="demo"\npath="examples/workload/main.rs"\n';
  const files = {
    'src/main.rs': '',
    'src/bin/bench.rs': '',
    'examples/workload/main.rs': '',
    'examples/other.rs': '',
  };
  const inspect = (extra) =>
    inspectProject(
      tree(t, {
        ...files,
        'Cargo.toml': manifest('perf', extra + declarations),
      }),
    );
  const run = ['cargo', 'run', '--release', '--bin', 'perf'];
  assert.deepEqual(inspect('edition="2021"\n').benchmark, run);
  assert.deepEqual(inspect('autobins=true\n').benchmark, run);
  for (const extra of ['', 'edition="2015"\n', 'edition="2021"\nautobins=false\nautoexamples=false\n']) {
    const info = inspect(extra);
    assert.equal(info.benchmark, undefined);
    assert.match(info.warnings.join('\n'), /2 programs: .*--bin serve, .*--example demo\./);
  }
  const inherited = tree(t, {
    'Cargo.toml': '[workspace]\nmembers=["app"]\n[workspace.package]\nedition="2021"\n',
    'app/Cargo.toml': manifest('perf', 'edition.workspace=true\n' + declarations),
    ...Object.fromEntries(Object.entries(files).map(([file, value]) => ['app/' + file, value])),
  });
  assert.deepEqual(inspectProject(inherited).benchmark, [
    'cargo',
    'run',
    '--release',
    '-p',
    'perf',
    '--bin',
    'perf',
  ]);
});

test('Cargo selects the root package even when another package is the default member', (t) => {
  const root = tree(t, {
    'Cargo.toml': manifest('root', '[workspace]\nmembers=["app"]\ndefault-members=["app"]\n'),
    'src/bin/bench.rs': '',
    'app/Cargo.toml': manifest('app'),
    'app/src/main.rs': '',
  });
  assert.deepEqual(execution(root, {}).argv, ['cargo', 'run', '--release', '-p', 'root', '--bin', 'bench']);
});

test('literal Cargo members override tree exclusions and the ordinary folder filter', (t) => {
  for (const member of ['vendor/tool', 'testdata/tool', '.tools/app']) {
    const root = tree(t, {
      'Cargo.toml':
        '[workspace]\nmembers=["' +
        member +
        '","groups/*/app"]\nexclude=["' +
        member.split('/')[0] +
        '","groups/old"]\n',
      [member + '/Cargo.toml']: manifest('tool'),
      [member + '/src/bin/bench.rs']: '',
      'groups/old/app/Cargo.toml': manifest('old'),
      'groups/old/app/src/bin/workload.rs': '',
      'groups/new/app/Cargo.toml': manifest('new'),
      'groups/new/app/src/main.rs': '',
    });
    assert.deepEqual(inspectProject(root).benchmark, [
      'cargo',
      'run',
      '--release',
      '-p',
      'tool',
      '--bin',
      'bench',
    ]);
  }
});
