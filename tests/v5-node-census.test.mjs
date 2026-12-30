import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const { createRecorder, fingerprint } = require('../crates/fa-lang-node/rt/capture.cjs');

function watch(method, proxy = false) {
  const file = 'work.cjs',
    name = method ? 'Counter.add' : 'count',
    id = file + '::' + name;
  const rec = createRecorder({ mode: 'census', targets: [{ file, name }] }, { note: assert.fail });
  class Counter {
    constructor(name) {
      this.name = name;
    }
    add() {
      return arguments.length;
    }
  }
  let count = function count() {
    return arguments.length;
  };
  if (proxy) {
    // An own property keeps this call on the Proxy fallback.
    (method ? Counter.prototype.add : count).extra = true;
  }
  if (method) rec.hook.member(id, () => Counter, ['add']);
  else
    rec.hook.fn(
      id,
      () => count,
      (f) => {
        count = f;
      },
    );
  const report = () => {
    const data = { functions: [], calls_seen: {}, notes: [] };
    rec.fillReport(data);
    return data.functions[0];
  };
  return { call: method ? Counter.prototype.add : count, Counter, target: rec.targets.get(id), report };
}

test('equal ends of long strings cannot masquerade as repeated inputs', () => {
  for (const proxy of [false, true]) {
    const { call, report } = watch(false, proxy);
    for (let i = 0; i < 2048; i++) {
      const key = 'x'.repeat(100) + String(i).padStart(6, '0') + 'y'.repeat(100);
      call(key);
      call(key);
    }
    const row = report();
    assert.equal(row.calls, 4096);
    assert.equal(row.distinct_args, 2048);
    assert.ok(!Object.hasOwn(row, 'input_prefix'));
  }
});

test('text budget stops on a call boundary and reports only the fully inspected prefix', () => {
  const { call, report, target } = watch(false);
  const text = 'λ'.repeat(65536);
  for (let i = 0; i < 128; i++) call(text);
  assert.equal(report().distinct_args, 1);
  call('private-' + text);
  call('short');
  const row = report();
  assert.equal(row.calls, 130);
  assert.equal(row.distinct_args, null);
  assert.deepEqual(row.input_prefix, { calls: 128, distinct: 1 });
  assert.equal(target.distinct.size, 0);
  assert.doesNotMatch(JSON.stringify(row), /private-|λ/);
});

test('a census prefix excludes the unfinished hash and stops at the original value budget', () => {
  const { call, target, report } = watch(false);
  const value = new Uint16Array(64);
  const complete = Math.floor(2_000_000 / 66); // arguments, typed array, then its elements
  for (let i = 0; i <= complete; i++) call(value);
  assert.equal(target.left.values, -1);
  assert.equal(target.distinct.size, 0);
  call('private-after-cutoff');
  const row = report();
  assert.equal(row.calls, complete + 2);
  assert.equal(row.distinct_args, null);
  assert.deepEqual(row.input_prefix, { calls: complete, distinct: 1 });
  assert.equal(target.left.values, -1);
  assert.doesNotMatch(JSON.stringify(row), /private-after-cutoff/);
});

test('mostly new inputs retain only the completed prefix, including on the Proxy fallback', () => {
  const { call, target, report } = watch(false, true);
  for (let i = 0; i < 100_010; i++) call(i);
  assert.match(target.incomplete, /most calls/);
  const row = report();
  assert.equal(row.calls, 100_010);
  assert.equal(row.distinct_args, null);
  assert.deepEqual(row.input_prefix, { calls: 100_001, distinct: 100_001 });
});

test('only budget cutoffs after at least 64 complete fingerprints report a prefix', () => {
  for (const n of [63, 64]) {
    const { call, target, report } = watch(false);
    for (let i = 0; i < n; i++) call('private-' + (i % 3));
    assert.equal(report().distinct_args, 3);
    assert.ok(!Object.hasOwn(report(), 'input_prefix'));
    target.left.values = 1; // enough for the outer slot, not its argument
    call('new');
    const row = report();
    assert.equal(row.distinct_args, null);
    assert.equal(row.calls, n + 1);
    if (n === 63) assert.ok(!Object.hasOwn(row, 'input_prefix'));
    else assert.deepEqual(row.input_prefix, { calls: 64, distinct: 3 });
    assert.doesNotMatch(JSON.stringify(row), /private-/);
  }
});

