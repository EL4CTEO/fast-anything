import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { compareScans } from '../dist/compare.js';
import { coach } from '../dist/coach.js';
import { diagnosis } from '../dist/diagnosis.js';
import { Engine } from '../dist/engine.js';

const cargo = spawnSync('cargo', ['-Vv'], { encoding: 'utf8', windowsHide: true });
const host = cargo.stdout?.match(/^host: (\S+)/m)?.[1];
const options = { skip: host ? false : 'Cargo is not installed' };
const suffix = process.platform === 'win32' ? '.exe' : '';
const pkg = (name) => '[package]\nname="' + name + '"\nversion="0.1.0"\nedition="2021"\n';
const main =
  'fn main() { assert_eq!(std::env::args().nth(1).as_deref(), Some("input")); println!("ok"); }\n';
const tiny = { 'Cargo.toml': pkg('tiny'), 'src/main.rs': main };

function fixture(t, files, { target, redirect } = {}) {
  const box = mkdtempSync(join(tmpdir(), 'fa cargo '));
  const root = join(box, 'source');
  const external = join(box, 'shared');
  const env = {
    FAST_ANYTHING_HOME: join(box, 'home'),
    CARGO_HOME: join(box, 'cargo'),
    CARGO_BUILD_JOBS: '1',
    CARGO_NET_OFFLINE: 'true',
    CARGO_TARGET_DIR: redirect ? external : undefined,
    FA_CARGO_TEST_INPUT: undefined,
    CARGO_BUILD_TARGET: target,
    CARGO_BUILD_BUILD_DIR: undefined,
  };
  const set = (key, value) => {
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  };
  for (const [key, value] of Object.entries(env)) {
    const before = process.env[key];
    t.after(() => set(key, before));
    set(key, value);
  }
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), text);
  }
  return { root, external };
}

function project(t, files, target) {
  const { root, external } = fixture(t, files, { target, redirect: true });
  return async (args, program, source = 'src/main.rs', config) => {
    if (config) writeFileSync(join(root, 'fast.toml'), config);
    let request = args;
    if (typeof args === 'string') request = { workload: args };
    else if (Array.isArray(args)) request = { argv: ['cargo', 'run', '--quiet', ...args, '--', 'input'] };
    const engine = new Engine(root);
    const { scan, session } = await engine.execute('scan', { ...request, whole: true });
    assert.equal(existsSync(external), false, 'Cargo wrote outside the private build');
    assert.equal(existsSync(join(root, 'target')), false);
    assert.deepEqual(scan.profileArgv, ['target/' + program + suffix, 'input']);
    assert.ok(scan.buildSeconds >= 0);
    assert.equal(scan.level, 'workload');
    assert.deepEqual(
      scan.hot.map((row) => row.symbol.file),
      [source],
    );
    assert.doesNotMatch(scan.notes.join('\n'), /Timing includes Cargo/);
    return engine.vault.load(session);
  };
}

test(
  'noInfer never rebuilds an unprofiled prebuilt executable from local Rust sources',
  options,
  async (t) => {
    const { root } = fixture(t, {
      'Cargo.toml': pkg('job'),
      'src/main.rs': 'fn main() { println!("original"); }\n',
      '.gitignore': '/target/\n',
    });
    const exe = join(dirname(root), 'original' + suffix);
    const compiled = spawnSync('rustc', ['src/main.rs', '-o', exe], {
      cwd: root,
      encoding: 'utf8',
      windowsHide: true,
    });
    assert.equal(compiled.status, 0, compiled.stderr);
    // Only the binary is present, without a PDB. The current source differs
    // from that used to produce it, so profiling a rebuild would be misleading.
    const program = 'target/release/job' + suffix;
    mkdirSync(dirname(join(root, program)), { recursive: true });
    copyFileSync(exe, join(root, program));
    writeFileSync(join(root, 'src/main.rs'), 'fn main() { println!("different"); }\n');
    const engine = new Engine(root);
    const view = await engine.execute('scan', { noInfer: true, argv: [program] });
    const { scan, session } = view;
    assert.equal(scan.level, 'workload');
    assert.equal(scan.buildSeconds, undefined);
    assert.match(scan.notes.join('\n'), /No Cargo build is known/);
    assert.equal(scan.prebuilt, true);
    assert.deepEqual(scan.hot, []);
    assert.doesNotMatch(scan.notes.join('\n'), /Choose --focus/);
    for (const result of [view, await engine.execute('status', { session })]) {
      assert.equal(coach(result).step, 'rebuild');
      assert.match(result.summary, /checks\.build/);
      assert.deepEqual(result.actions, []);
      const report = diagnosis(result, 120);
      assert.equal(report.coach.step, 'rebuild');
      assert.match(report.coach.why, /checks\.build/);
      assert.deepEqual(report.actions, []);
    }
    await assert.rejects(engine.execute('prepare', { session }), /built before the scan/);
    // An absolute path into the original checkout bypasses a private build too.
    const direct = await engine.execute('scan', {
      argv: [join(root, program)],
      whole: true,
    });
    assert.equal(direct.scan.buildSeconds, undefined);
    assert.equal(direct.scan.prebuilt, true);
    assert.equal(coach(direct).step, 'rebuild');
    assert.deepEqual(diagnosis(direct, 120).actions, []);
    await assert.rejects(engine.execute('prepare', { session: direct.session }), /built before the scan/);
  },
);

