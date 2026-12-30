import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { integrate } from '../dist/languages.js';

const manifest = (name) => '[package]\nname = "' + name + '"\nversion = "0.1.0"\nedition = "2021"\n';
const main = 'fn main() {}\n';
const other = 'fn main() { for i in 0..10 { for j in 0..10 {} } }\n';

function project(t, files) {
  const root = mkdtempSync(join(tmpdir(), 'cargo focus '));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), text);
  }
  for (const args of [
    ['init', '-q', '--template='],
    ['-c', 'core.autocrlf=false', 'add', '-f', '.'],
  ])
    execFileSync('git', args, { cwd: root, windowsHide: true });
  return (profileArgv, focus, functions = [], cargoTarget) => {
    const scan = {
      level: 'workload',
      seconds: 1,
      notes: [],
      profileArgv,
      functions,
      issues: [],
      cargoTarget,
    };
    integrate(scan, root, undefined, focus);
    return scan;
  };
}

function untimed(scan, file) {
  assert.equal(scan.level, 'workload');
  assert.deepEqual(
    scan.hot.map((row) => row.symbol),
    [{ file, line: 1, name: '[workload]' }],
  );
  assert.equal(scan.hot[0].share, 0);
  assert.equal(scan.hot[0].self, 0);
  assert.equal(scan.hot[0].calls, null);
  assert.deepEqual(scan.issues, []);
}

test('the Cargo program selects its source even when another binary has more loops', (t) => {
  const scan = project(t, {
    'Cargo.toml': manifest('strumenti'),
    'src/bin/disinstalla.rs': other,
    'src/bin/spazio.rs': main,
    'src/main.rs': main,
    'src/lib.rs': other,
  });
  const argv = ['target/release/spazio.exe', '--bench', 'C:\\Program Files'];
  const built = scan(argv);
  untimed(built, 'src/bin/spazio.rs');
  assert.match(built.notes.join(' '), /Cargo.*entry point.*No function was timed/);
  untimed(
    scan(['cargo', 'run', '--release', '--quiet', '--bin', 'spazio', '--', '--bin', 'disinstalla']),
    'src/bin/spazio.rs',
  );
  untimed(scan(['target/debug/strumenti']), 'src/main.rs');
  untimed(scan(argv, './src/lib.rs::work'), 'src/lib.rs');
  const profile = scan(argv, undefined, [{ file: 'src/lib.rs', line: 2, self: 0.3, name: 'work' }]);
  assert.equal(profile.level, 'profile');
  assert.equal(profile.hot[0].symbol.name, 'work');
  assert.equal(profile.hot[0].share, 0.3);
});

test('Cargo examples and binaries have distinct namespaces, including nested and declared paths', (t) => {
  const scan = project(t, {
    'Cargo.toml':
      manifest('app') +
      '[[bin]]\nname="worker"\npath="./tools/start.rs"\n[[example]]\nname="worker"\npath="tools/sample.rs"\n',
    'tools/start.rs': main,
    'tools/sample.rs': main,
    'src/bin/load/main.rs': main,
    'examples/load/main.rs': main,
    'examples/flat.rs': main,
    ...Object.fromEntries(Array.from({ length: 42 }, (_, i) => ['src/mod' + i + '.rs', other])),
  });
  untimed(scan(['.\\target\\debug\\load.exe']), 'src/bin/load/main.rs');
  untimed(scan(['target/x86_64-pc-windows-msvc/release/examples/load.exe']), 'examples/load/main.rs');
  untimed(scan(['cargo', 'run', '--example=flat']), 'examples/flat.rs');
  untimed(scan(['target/release/worker']), 'tools/start.rs');
  untimed(scan(['target/release/examples/worker']), 'tools/sample.rs');
  untimed(scan(['target/release-with-debug/examples/worker']), 'tools/sample.rs');
});

test('a package disambiguates workspace binaries, a bare artifact does not', (t) => {
  const scan = project(t, {
    'Cargo.toml': '[workspace]\nmembers=["crates/*"]\n[workspace.package]\nversion="1.2.3"\n',
    'crates/a/Cargo.toml': '[package]\nname="app-one"\nversion.workspace=true\n',
    'crates/b/Cargo.toml': manifest('app-two'),
    'crates/a/src/bin/run.rs': other,
    'crates/b/src/bin/run.rs': main,
    'crates/b/src/bin/solo.rs': main,
  });
  untimed(scan(['cargo', 'run', '-p', 'app-two', '--bin=run']), 'crates/b/src/bin/run.rs');
  untimed(
    scan(['cargo', 'run', '-papp-two', '--bin=run', 'file', '--bin=solo']),
    'crates/b/src/bin/run.rs',
  );
  untimed(scan(['target/debug/run'], undefined, [], { package: 'app-two' }), 'crates/b/src/bin/run.rs');
  untimed(
    scan(['target/debug/run'], undefined, [], { package: 'app-one@1.2.3' }),
    'crates/a/src/bin/run.rs',
  );
  untimed(scan(['cargo', 'run', '-p', 'app-two@0.1.0', '--bin=run']), 'crates/b/src/bin/run.rs');
  assert.deepEqual(scan(['cargo', 'run', '-p', 'app-two@0.2.0', '--bin=run']).hot, []);
  untimed(scan(['target/release/solo']), 'crates/b/src/bin/solo.rs');
  const unresolved = scan(['target/release/run']);
  assert.deepEqual(unresolved.hot, []);
  assert.match(unresolved.notes.join(' '), /--focus/);
});

