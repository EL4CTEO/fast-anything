import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { Engine } from '../dist/engine.js';
import { inspectProject, execution } from '../dist/ts/project.js';
import { coverage } from '../dist/languages.js';
import { render } from '../dist/ui.js';

const temp = mkdtempSync(join(tmpdir(), 'fa-rust-cargo-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));

function makeCargoProject(name, { stripped = true } = {}) {
  const root = join(temp, name);
  mkdirSync(join(root, 'src', 'bin'), { recursive: true });
  writeFileSync(join(root, '.gitignore'), '/target\n');
  writeFileSync(
    join(root, 'Cargo.toml'),
    `[package]
name = "demo-crate"
version = "0.1.0"
edition = "2024"

${stripped ? '[profile.release]\nstrip = true\nlto = "thin"\ncodegen-units = 1\n' : ''}`,
  );
  writeFileSync(
    join(root, 'src', 'lib.rs'),
    `#[inline(never)]
pub fn slow_kernel(n: u64) -> u64 {
    let mut acc = std::hint::black_box(1u64);
    for i in 0..n {
        acc = acc.wrapping_add(i.wrapping_mul(2654435761) ^ (acc >> 7));
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kernel_is_deterministic() {
        assert_eq!(slow_kernel(100), slow_kernel(100));
    }
}
`,
  );
  writeFileSync(
    join(root, 'src', 'main.rs'),
    `fn main() {
    println!("{}", demo_crate::slow_kernel(10));
}
`,
  );
  writeFileSync(
    join(root, 'src', 'bin', 'bench-work.rs'),
    `fn main() {
    let rounds: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(18);
    let mut total = 0u64;
    for _ in 0..rounds {
        total = total.wrapping_add(demo_crate::slow_kernel(std::hint::black_box(15_000_000)));
    }
    println!("total={total}");
}
`,
  );
  execFileSync('git', ['init', '-q', '-b', 'main'], { cwd: root });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: root });
  execFileSync('git', ['config', 'user.email', 'test@example.invalid'], { cwd: root });
  execFileSync('git', ['add', '.'], { cwd: root });
  execFileSync('git', ['commit', '-qm', 'init'], { cwd: root });
  return root;
}

test('doctor and coverage metadata advertise native Rust profiling', async () => {
  assert.ok(coverage.profile.includes('rust'));
  const root = join(temp, 'meta-check');
  mkdirSync(root, { recursive: true });
  const e = new Engine(root);
  const doc = await e.execute('doctor');
  assert.match(doc.message, /Profile\s+[^\n]*Rust/);
  assert.ok(doc.support.profile.includes('rust'));
});

test('inspect and execution auto-detect Cargo.toml, binaries, tests, and split cargo run', async () => {
  const root = makeCargoProject('cargo-inspect');
  const info = inspectProject(root);
  assert.ok(info.cargo);
  assert.equal(info.cargo.packages.length, 1);
  assert.equal(info.cargo.packages[0].name, 'demo-crate');
  assert.deepEqual(info.cargo.packages[0].benchmarks, ['bench-work']);
  assert.ok(info.cargo.packages[0].bins.includes('demo-crate'));
  assert.deepEqual(info.cargo.test, ['cargo', 'test']);
  assert.deepEqual(info.cargo.suggestion.build, ['cargo', 'build', '--release', '--bin', 'bench-work']);

  const exe = execution(root, {
    argv: ['cargo', 'run', '--quiet', '--release', '--bin', 'bench-work', '--', '20'],
  });
  assert.deepEqual(exe.build, ['cargo', 'build', '--quiet', '--release', '--bin', 'bench-work']);
  assert.deepEqual(exe.argv, [
    './target/release/bench-work' + (process.platform === 'win32' ? '.exe' : ''),
    '20',
  ]);
  assert.deepEqual(exe.test, ['cargo', 'test']);

  const e = new Engine(root);
  const view = await e.execute('inspect');
  assert.equal(view.outcome, 'ready');
  assert.ok(view.actions.length >= 1);
  assert.ok(view.actions[0].argv.includes('bench-work'));
});

