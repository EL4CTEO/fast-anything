import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { worker } from '../dist/system.js';
import { git, writeCommit } from '../dist/workspace.js';

test('an unsplit cargo run isolates CLI output overrides and keeps runtime input', async (t) => {
  if (process.platform !== 'win32') return t.skip('Windows Cargo isolation');
  if (spawnSync('cargo', ['--version'], { stdio: 'ignore', windowsHide: true }).status !== 0)
    return t.skip('Cargo is not installed');
  const dir = mkdtempSync(join(tmpdir(), 'fa unsplit cargo '));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const state = join(dir, 'home', 'session');
  const base = join(state, 'base');
  mkdirSync(join(base, 'src'), { recursive: true });
  mkdirSync(join(base, '.cargo'));
  git(base, ['init', '-q', '--template=']);
  writeFileSync(join(base, '.gitignore'), '/target/\n/Cargo.lock\n');
  writeFileSync(join(base, 'Cargo.toml'), '[package]\nname="job"\nversion="0.1.0"\nedition="2021"\n');
  writeFileSync(join(base, '.cargo/config.toml'), 'include=["runtime.toml"]\n');
  writeFileSync(join(base, '.cargo/runtime.toml'), '[env]\nFA_TEST_WHOLERUN="included"\n');
  writeFileSync(
    join(base, 'src/main.rs'),
    `fn main() {
    assert_eq!(std::env::var("FA_TEST_WHOLERUN").unwrap(), "included");
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(args, ["input", "--target-dir", "data", "--", "--config=not-cargo"]);
    println!("ok");
}
`,
  );
  git(base, ['add', '--', '.gitignore', 'Cargo.toml', '.cargo', 'src']);
  writeCommit(base, 'Cargo runtime configuration');
  // Both would escape this checkout but remain inside the disposable fixture.
  const argv = [
    'cargo',
    '--config',
    'build.build-dir="../shared-intermediate"',
    'run',
    '--offline',
    '--quiet',
    '--target-dir',
    '../shared-target',
    '--bin=job',
    'input',
    '--target-dir',
    'data',
    '--',
    '--config=not-cargo',
  ];
  const scan = await worker({ op: 'scan', state, base, argv, whole: true }, () => {});
  assert.equal(scan.buildSeconds, undefined);
  assert.match(scan.notes.join('\n'), /Timing includes Cargo/);
  assert.ok(!existsSync(join(state, 'shared-target')), 'Cargo wrote the binary outside the copy');
  assert.ok(!existsSync(join(state, 'shared-intermediate')), 'Cargo wrote intermediates outside the copy');
  assert.ok(existsSync(join(base, 'target')));
});
