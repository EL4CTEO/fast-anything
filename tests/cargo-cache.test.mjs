import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { Engine } from '../dist/engine.js';

const temp = mkdtempSync(join(tmpdir(), 'fa-cargo-cache-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));

function makeSumProject(name) {
  const root = join(temp, name);
  mkdirSync(join(root, 'src', 'bin'), { recursive: true });
  writeFileSync(join(root, '.gitignore'), '/target\n');
  writeFileSync(
    join(root, 'Cargo.toml'),
    `[package]
name = "cache-verify-demo"
version = "0.1.0"
edition = "2024"
`,
  );
  const baseLib = `#[inline(never)]
pub fn slow_sum(n: u64) -> u64 {
    let mut acc = 0u64;
    for i in 0..n {
        acc = acc.wrapping_add(std::hint::black_box(i));
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sum_is_exact() {
        assert_eq!(slow_sum(100), 4950);
        assert_eq!(slow_sum(1000), 499500);
    }
}
`;
  writeFileSync(join(root, 'src', 'lib.rs'), baseLib);
  writeFileSync(
    join(root, 'src', 'bin', 'bench-sum.rs'),
    `fn main() {
    let n: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(180_000_000);
    println!("sum={}", cache_verify_demo::slow_sum(std::hint::black_box(n)));
}
`,
  );
  execFileSync('git', ['init', '-q', '-b', 'main'], { cwd: root });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: root });
  execFileSync('git', ['config', 'user.email', 'test@example.invalid'], { cwd: root });
  execFileSync('git', ['add', '.'], { cwd: root });
  execFileSync('git', ['commit', '-qm', 'init'], { cwd: root });
  return { root, baseLib };
}

test('shared cargo-cache always recompiles candidate (compile_error rejected, wrong output rejected, real speedup kept)', async () => {
  const { root, baseLib } = makeSumProject('cargo-cache-isolation');

  // Explicitly ensure cargo-cache is enabled (default behavior).
  const prevCacheEnv = process.env.FA_CARGO_CACHE;
  delete process.env.FA_CARGO_CACHE;
  try {
    const e = new Engine(root);
    const scanned = await e.execute('scan', {
      argv: ['cargo', 'run', '--release', '--bin', 'bench-sum', '--', '180000000'],
    });
    assert.ok(existsSync(join(e.vault.home, 'cargo-cache')), 'per-project cargo-cache must be populated');
    assert.ok(!existsSync(join(root, 'target')), 'source workspace must never be polluted with target/');

    const started = await e.execute('go', { session: scanned.session, mode: 'native', runs: 3 });
    const attempt = started.attempt ?? started.attempts[0];
    const stateDir = e.vault.dir(scanned.session);
    const editFile = join(stateDir, attempt.id, 'edit', 'src', 'lib.rs');

    // (a) Broken candidate (`compile_error!`) MUST be rejected even with shared cargo-cache.
    writeFileSync(editFile, 'compile_error!("broken");\n');
    const broken = await e.execute('verify', {
      session: scanned.session,
      attempt: attempt.id,
      runs: 3,
    });
    assert.equal(
      broken.attempt.result.status,
      'rejected',
      'compile_error candidate must be rejected, got: ' + JSON.stringify(broken.attempt.result),
    );
    assert.match(broken.attempt.result.reason, /build|compile|failed/i);

    // (b) Wrong-answer candidate (breaks unit test + stdout) MUST be rejected.
    writeFileSync(
      editFile,
      baseLib.replace(
        '    let mut acc = 0u64;\n    for i in 0..n {\n        acc = acc.wrapping_add(std::hint::black_box(i));\n    }\n    acc',
        '    let _ = n;\n    9999',
      ),
    );
    const wrong = await e.execute('verify', {
      session: scanned.session,
      attempt: attempt.id,
      runs: 3,
    });
    assert.equal(
      wrong.attempt.result.status,
      'rejected',
      'wrong-value candidate must be rejected, got: ' + JSON.stringify(wrong.attempt.result),
    );

    // (c) Real O(N) -> O(1) speedup with identical output & passing tests MUST be kept with real speedup.
    writeFileSync(
      editFile,
      baseLib.replace(
        '    let mut acc = 0u64;\n    for i in 0..n {\n        acc = acc.wrapping_add(std::hint::black_box(i));\n    }\n    acc',
        '    ((n as u128 * n.saturating_sub(1) as u128) / 2) as u64',
      ),
    );
    const fast = await e.execute('verify', {
      session: scanned.session,
      attempt: attempt.id,
      runs: 3,
    });
    assert.equal(
      fast.attempt.result.status,
      'keep',
      'O(1) optimization must be kept, got: ' + JSON.stringify(fast.attempt.result),
    );
    assert.ok(fast.attempt.result.timing, 'expected timing data');
    assert.ok(
      fast.attempt.result.timing.speedup > 2,
      `expected >2x speedup, got ${fast.attempt.result.timing.speedup}x`,
    );
    assert.ok(!existsSync(join(root, 'target')), 'source workspace must still remain untouched');
  } finally {
    if (prevCacheEnv !== undefined) process.env.FA_CARGO_CACHE = prevCacheEnv;
    else delete process.env.FA_CARGO_CACHE;
  }
});

test('FA_CARGO_CACHE=0 disables per-project cargo-cache directories cleanly', async () => {
  const { root } = makeSumProject('cargo-cache-disabled');
  const prevCacheEnv = process.env.FA_CARGO_CACHE;
  process.env.FA_CARGO_CACHE = '0';
  try {
    const e = new Engine(root);
    const scanned = await e.execute('scan', {
      argv: ['cargo', 'run', '--release', '--bin', 'bench-sum', '--', '20000000'],
    });
    assert.ok(scanned.session);
    assert.ok(!existsSync(join(e.vault.home, 'cargo-cache')), 'cargo-cache must stay absent when FA_CARGO_CACHE=0');
    assert.ok(
      !existsSync(join(e.vault.home, 'cargo-cache-profile')),
      'cargo-cache-profile must stay absent when FA_CARGO_CACHE=0',
    );
    assert.ok(!existsSync(join(root, 'target')), 'source workspace must remain untouched');
  } finally {
    if (prevCacheEnv !== undefined) process.env.FA_CARGO_CACHE = prevCacheEnv;
    else delete process.env.FA_CARGO_CACHE;
  }
});