test('Cargo scan profiles stripped release Rust symbols, infers checks, and verifies edits cleanly', async () => {
  const root = makeCargoProject('cargo-e2e', { stripped: true });
  const e = new Engine(root);

  // Scan via `cargo run`: build is split from timing, tests inferred, and Rust profiler collects real symbols.
  const scanned = await e.execute('scan', {
    argv: ['cargo', 'run', '--release', '--bin', 'bench-work', '--', '25'],
  });
  assert.equal(scanned.execution.build[0], 'cargo');
  assert.equal(scanned.execution.build[1], 'build');
  assert.deepEqual(scanned.execution.test, ['cargo', 'test']);
  assert.ok(!existsSync(join(root, 'target')), 'source workspace must never be polluted with target/');

  if (process.platform === 'darwin') {
    assert.equal(scanned.scan.level, 'profile');
    assert.ok(scanned.scan.symbols >= 1, 'expected sampled Rust symbols');
    assert.ok(
      scanned.scan.hot.some((h) => h.symbol.file === 'src/lib.rs' && h.symbol.name.includes('slow_kernel')),
      'expected slow_kernel in src/lib.rs, got: ' + JSON.stringify(scanned.scan.hot.slice(0, 5)),
    );
  }

  // Context sees inferred cargo test check (no "No project test command is configured" warning).
  const ctx = await e.execute('context', { session: scanned.session });
  assert.ok(ctx.context.checks.includes('test'));
  assert.ok(!ctx.context.constraints.some((c) => /No project test command/i.test(c)));

  // Prepare an attempt and apply an optimization inside the isolated attempt workspace only.
  const started = await e.execute('go', { session: scanned.session, mode: 'native', runs: 3 });
  const stateDir = e.vault.dir(scanned.session);
  const attempt = started.attempt ?? started.attempts[0];
  const editFile = join(stateDir, attempt.id, 'edit', 'src', 'lib.rs');
  const origLib = readFileSync(editFile, 'utf8');
  writeFileSync(
    editFile,
    origLib.replace(
      'for i in 0..n {\n        acc = acc.wrapping_add(i.wrapping_mul(2654435761) ^ (acc >> 7));\n    }',
      'let mut i = 0u64;\n    while i + 4 <= n {\n        acc = acc.wrapping_add(i.wrapping_mul(2654435761) ^ (acc >> 7));\n        acc = acc.wrapping_add((i + 1).wrapping_mul(2654435761) ^ (acc >> 7));\n        acc = acc.wrapping_add((i + 2).wrapping_mul(2654435761) ^ (acc >> 7));\n        acc = acc.wrapping_add((i + 3).wrapping_mul(2654435761) ^ (acc >> 7));\n        i += 4;\n    }\n    while i < n {\n        acc = acc.wrapping_add(i.wrapping_mul(2654435761) ^ (acc >> 7));\n        i += 1;\n    }',
    ),
  );

  const verified = await e.execute('verify', {
    session: scanned.session,
    attempt: attempt.id,
    runs: 3,
  });
  assert.ok(verified.attempt.result);
  assert.ok(verified.attempt.result.timing, verified.attempt.result.reason);
  assert.ok(!existsSync(join(root, 'target')), 'source workspace must still remain untouched');
});