test('Cargo bench and test profiles use the release and debug folders', options, async (t) => {
  const scan = project(t, tiny);
  await scan(['--profile=bench', '--bin=tiny'], 'release/tiny');
  await scan(['--profile', 'test', '--bin', 'tiny'], 'debug/tiny');
});

for (const [source, flags, target, files] of [
  ['--target', ['--target', host], undefined, tiny],
  ['CARGO_BUILD_TARGET', [], host, tiny],
  [
    '.cargo/config.toml',
    [],
    undefined,
    { ...tiny, '.cargo/config.toml': '[build]\ntarget="' + host + '"\n' },
  ],
]) {
  test('the Cargo target triple comes from ' + source, options, async (t) => {
    const scan = project(t, files, target);
    await scan([...flags, '--bin=tiny'], host + '/debug/tiny');
  });
}

test('a nested manifest selects the same program in a direct and a named workload', options, async (t) => {
  const scan = project(t, {
    'tool/Cargo.toml': pkg('app'),
    'tool/src/bin/job.rs': main,
    'fast.toml':
      '[[workload]]\nname="job"\nrun=["cargo","run","--manifest-path=tool/Cargo.toml","--bin=job","--","input"]\n',
  });
  await scan(['--manifest-path', 'tool/Cargo.toml', '--bin', 'job'], 'debug/job', 'tool/src/bin/job.rs');
  await scan('job', 'debug/job', 'tool/src/bin/job.rs');
});

test('cargo run rejects duplicate workspace binaries until a package is selected', options, async (t) => {
  const scan = project(t, {
    'Cargo.toml': '[workspace]\nresolver="2"\nmembers=["a","b"]\n',
    'a/Cargo.toml': pkg('first'),
    'a/src/bin/job.rs': 'fn main() { panic!("wrong package"); }\n',
    'b/Cargo.toml': pkg('second'),
    'b/src/bin/job.rs': main,
  });
  await assert.rejects(
    scan(['--bin=job'], 'debug/job'),
    /at most one executable|ambiguous|multiple.*specified/i,
  );
  await assert.rejects(
    scan({ argv: ['target/debug/job' + suffix, 'input'] }, 'debug/job'),
    /(?:^|\s)-p\b|--package\b|checks\.build/i,
  );
  await scan(['-p', 'second', '--bin=job'], 'debug/job', 'b/src/bin/job.rs');
});

test('cargo run scans a unique default-run and reports both conflicting defaults', options, (t) => {
  const order = ['alpha', 'beta'];
  const workspace = (members) => '[workspace]\nresolver="2"\nmembers=' + JSON.stringify(members) + '\n';
  const { root } = fixture(t, {
    'Cargo.toml': workspace(order),
    'alpha/Cargo.toml': pkg('alpha') + 'default-run="alpha"\n',
    'alpha/src/main.rs': main,
    'beta/Cargo.toml': pkg('beta'),
    'beta/src/main.rs': main,
  });
  const cli = join(import.meta.dirname, '..', 'dist', 'cli.js');
  const scan = (status) => {
    const args = [cli, 'scan', '--whole', '--json', '--', 'cargo', 'run', '--release', '--', 'input'];
    const run = spawnSync(process.execPath, args, { cwd: root, encoding: 'utf8', windowsHide: true });
    assert.equal(run.status, status, run.stderr + run.stdout);
    return JSON.parse(run.stdout);
  };
  assert.deepEqual(scan(0).scan.profileArgv, ['target/release/alpha' + suffix, 'input']);

  writeFileSync(join(root, 'beta/Cargo.toml'), pkg('beta') + 'default-run="beta"\n');
  for (const members of [order, order.toReversed()]) {
    writeFileSync(join(root, 'Cargo.toml'), workspace(members));
    const failure = scan(1);
    assert.equal(failure.scan, undefined);
    assert.match(failure.error.message, /--bin|default-run/);
    assert.match(failure.error.message, /\balpha\b/);
    assert.match(failure.error.message, /\bbeta\b/);
  }
});

