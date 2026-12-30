import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const python = ['python', 'python3'].find((bin) => spawnSync(bin, ['--version']).status === 0);
const runtimes = [
  [
    'node',
    process.execPath,
    'harness.mjs',
    'fixture.mjs',
    `
let prev;
export function check(a,b){
  const result=[a===b,a[0],b[0],a===prev,this===a];
  prev=a;
  a[0]++;
  return result;
}
`,
  ],
  [
    'python',
    python,
    'fast_harness.py',
    'fixture.py',
    `
prev = None
class Fixture:
    def check(self, a, b):
        global prev
        result = [a is b, a[0], b[0], a is prev, self is a]
        prev = a
        a[0] += 1
        return result
`,
  ],
];

for (const [lang, bin, script, file, source] of runtimes) {
  test(lang + ' replay keeps argument and receiver aliases local to one call', { skip: !bin }, (t) => {
    const cwd = mkdtempSync(join(tmpdir(), 'fa-replay-'));
    t.after(() => rmSync(cwd, { recursive: true, force: true }));
    writeFileSync(join(cwd, file), source);
    const harness = fileURLToPath(new URL('../crates/fa-lang-' + lang + '/rt/' + script, import.meta.url));
    const shared = { $t: 'shared', id: 1, v: [1] },
      ref = { $t: 'ref', id: 1 };
    const call = (args, receiver = [0]) => ({
      op: 'call',
      handle: 1,
      timeout_s: 3,
      case: { args, this: receiver },
    });
    const requests = [
      { op: 'hello', version: 1 },
      { op: 'load', target: { file, name: lang === 'node' ? 'check' : 'Fixture.check' } },
      call([shared, ref]),
      call([[2], [3]]),
      call([[4], [5]]),
      call([shared, [6]], ref),
      call([[7], [8]]),
      call([[9, 'shared'], [10]]),
      call([[11], [12]], [shared, ref]),
      { ...call([shared, [6]], ref), op: 'bench', max_iters: 1, min_time_s: 0 },
      { op: 'bye' },
    ];
    const run = spawnSync(bin, [harness], {
      cwd,
      encoding: 'utf8',
      timeout: 15000,
      input: requests.map((r) => JSON.stringify(r) + '\n').join(''),
    });
    assert.equal(run.status, 0, run.stderr);
    const replies = run.stdout
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    for (const reply of replies) assert.ok(reply.ok && !reply.raised, JSON.stringify(reply));
    const [, , same, separate, refill, receiver, last, literal, nested, bench] = replies;
    assert.deepEqual(same.result, [true, 1, 1, false, false]);
    assert.deepEqual(separate.result, [false, 2, 3, false, false]);
    assert.deepEqual(separate.args_after, [[3], [3]]);
    assert.deepEqual(refill.result, [false, 4, 5, true, false]);
    assert.deepEqual(receiver.result, [false, 1, 6, false, true]);
    assert.deepEqual(receiver.args_after, [{ ...shared, v: [2] }, [6]]);
    assert.deepEqual(last.result, [false, 7, 8, false, false]);
    assert.deepEqual(last.args_after, [[8], [8]]);
    assert.deepEqual(literal.result, [false, 9, 10, true, false]);
    assert.deepEqual(literal.args_after, [[10, 'shared'], [10]]);
    assert.deepEqual(nested.result, [false, 11, 12, true, false]);
    assert.equal(bench.iters, 1);
  });
}
