import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const msvc =
  process.platform === 'win32' &&
  /-msvc/.test(spawnSync('rustc', ['-vV'], { encoding: 'utf8' }).stdout ?? '');

const source = `
#[inline(never)]
fn close_pairs(rows: &[u64], xs: &[u64]) -> u64 {
    let mut found = 0;
    for a in rows { for b in xs { if std::hint::black_box(a ^ b) == 7 { found += 1; } } }
    found
}
#[inline(never)]
fn smooth(xs: &[u64], mut sum: u64) -> u64 {
    for x in xs { for k in 0..30_000u64 { sum = std::hint::black_box(sum.wrapping_mul(31) ^ x ^ k); } }
    sum
}
fn main() {
    let n: u64 = std::env::args().nth(1).unwrap().parse().unwrap();
    let xs: Vec<u64> = (0..n).collect();
    // Spread both functions across the run. Loading symbols can otherwise hide much
    // of the first function at small sizes, making a quadratic loop look even steeper.
    let (mut pairs, mut sum) = (0, 0);
    for rows in xs.chunks(xs.len().div_ceil(32)) {
        pairs += close_pairs(rows, &xs);
        sum = smooth(rows, sum);
    }
    println!("{} {}", pairs, sum);
}
`;

test(
  'a program that is already built is read through its symbol file, by scan and by scale',
  { skip: msvc ? false : 'Requires Windows and the MSVC Rust toolchain' },
  (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa-built-'));
    t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
    const root = join(box, 'project');
    mkdirSync(join(root, 'bin'), { recursive: true });
    writeFileSync(join(root, 'main.rs'), source);
    const built = spawnSync('rustc', ['-O', '-g', '-o', 'bin/app.exe', 'main.rs'], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.equal(built.status, 0, built.stderr);
    const run = (...args) => {
      const result = spawnSync(process.execPath, [cli, ...args], {
        cwd: root,
        encoding: 'utf8',
        windowsHide: true,
        env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') },
      });
      assert.equal(result.status, 0, result.stderr + result.stdout);
      return JSON.parse(result.stdout);
    };

    const { scan } = run('scan', '--json', '--', './bin/app.exe', '16000');
    const share = (name) => scan.hot.find((h) => h.symbol.name.endsWith(name))?.share ?? 0;
    assert.equal(scan.level, 'profile', scan.notes.join('\n'));
    assert.equal(scan.hot[0].symbol.file, 'main.rs');
    assert.ok(share('smooth') + share('close_pairs') > 0.8, JSON.stringify(scan.hot));
    assert.ok(scan.interval > 0 && scan.interval < 0.02, String(scan.interval));
    assert.ok(scan.notes.some((note) => /built before the scan/.test(note)));
    assert.equal(scan.callReplay, undefined);
    // Almost all of a run that only computes is the project's own work, on this thread or another.
    const own = scan.account.find((part) => part.kind === 'project');
    assert.ok(own?.share > 0.8, JSON.stringify(scan.account));
    // Who calls whom and the stacks are read from the same samples.
    const { context } = run('context', '--json', '--focus', 'main.rs::smooth');
    assert.deepEqual(
      context.facts.callers.map((c) => c.symbol.name),
      ['main'],
    );
    assert.ok(context.facts.callers[0].seconds > 0);
    const { profile } = run('report', '--json', '--profile', 'folded');
    assert.match(readFileSync(profile.path, 'utf8'), /main;(?:main::)?smooth \d+/);

    // A folder and variables of its own do not get in the way.
    writeFileSync(
      join(root, 'fast.toml'),
      '[[workload]]\nname = "inside"\ncwd = "bin"\nenv = { SIZE = "9" }\nrun = ["./app.exe", "16000"]\n',
    );
    const inside = run('scan', '--workload', 'inside', '--json').scan;
    assert.equal(inside.level, 'profile', inside.notes.join('\n'));
    assert.equal(inside.hot[0].symbol.file, 'main.rs');

    const { scale } = run(
      'scale',
      '--json',
      '--sizes',
      '8000,12000,16000,24000,32000,64000',
      '--',
      './bin/app.exe',
      '{n}',
    );
    const growth = (name) => scale.functions.find((f) => f.id.endsWith(name));
    // The exact exponent moves with the load of the machine. Which of the two grows faster does not.
    const [steep, flat] = [growth('close_pairs'), growth('smooth')];
    assert.ok(steep.exponent > 1.5 && flat.exponent < 1.5, JSON.stringify(scale.functions));
    assert.equal(steep.headline, 'faster', JSON.stringify(scale));
  },
);
