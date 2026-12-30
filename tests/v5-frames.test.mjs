import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createRequire } from 'node:module';

// The file runs inside the profiled Node process, so it is CommonJS and lives with the probe.
const { recoverLostFrames, calledAs, calls } = createRequire(import.meta.url)(
  '../crates/fa-lang-node/rt/frames.cjs',
);

const url = 'file:///work/app.mjs';
const source = [
  '// a linear pass and a duplicate filter', // 1
  'const n = Number(process.argv[2]);', // 2
  'function checksum(n) { return n; }', // 3
  'function unique(n) { return [].includes(n); }', // 4
  'const a = checksum(n);', // 5
  'const b = unique(n);', // 6
  'console.log(a, b, checksum(n), unique(n));', // 7
];
const frame = (functionName, at = url) => ({ functionName, url: at, lineNumber: 0, columnNumber: 0 });
// root(1) -> module(2) -> checksum(3), unique(4), and the collector(5) next to the module.
function profile(ticks, samples) {
  return {
    nodes: [
      { id: 1, callFrame: frame('(root)', ''), children: [2, 5] },
      { id: 2, callFrame: frame(''), children: [3, 4], positionTicks: ticks },
      { id: 3, callFrame: frame('checksum') },
      { id: 4, callFrame: frame('unique') },
      { id: 5, callFrame: frame('(garbage collector)', '') },
    ],
    samples,
  };
}
const repeat = (id, times) => Array.from({ length: times }, () => id);
// Every sample weighs 1000 microseconds.
function recover(p, linesOf = () => source) {
  const self = new Map();
  for (const id of p.samples) self.set(id, (self.get(id) ?? 0) + 1000);
  const moved = recoverLostFrames(p, self, () => 1000, linesOf);
  return { moved, self: Object.fromEntries(self) };
}

test('samples charged to a caller on the line of a call go back to the callee the neighbours show', () => {
  // The module "ran" for 41 samples on line 6, which only calls unique, between samples of unique.
  const p = profile([{ line: 6, ticks: 41 }], [...repeat(3, 20), ...repeat(4, 2), ...repeat(2, 41), 4]);
  const { moved, self } = recover(p);
  assert.equal(moved, 41000);
  assert.deepEqual(self, { 2: 0, 3: 20000, 4: 44000 });
});

test('no more samples are moved than the caller has ticks on lines that call the function', () => {
  // 30 of the 41 ticks are on line 2, the module's own work. Only the 11 on the call line can move.
  const p = profile(
    [
      { line: 2, ticks: 30 },
      { line: 6, ticks: 11 },
    ],
    [...repeat(4, 2), ...repeat(2, 41), 4],
  );
  const { moved, self } = recover(p);
  assert.equal(moved, 11000);
  assert.deepEqual(self, { 2: 30000, 4: 14000 });
  // Ticks on a line that calls nothing by that name move nothing at all.
  const own = recover(profile([{ line: 2, ticks: 41 }], [...repeat(4, 2), ...repeat(2, 41), 4]));
  assert.equal(own.moved, 0);
  assert.deepEqual(own.self, { 2: 41000, 4: 3000 });
});

test('a run between two different callees of one line stays with the caller', () => {
  // Line 7 calls both. The samples between the last of checksum and the first of unique could be
  // either one's, so nothing is claimed.
  const between = recover(
    profile([{ line: 7, ticks: 10 }], [...repeat(3, 5), ...repeat(2, 10), ...repeat(4, 5)]),
  );
  assert.equal(between.moved, 0);
  assert.deepEqual(between.self, { 2: 10000, 3: 5000, 4: 5000 });
  // With the same callee on both sides they are its own, also on a line that names two.
  const inside = recover(
    profile([{ line: 7, ticks: 10 }], [...repeat(3, 5), 4, ...repeat(2, 10), ...repeat(4, 5)]),
  );
  assert.equal(inside.moved, 10000);
  assert.deepEqual(inside.self, { 2: 0, 3: 5000, 4: 16000 });
  // A callee the ticked line does not name is no rival: line 6 calls unique only.
  const single = recover(
    profile([{ line: 6, ticks: 10 }], [...repeat(3, 5), ...repeat(2, 10), ...repeat(4, 5)]),
  );
  assert.equal(single.moved, 10000);
});

test('the end of the run, idle time and the collector do not hide the neighbour', () => {
  // The program ends inside the lost call, and the collector ran in the middle of it.
  const p = profile([{ line: 6, ticks: 8 }], [...repeat(4, 3), ...repeat(2, 4), 5, 5, ...repeat(2, 4)]);
  const { moved, self } = recover(p);
  assert.equal(moved, 8000);
  assert.deepEqual(self, { 2: 0, 4: 11000, 5: 2000 });
  // A caller that was never next to its callee keeps its samples.
  const apart = recover(profile([{ line: 6, ticks: 8 }], [...repeat(2, 8), ...repeat(3, 3)]));
  assert.equal(apart.moved, 0);
});

test('a source that cannot be trusted, or a profile without line ticks, changes nothing', () => {
  const samples = [...repeat(4, 2), ...repeat(2, 41), 4];
  assert.equal(recover(profile([{ line: 6, ticks: 41 }], samples), () => null).moved, 0);
  assert.equal(recover(profile(undefined, samples)).moved, 0);
  assert.equal(recover(profile([], samples)).moved, 0);
  // A minified file is one long line with the caller's own work and every call on it: a tick there
  // does not say the caller was waiting in this call.
  const minified = [source.join(';') + ';'.repeat(300)];
  assert.equal(recover(profile([{ line: 1, ticks: 41 }], samples), () => minified).moved, 0);
  assert.equal(recover(profile([{ line: 1, ticks: 41 }], samples), () => [source[5]]).moved, 41000);
  // A line number past the end of the file is not a call line.
  assert.equal(recover(profile([{ line: 99, ticks: 41 }], samples)).moved, 0);
  assert.equal(recover({ nodes: [], samples: [] }).moved, 0);
});

test('a call is recognised by the name a call site would use', () => {
  assert.equal(calledAs('unique'), 'unique');
  assert.equal(calledAs('Shop.total'), 'total');
  assert.equal(calledAs('get total'), 'total');
  assert.equal(calledAs('#run'), '#run');
  assert.equal(calledAs(''), '');
  assert.equal(calledAs('(anonymous)'), '');
  for (const line of [
    'x = unique(n)',
    'x = this.unique (n)',
    'x = obj?.unique?.(n)',
    'x = unique.call(this, n)',
    'x = unique.apply(null, [n])',
    'x = new unique(n)',
    'x = unique`text`',
  ])
    assert.ok(calls(line, 'unique'), line);
  for (const line of [
    'x = notunique(n)',
    'x = unique2(n)',
    'x = unique',
    'x = unique + f(n)',
    '// uniqueness(n)',
  ])
    assert.ok(!calls(line, 'unique'), line);
  assert.ok(calls('this.#run(1)', '#run') && calls('$(el)', '$') && !calls('a$(el)', '$'));
});