test('an unsafe argument invalidates prefix evidence even after many successful calls', () => {
  for (const proxy of [false, true]) {
    const { call, target, report } = watch(false, proxy);
    for (let i = 0; i < 100; i++) call('same');
    let hits = 0;
    const get = () => ++hits;
    call(
      proxy
        ? new Proxy({}, { get, ownKeys: get })
        : Object.defineProperty({}, 'field', { enumerable: true, get }),
    );
    call('later');
    assert.equal(hits, 0);
    assert.equal(target.distinct.size, 0);
    assert.match(target.incomplete, /without running application code/);
    assert.equal(report().calls, 102);
    assert.equal(report().distinct_args, null);
    assert.ok(!Object.hasOwn(report(), 'input_prefix'));
  }
});

test('argument fingerprints and budgets match a normal array including receivers and truncation', () => {
  const cycle = {};
  cycle.self = cycle;
  const calls = [
    [],
    [''],
    [undefined],
    [undefined, undefined],
    [null],
    [true],
    [0],
    [-0],
    [1n],
    [NaN],
    [Infinity, -Infinity],
    [Symbol('a')],
    ['x'.repeat(210)],
    ['😀'],
    ['s\x01s'],
    [1, 2],
    [[1, 2, 3]],
    [{ a: 1, b: [2, 3] }],
    [cycle],
    [new Map([[1, 2]])],
    [new Set([3])],
    [new Uint16Array([5, 12])],
    [new Date(0)],
    [...Array(63).keys()],
    [...Array(64).keys()],
    [...Array(120).keys()],
  ];
  for (const method of [false, true])
    for (const proxy of [false, true]) {
      const { call, Counter, target } = watch(method, proxy);
      const expected = new Set(),
        left = { values: 2_000_000 };
      for (const self of [new Counter('a'), new Counter('b')])
        for (const args of calls) {
          assert.equal(Reflect.apply(call, self, args), args.length);
          expected.add(fingerprint(method ? [self, ...args] : args, left));
        }
      assert.equal(target.incomplete, null);
      assert.deepEqual(target.distinct, expected);
      assert.equal(target.left.values, left.values);
      assert.equal(target.calls, calls.length * 2);
    }
});

test('census cannot call a replacement array iterator while including a method receiver', () => {
  const { call, Counter, target } = watch(true);
  const self = new Counter('base');
  const iterator = Array.prototype[Symbol.iterator];
  let calls = 0;
  try {
    Array.prototype[Symbol.iterator] = function () {
      calls++;
      return iterator.call(this);
    };
    Reflect.apply(call, self, ['text']);
  } finally {
    Array.prototype[Symbol.iterator] = iterator;
  }
  assert.equal(calls, 0);
  assert.equal(target.distinct.size, 1);
});

test('only the wrapper owns the argument slots and application accessors remain unread', () => {
  for (const obj of ['object', 'array', 'proxy']) {
    const { call, target } = watch(false);
    let hits = 0;
    const get = () => ++hits;
    const value =
      obj === 'proxy'
        ? new Proxy({}, { get, ownKeys: get })
        : Object.defineProperty(obj === 'array' ? [] : {}, 0, { get, enumerable: true });
    assert.equal(call(value), 1);
    assert.equal(hits, 0);
    assert.match(target.incomplete, /without running application code/);
    assert.equal(target.distinct.size, 0);
  }
});

test('reading Map entries does not run an application array iterator', () => {
  const { call, target } = watch(false);
  const map = new Map([['k', 1]]);
  const iterator = Array.prototype[Symbol.iterator];
  let hits = 0;
  try {
    Array.prototype[Symbol.iterator] = function () {
      hits++;
      return iterator.call(this);
    };
    call(map);
  } finally {
    Array.prototype[Symbol.iterator] = iterator;
  }
  assert.equal(hits, 0);
  assert.equal(target.incomplete, null);
  assert.equal(target.distinct.size, 1);
});

test('typed arrays charge the values budget only for elements inspected', () => {
  for (const length of [0, 3, 64, 128]) {
    const left = { values: 100 };
    fingerprint([new Uint8Array(length)], left);
    assert.equal(100 - left.values, 2 + Math.min(length, 64));
  }
});

test('receiver flags preserve the original fingerprints, conversions and value budget', () => {
  const sample = (value) => {
    const left = { values: 64 };
    return [fingerprint(value, left).toString(16), left.values];
  };
  assert.deepEqual(sample(false), ['-38f3aed29e6e9600', 63]);
  assert.deepEqual(sample(true), ['-57605d09f7b87800', 63]);
  assert.deepEqual(sample(undefined), ['9ccf0f892838a00', 63]);
  assert.deepEqual(sample({ gfm: true, breaks: false, hooks: undefined }), ['-e45866fa4344180', 60]);
  const original = globalThis.String;
  let custom;
  try {
    globalThis.String = (v) => (v === undefined ? 'missing' : 'custom-' + original(v));
    custom = [false, true, undefined].map(sample);
  } finally {
    globalThis.String = original;
  }
  assert.deepEqual(custom, [
    ['-17633e262904f300', 63],
    ['-2a3fdee51f4c4c00', 63],
    ['3c28e0404dfc2c00', 63],
  ]);
});