test('benches/*.rs are separated from runnable bins and workspace commands include -p <pkg>', async () => {
  // 1. Crate with only `benches/perf.rs` (no bins) must never recommend `--bin perf`.
  const benchOnly = join(temp, 'cargo-bench-only');
  mkdirSync(join(benchOnly, 'src'), { recursive: true });
  mkdirSync(join(benchOnly, 'benches'), { recursive: true });
  writeFileSync(join(benchOnly, 'Cargo.toml'), '[package]\nname = "lib-bench"\nversion = "0.1.0"\n');
  writeFileSync(join(benchOnly, 'src', 'lib.rs'), 'pub fn f() -> u64 { 1 }\n');
  writeFileSync(join(benchOnly, 'benches', 'perf.rs'), 'fn main() {}\n');

  const infoOnly = inspectProject(benchOnly);
  assert.deepEqual(infoOnly.cargo.packages[0].bins, []);
  assert.deepEqual(infoOnly.cargo.packages[0].benchmarks, []);
  assert.deepEqual(infoOnly.cargo.packages[0].benches, ['perf']);
  assert.equal(infoOnly.cargo.suggestion, undefined);

  const eOnly = new Engine(benchOnly);
  const viewOnly = await eOnly.execute('inspect');
  for (const a of viewOnly.actions ?? []) {
    assert.ok(!a.argv.includes('--bin'), `must not emit --bin for benches/*.rs: ${a.argv.join(' ')}`);
  }
  assert.ok(viewOnly.actions.some((a) => a.argv.includes('--bench') && a.argv.includes('perf')));
  const rendered = render(viewOnly);
  assert.match(rendered, /cargo bench --bench perf/);

  // 2. Multi-crate workspace includes `-p <pkg>` in suggestion and actions.
  const ws = join(temp, 'cargo-ws-pflag');
  mkdirSync(join(ws, 'crates', 'worker', 'src', 'bin'), { recursive: true });
  mkdirSync(join(ws, 'crates', 'worker', 'benches'), { recursive: true });
  writeFileSync(join(ws, 'Cargo.toml'), '[workspace]\nmembers = ["crates/*"]\n');
  writeFileSync(
    join(ws, 'crates', 'worker', 'Cargo.toml'),
    '[package]\nname = "ws-worker"\nversion = "0.1.0"\n',
  );
  writeFileSync(join(ws, 'crates', 'worker', 'src', 'bin', 'bench-run.rs'), 'fn main() {}\n');
  writeFileSync(join(ws, 'crates', 'worker', 'benches', 'micro.rs'), 'fn main() {}\n');

  const wsInfo = inspectProject(ws);
  assert.equal(wsInfo.cargo.workspace, true);
  assert.deepEqual(wsInfo.cargo.suggestion.build, [
    'cargo',
    'build',
    '--release',
    '-p',
    'ws-worker',
    '--bin',
    'bench-run',
  ]);
  const eWs = new Engine(ws);
  const viewWs = await eWs.execute('inspect');
  assert.ok(viewWs.actions[0].argv.includes('-p'));
  assert.ok(viewWs.actions[0].argv.includes('ws-worker'));
});

test('splitCargoRun handles --manifest-path and bare --timings cleanly', () => {
  const mono = join(temp, 'cargo-manifest-path');
  mkdirSync(join(mono, 'sub', 'src', 'bin'), { recursive: true });
  writeFileSync(join(mono, 'sub', 'Cargo.toml'), '[package]\nname = "sub-pkg"\nversion = "0.1.0"\n');
  writeFileSync(join(mono, 'sub', 'src', 'main.rs'), 'fn main() {}\n');
  writeFileSync(join(mono, 'sub', 'src', 'bin', 'worker.rs'), 'fn main() {}\n');

  const exeSub = execution(mono, {
    argv: [
      'cargo',
      'run',
      '--release',
      '--manifest-path',
      'sub/Cargo.toml',
      '--timings',
      '--bin',
      'worker',
      '--',
      '--n',
      '5',
    ],
  });
  assert.deepEqual(exeSub.build, [
    'cargo',
    'build',
    '--release',
    '--manifest-path',
    'sub/Cargo.toml',
    '--timings',
    '--bin',
    'worker',
  ]);
  assert.deepEqual(exeSub.argv, [
    './sub/target/release/worker' + (process.platform === 'win32' ? '.exe' : ''),
    '--n',
    '5',
  ]);

  // Manifest path escaping root must NOT be split into an invalid `./target/...` path.
  const escaped = execution(mono, {
    argv: ['cargo', 'run', '--release', '--manifest-path', '../outside/Cargo.toml', '--bin', 'worker'],
  });
  assert.equal(escaped.build, undefined);
  assert.equal(escaped.argv[0], 'cargo');
});
