import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { componentEntry } from '../dist/calls/components/runtime.js';
import { compare, suite, verifyBaseline } from '../dist/calls/evidence.js';
import { Engine } from '../dist/engine.js';

test('component replay keeps bigint distinct from strings in results and changed arguments', (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fast component types '));
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  const input = join(box, 'input.jsonl');
  const output = join(box, 'output.jsonl');
  const script = join(box, 'run.mjs');
  const cases = [null, '42', '\u000042', '\u0000\u000042', 42, false, '-42', '\u0000-42', 42.75].map(
    (id) => [{ id }],
  );
  writeFileSync(input, cases.map((args) => JSON.stringify(args)).join('\n') + '\n');
  function run(mode) {
    const probe = componentEntry('report', ['row'], ['json'], false, false, mode);
    writeFileSync(
      script,
      'function report(row) {' +
        probe +
        'row.id = row.id === null ? 42n : row.id === false ? -42n : row.id; return [row.id]; }\n' +
        'for (const args of ' +
        JSON.stringify(cases) +
        ') report(...args);',
    );
    writeFileSync(output, '');
    execFileSync(process.execPath, [script], {
      cwd: box,
      env: { ...process.env, FAST_ANYTHING_INPUT: input, FAST_ANYTHING_OUTPUT: output },
      windowsHide: true,
    });
    return readFileSync(output, 'utf8')
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
  }
  const records = run('record');
  const answers = run('replay');
  assert.deepEqual(
    records.map((row) => row.args),
    cases,
  );
  assert.deepEqual(
    records.map(({ value, after }) => ({ value, after })),
    answers,
  );
  assert.equal(answers.length, cases.length);
  for (const [i, j] of [
    [0, 1],
    [0, 2],
    [0, 3],
    [0, 4],
    [5, 6],
    [5, 7],
  ]) {
    const bigint = answers[i];
    const other = answers[j];
    assert.throws(() => compare([bigint], [other]), /return value/);
    assert.throws(() => compare([bigint], [{ ...bigint, after: other.after }]), /argument mutation/);
  }
  assert.equal(new Set(answers.map((a) => a.value[0])).size, cases.length);
  assert.deepEqual(answers[1].value, ['42']);
  assert.deepEqual(answers[8].value, [42.75]);
  const inputs = suite({ parameters: ['json'] }, records, false);
  verifyBaseline(records, inputs, answers);
  // An older capture encoded a bigint just like a decimal string.
  const old = { ...records[0], value: ['42'], after: [{ id: '42' }] };
  assert.throws(() => verifyBaseline([old], inputs, answers), /Baseline replay disagrees/);
});

test('Node replay checks BigInt and object identity in Map keys even when stdout agrees', async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fast replay types '));
  const root = join(box, 'project');
  const previous = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'state');
  t.after(() => {
    if (previous === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = previous;
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  mkdirSync(root);
  const source = `export function report(n) {
    let sum = 0;
    for (let i = 0; i < n; ++i) sum = (sum + i) >>> 0;
    const a = { id: 1 }, b = { id: 2 };
    return [BigInt(sum), a, b, new Map([[a, 'first'], [b, 'second']])];
  }`;
  writeFileSync(join(root, 'report.mjs'), source);
  writeFileSync(
    join(root, 'main.mjs'),
    `import { report } from './report.mjs';
    for (let i = 0; i < 12; ++i) console.log(String(report(3000000 + i)[0]));`,
  );
  const engine = new Engine(root);
  const { session } = await engine.execute('scan', { argv: ['node', 'main.mjs'] });
  const { workspace, attempt } = await engine.execute('prepare', {
    session,
    focus: 'report.mjs::report',
    mode: 'native',
    strategy: 'algorithm',
  });
  for (const change of [
    source.replace('BigInt(sum)', 'sum'),
    source.replace("[a, 'first'], [b, 'second']", "[b, 'first'], [a, 'second']"),
  ]) {
    writeFileSync(join(workspace, 'report.mjs'), change);
    const view = await engine.execute('verify', { session, attempt: attempt.id, runs: 3 });
    const { result } = view.attempt;
    assert.equal(result.status, 'rejected', result.reason);
    assert.match(result.reason, /replay mismatch on report\.mjs::report.*Result/);
    assert.equal(result.timing, undefined);
    assert.equal(view.winner, undefined);
  }
  assert.equal(readFileSync(join(root, 'report.mjs'), 'utf8'), source);
});