test('floating point array fingerprints distinguish negative zero', () => {
  for (const Type of [Float32Array, Float64Array]) {
    const { call, target } = watch(false);
    call(new Type([0]));
    call(new Type([-0]));
    call(new Type([0]));
    assert.equal(target.incomplete, null);
    assert.equal(target.distinct.size, 2);
  }
});

test('an embedded separator cannot shift the boundary between two string arguments', () => {
  const { call, target } = watch(false);
  call('a\x01sb', 'c');
  call('a', 'b\x01sc');
  assert.equal(target.incomplete, null);
  assert.equal(target.distinct.size, 2);
});

test('the census includes the state of an object literal method receiver', () => {
  const file = 'work.cjs',
    name = 'counter.read',
    id = file + '::' + name;
  const rec = createRecorder({ mode: 'census', targets: [{ file, name }] }, { note: assert.fail });
  const counter = {
    x: 1,
    read() {
      return this.x;
    },
  };
  rec.hook.member(id, () => counter, ['read']);
  const target = rec.targets.get(id);
  assert.equal(counter.read(), 1);
  counter.x = 2;
  assert.equal(counter.read(), 2);
  assert.equal(counter.read(), 2);
  assert.equal(target.incomplete, null);
  assert.equal(target.calls, 3);
  assert.equal(target.distinct.size, 2);
});

test('census does not coerce function names supplied by the program', () => {
  for (const asConstructor of [false, true]) {
    const { call, target } = watch(false);
    let hits = 0;
    const fn = () => {};
    Object.defineProperty(fn, 'name', { value: { toString: () => String(++hits) } });
    call(asConstructor ? { constructor: fn } : fn);
    assert.equal(hits, 0);
    assert.match(target.incomplete, /without running application code/);
    assert.equal(target.distinct.size, 0);
  }
});

test('census reads native collections without invoking replaced traversal methods', () => {
  const values = [new Map([[1, 2]]), new Set([3]), new Date(4)];
  for (const [i, owner, key] of [
    [0, Map.prototype, 'entries'],
    [1, Set.prototype, 'values'],
    [2, Date.prototype, 'getTime'],
  ]) {
    const { call, target } = watch(false);
    const original = owner[key];
    let hits = 0;
    try {
      owner[key] = function () {
        hits++;
        return original.call(this);
      };
      call(values[i]);
    } finally {
      owner[key] = original;
    }
    assert.equal(hits, 0);
    assert.equal(target.incomplete, null);
  }
});

test('static and instance methods with one symbol do not produce a false call count', () => {
  class Parser {
    static parse(value) {
      return value;
    }
    parse(value) {
      return value + 1;
    }
  }
  const file = 'parser.cjs';
  const name = 'Parser.parse';
  const notes = [];
  const rec = createRecorder({ mode: 'census', targets: [{ file, name }] }, { note: (s) => notes.push(s) });
  rec.hook.member(file + '::' + name, () => Parser, ['parse']);
  assert.equal(Parser.parse(1), 1);
  assert.equal(new Parser().parse(1), 2);
  const report = { functions: [], calls_seen: {}, notes: [] };
  rec.fillReport(report);
  assert.equal(report.functions[0].calls, null);
  assert.equal(report.functions[0].distinct_args, null);
  assert.match(notes.join(' '), /both static and instance/);
});

test('a late promise cannot replace a newer capture chosen for the same slot', async () => {
  const file = 'work.cjs',
    name = 'job',
    id = file + '::' + name;
  async function capture(order) {
    const rec = createRecorder(
      { mode: 'capture', limit: 1, effects: false, targets: [{ file, name }] },
      { note: assert.fail },
    );
    const resolve = [];
    let job = (n) =>
      new Promise((done) => {
        resolve[n] = done;
      });
    rec.hook.fn(
      id,
      () => job,
      (wrapped) => {
        job = wrapped;
      },
    );
    const pending = [null, job(1), job(2)];
    for (const n of order) {
      resolve[n](n);
      assert.equal(await pending[n], n);
    }
    const target = rec.targets.get(id);
    assert.equal(target.calls, 2);
    assert.equal(target.dropped, 0);
    return target.slots[0].seq;
  }
  // With the recorder's fixed seed both calls are chosen for the only slot.
  assert.equal(await capture([1, 2]), 2);
  assert.equal(await capture([2, 1]), 2);
});
