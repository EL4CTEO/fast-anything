import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { recipe } from '../dist/recipes.js';
import { integrate } from '../dist/languages.js';
import { plan } from '../dist/planner.js';
import { experiments } from '../dist/optimizer.js';

function scratch(t) {
  const root = mkdtempSync(join(tmpdir(), 'fa-auto-recipe-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
  return root;
}
const squares = `def squares(n):
    total = 0
    for i in range(n):
        total += i * i
    return total
`;
test('fallback and port require a real, complete Python squares definition with standard range', async (t) => {
  const root = scratch(t);
  const file = join(root, 'lib.py');
  for (const [text, line] of [
    [`data = r"""\n${squares}"""\ndef squares(n): return 42\n`, 2],
    ['range = lambda n: (9,)\n' + squares, 2],
    ['int = float\n' + squares, 2],
    [squares + 'def squares(n): return 42\n', 6],
    [squares + '    yield 1\n', 1],
  ]) {
    writeFileSync(file, text);
    for (const choice of [
      { kind: 'local', strategy: 'algorithm' },
      { kind: 'port', language: 'rust', tool: 'rustc', available: true },
    ]) {
      assert.equal(
        await recipe(root, { focus: { file: 'lib.py', name: 'squares', line }, choice }),
        false,
        text,
      );
      assert.equal(readFileSync(file, 'utf8'), text);
      assert.ok(!existsSync(join(root, 'native')));
    }
  }
});

test('the Python formula retains the original non-integer loop even with a shadowed sum', async (t) => {
  const root = scratch(t);
  const file = join(root, 'lib.py');
  const text = 'sum = lambda sequence: 90\n' + squares;
  writeFileSync(file, text);
  assert.ok(
    await recipe(root, {
      focus: { file: 'lib.py', name: 'squares', line: 2 },
      choice: { kind: 'local', strategy: 'algorithm' },
    }),
  );
  const edited = readFileSync(file, 'utf8');
  assert.ok(edited.endsWith(squares.slice(squares.indexOf('\n') + 1)));
  assert.match(edited, /if type\(n\) is int:/);
});

test('auto selects the Cargo binary, including a named target below the workload placeholder line', async (t) => {
  const root = scratch(t);
  const file = 'src/bin/spazio.rs',
    other = 'src/bin/other.rs';
  const code =
    '\n'.repeat(12) +
    'fn unique_count(ids: &[i32]) -> usize {let mut seen = Vec::new(); for x in ids { if !seen.contains(x) {seen.push(*x);} } seen.len()}\nfn main(){println!("{}",unique_count(&[1,2,1]));}\n';
  mkdirSync(join(root, 'src/bin'), { recursive: true });
  writeFileSync(join(root, 'Cargo.toml'), '[package]\nname="app"\nversion="0.1.0"\nedition="2021"\n');
  writeFileSync(join(root, other), code);
  writeFileSync(join(root, file), code);
  for (const args of [
    ['init', '-q', '--template='],
    ['-c', 'core.autocrlf=false', 'add', '-f', '.'],
  ])
    execFileSync('git', args, { cwd: root, windowsHide: true });
  for (const focus of [undefined, file + '::unique_count', file + '::missing']) {
    const scan = {
      level: 'workload',
      seconds: 1,
      profileArgv: ['cargo', 'run', '--bin', 'spazio', '--', '--bin', 'other'],
      issues: [],
      functions: [],
      notes: [],
      ports: false,
    };
    integrate(scan, root, undefined, focus);
    const opts = { mode: 'auto', focus };
    const trials = experiments(scan, root, opts, plan(scan, root, opts, {}));
    assert.equal(trials.length, 1);
    const [first] = trials;
    assert.equal(first.plan.focus.file, file);
    const edited = await recipe(root, { focus: first.plan.focus, choice: first.choice });
    assert.equal(edited, focus !== file + '::missing');
    assert.equal(readFileSync(join(root, file), 'utf8').includes('HashSet'), edited);
    assert.equal(readFileSync(join(root, other), 'utf8'), code);
    writeFileSync(join(root, file), code);
  }
});