test('an unresolved or protected Cargo target never falls back to unrelated loops', (t) => {
  const scan = project(t, {
    'Cargo.toml':
      manifest('app') +
      'autobins=false\nautoexamples=false\n[[bin]]\nname="hidden"\npath="tests/hidden.rs"\n',
    'src/bin/off.rs': main,
    'examples/off.rs': main,
    'tests/hidden.rs': main,
    'src/lib.rs': other,
  });
  for (const name of ['off', 'examples/off', 'hidden', 'missing'])
    assert.deepEqual(scan(['target/release/' + name]).hot, [], name);
  assert.deepEqual(scan(['node', 'run.js', '--bin', 'off']).hot, scan(['node', 'run.js']).hot);
});

test('a command left whole can select a manifest and pass target-like arguments to the program', (t) => {
  const scan = project(t, {
    'tool/Cargo.toml': manifest('tool') + 'default-run = "app"\n',
    'tool/src/bin/app.rs': main,
    'tool/src/bin/other.rs': other,
    'tool/examples/other.rs': other,
    'small/Cargo.toml': manifest('small'),
    'small/src/bin/only.rs': main,
  });
  untimed(
    scan(['cargo', 'run', '--manifest-path=tool/Cargo.toml', '--', '--example', 'other']),
    'tool/src/bin/app.rs',
  );
  untimed(scan(['cargo', 'run', '--manifest-path', 'small/Cargo.toml']), 'small/src/bin/only.rs');
  untimed(
    scan(['cargo', 'run', '--manifest-path', 'tool/Cargo.toml', 'input', '--example', 'other']),
    'tool/src/bin/app.rs',
  );
  untimed(
    scan(['target/debug/only'], undefined, [], { manifest: 'small/Cargo.toml' }),
    'small/src/bin/only.rs',
  );
  assert.deepEqual(scan(['target/debug/only'], undefined, [], { manifest: '../Cargo.toml' }).hot, []);
  assert.deepEqual(scan([join(tmpdir(), 'target', 'debug', 'only')]).hot, []);
});

test('conflicting paths and invalid manifests cannot select a Rust source', (t) => {
  const scan = project(t, {
    'Cargo.toml': manifest('app'),
    'src/bin/one.rs': main,
    'src/bin/one/main.rs': other,
    'bad/Cargo.toml': '[package',
    'bad/src/bin/one.rs': main,
  });
  assert.deepEqual(scan(['target/debug/one']).hot, []);
  assert.deepEqual(scan(['cargo', 'run', '--manifest-path', 'bad/Cargo.toml', '--bin', 'one']).hot, []);
});

test('a short manifest option cannot select the same-named binary in another package', (t) => {
  const scan = project(t, {
    'Cargo.toml': manifest('parent'),
    'src/bin/job.rs': other,
    'child/Cargo.toml': manifest('child'),
    'child/src/bin/job.rs': main,
  });
  for (const flags of [['-m', 'child/Cargo.toml'], ['-mchild/Cargo.toml'], ['-m=child/Cargo.toml']])
    untimed(scan(['cargo', 'run', ...flags, '--bin=job']), 'child/src/bin/job.rs');
  untimed(
    scan(['target/debug/job'], undefined, [], { manifest: 'child/Cargo.toml', package: 'child@0.1.0' }),
    'child/src/bin/job.rs',
  );
  assert.deepEqual(scan(['cargo', 'run', '-mchild/Cargo.toml', '-p', 'parent@0.1.0', '--bin=job']).hot, []);
  assert.deepEqual(scan(['cargo', 'run', '-munknown/Cargo.toml', '--bin=job']).hot, []);
});

test('Cargo focus follows literal exclusions, explicit members and renamed source paths', (t) => {
  const scan = project(t, {
    'Cargo.toml':
      '[workspace]\nmembers=["groups/*/app","tools/app"]\nexclude=["groups/old","groups/new/*","tools"]\n',
    'groups/old/app/Cargo.toml': manifest('old'),
    'groups/old/app/src/bin/bench.rs': other,
    'groups/new/app/Cargo.toml': manifest('new'),
    'groups/new/app/src/bin/bench.rs': main,
    'tools/app/Cargo.toml': manifest('tools') + '[[bin]]\nname="serve"\npath="./src/bin/bench.rs"\n',
    'tools/app/src/bin/bench.rs': main,
  });
  untimed(scan(['cargo', 'run', '--bin', 'bench']), 'groups/new/app/src/bin/bench.rs');
  untimed(scan(['cargo', 'run', '-p', 'tools', '--bin', 'serve']), 'tools/app/src/bin/bench.rs');
  assert.deepEqual(scan(['cargo', 'run', '-p', 'tools', '--bin', 'bench']).hot, []);
});