test('named Cargo scans compare the package and features for one binary', options, async (t) => {
  const features = '[features]\nred=[]\nblue=[]\n';
  const scan = project(t, {
    'Cargo.toml': '[workspace]\nresolver="2"\nmembers=["first","second"]\n',
    'first/Cargo.toml': pkg('first') + features,
    'first/src/bin/job.rs': main,
    'second/Cargo.toml': pkg('second') + features,
    'second/src/bin/job.rs': main,
  });
  const run = (name, feature) => {
    const argv = ['cargo', 'run', '-p', name, '--bin', 'job', '--features', feature, '--', 'input'];
    const config = '[[workload]]\nname="job"\nrun=' + JSON.stringify(argv) + '\n';
    return scan('job', 'debug/job', name + '/src/bin/job.rs', config);
  };
  const first = await run('first', 'red');
  const second = await run('second', 'red');
  const changed = await run('first', 'blue');
  const again = await run('first', 'red');
  assert.equal(first.scan.cargoTarget.package, 'first');
  assert.ok(first.scan.cargoTarget.buildHash);
  assert.equal(first.scan.cargoTarget.buildHash, again.scan.cargoTarget.buildHash);
  assert.notEqual(first.scan.cargoTarget.buildHash, changed.scan.cargoTarget.buildHash);
  assert.equal(compareScans(first, again).comparable, true);
  assert.throws(() => compareScans(first, second), /different Cargo targets/);
  assert.throws(() => compareScans(first, changed), /different Cargo build commands/);
});

test(
  'a custom profile with hyphens is not a target triple when building a named example',
  options,
  async (t) => {
    const program = 'release-with-debug/examples/bench';
    const scan = project(t, {
      'Cargo.toml': pkg('tiny') + '[profile.release-with-debug]\ninherits="release"\n',
      'examples/bench.rs': main,
      'fast.toml': '[[workload]]\nname="example"\nrun=["target/' + program + suffix + '","input"]\n',
    });
    await scan('example', program, 'examples/bench.rs');
  },
);

test(
  'a configured Cargo build writes the workload executable in the private target directory',
  options,
  async (t) => {
    const scan = project(t, {
      ...tiny,
      'fast.toml':
        '[checks]\nbuild=["cargo","build","--quiet","--bin=tiny"]\n[[workload]]\nname="known"\nrun=["target/debug/tiny' +
        suffix +
        '","input"]\n',
    });
    await scan('known', 'debug/tiny');
  },
);

for (const source of ['--config', '.cargo/config.toml']) {
  test('Cargo passes runtime environment variables from ' + source, options, async (t) => {
    const files = {
      'Cargo.toml': pkg('tiny'),
      'src/main.rs':
        'fn main() { assert_eq!(std::env::var("FA_CARGO_TEST_INPUT").unwrap(), "visible"); println!("ok"); }\n',
    };
    const argv = ['cargo', 'run', '--quiet', '--bin=tiny'];
    if (source === '--config') argv.push('--config', 'env.FA_CARGO_TEST_INPUT="visible"');
    else files[source] = '[env]\nFA_CARGO_TEST_INPUT="visible"\n';
    const { root } = fixture(t, files);
    const { scan } = await new Engine(root).execute('scan', { argv, whole: true });
    assert.deepEqual(scan.profileArgv, argv);
    assert.equal(scan.buildSeconds, undefined);
    assert.match(scan.notes.join('\n'), /Timing includes Cargo/);
  });
}

test('whole mode suggests the timed Cargo program even with a separate profiler', options, async (t) => {
  const scan = project(t, {
    'Cargo.toml': pkg('tiny'),
    'src/bin/actual.rs': main,
    'src/bin/probe.rs': 'fn main() { panic!("whole mode ran the profiler"); }\n',
    'fast.toml':
      '[[workload]]\nname="job"\nrun=["cargo","run","--bin=actual","--","input"]\n' +
      'profile=["cargo","run","--bin=probe"]\n',
  });
  await scan('job', 'debug/actual', 'src/bin/actual.rs');
});
