import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { stripTypeScriptTypes } from 'node:module';
import { transform } from '../dist/ts/rewrites.js';

const rewrite = (text) => transform(text, { name: 'select', line: 1, file: 'src/feature.ts' });
const load = (text) =>
  Function("'use strict';\n" + stripTypeScriptTypes(text, { mode: 'strip' }) + '\nreturn select')();
// Everything a caller can see: the order of the calls, holes, length, errors.
const seen = (text, make) => {
  const log = [];
  const input = make(log);
  let out;
  try {
    out = load(text)(...input);
  } catch (error) {
    out = { thrown: error.message };
  }
  const shape = (x) => (Array.isArray(x) ? { length: x.length, keys: Object.keys(x), items: [...x] } : x);
  return { out: shape(out), log };
};
function same(source, cases) {
  const patch = rewrite(source);
  assert.equal(patch?.rule.id, 'loop-append', source);
  for (const [i, make] of cases.entries())
    assert.deepEqual(seen(patch.source, make), seen(source, make), 'case ' + i + '\n' + patch.source);
  return patch;
}

class Sub extends Array {}
const oddValues = [
  () => 1,
  () => undefined,
  () => null,
  () => 'text',
  () => [],
  () => [1, [2, 3]],
  () => [undefined],
  () => [, 1, , undefined],
  () => [1, , ,],
  () => Array(3),
  () => ({ length: 2, 0: 'a', 1: 'b' }),
  () => ({ [Symbol.isConcatSpreadable]: true, length: 3, 0: 'a', 2: 'c' }),
  () => ({ [Symbol.isConcatSpreadable]: true, length: '2.7', 0: 'a', 1: 'b', 2: 'c' }),
  () => ({ [Symbol.isConcatSpreadable]: true, length: -4, 0: 'a' }),
  () => Object.assign([7, 8], { [Symbol.isConcatSpreadable]: false }),
  () => new Uint8Array([4, 5]),
  () => String,
  () => new Sub(1, 2, 3),
];

test('a list that grows by concat in a loop grows in place, whatever is added', () => {
  const source = `function select(rows: any[]): any[] {
  let all: any[] = [];
  for (const row of rows) all = all.concat(row);
  return all;
}`;
  const { source: after } = same(source, [
    () => [[]],
    () => [oddValues.map((make) => make())],
    // Short lists are copied, long ones grow in place: both, and the step between them.
    () => [[Array(63).fill(7), ...oddValues.map((make) => make())]],
    ...oddValues.map((make) => () => [[Array(64).fill(7), make(), 9]]),
    ...oddValues.map((make) => () => [[Array(80).fill(7), make()]]),
    ...oddValues.map((make) => () => [[0, make(), 9]]),
    ...oddValues.map((make) => () => [[make()]]),
    () => [null],
  ]);
  const row = [1, 2];
  assert.notEqual(load(after)([row]), row, 'an input is never the list');
  assert.deepEqual(row, [1, 2]);
});

test('an error in the middle leaves the list as it was', () => {
  same(
    `function select(rows: any[], note: any): any[] {
  let all: any[] = [];
  for (const row of rows) {
    try { all = all.concat(row, note(row)); } catch (error) { note('caught ' + all.length); }
  }
  return all;
}`,
    [
      (log) => {
        const bad = [1, 2, 3];
        Object.defineProperty(bad, 1, {
          get() {
            throw new Error('no');
          },
        });
        const note = (x) => {
          log.push(String(x));
          if (x === 5) throw new Error('five');
          return [x];
        };
        return [[1, bad, 5, [6, 7]], note];
      },
      (log) => {
        const bad = [1, 2, 3];
        Object.defineProperty(bad, 1, {
          get() {
            throw new Error('no');
          },
        });
        const note = (x) => {
          log.push(String(x));
          if (x === 5) throw new Error('five');
          return [x];
        };
        return [[Array(70).fill(0), 1, bad, 5, [6, 7]], note];
      },
      () => [[1, { [Symbol.isConcatSpreadable]: true, length: 1n }, 2], () => 0],
    ],
  );
});

test('a callback that replaces the list keeps its own copy, and pushes stay', () => {
  const source = `function select(rows: any[], each: any): any[] {
  let all: any[] = [];
  for (const row of rows) {
    all = all.concat(row.one);
    if (row.kids) each(row.kids, (kid: any) => { all = all.concat(kid); });
    else all.push(all.length);
    all = [...all, each([], undefined), ...row.many];
  }
  return all;
}`;
  const long = () => Array(90).fill(1);
  let later;
  const each = (list, call) => {
    if (call) list.forEach(call);
    later = call ?? later;
    return 'each';
  };
  const { source: after } = same(source, [
    () => [
      [
        { one: long(), kids: [5, [6]], many: [2] },
        { one: [4], many: [] },
        { one: 8, kids: [7], many: [] },
      ],
      each,
    ],
    () => [
      [
        { one: 1, many: [2, 3] },
        { one: [4], kids: [5, [6]], many: new Set([7]) },
      ],
      each,
    ],
  ]);
  const out = load(after)([{ one: long(), kids: [2], many: [] }], each);
  const before = [...out];
  later('late');
  assert.deepEqual(out, before, 'a callback that runs after the return does not touch the result');
});

test('a call that replaces the list while its value is worked out changes nothing', () => {
  same(
    `function select(rows: any[]): any[] {
  let all: any[] = [];
  const reset = () => { all = all.concat('lost'); return 'reset'; };
  for (const row of rows) all = all.concat(row, reset());
  return all;
}`,
    [() => [[1, [2, 3], 4]], () => [[1, Array(70).fill(2), 4, [5]]]],
  );
});

test('a list someone else can see is not grown in place', () => {
  const body = (inside, start = '[]') => `function select(rows: any[], use: any): any {
  let all: any[] = ${start};
  for (const row of rows) { ${inside} }
  return all;
}`;
  for (const inside of [
    'all = all.concat(row); use(all);',
    'all = all.concat(row); row.list = all;',
    'const old = all; all = all.concat(row); use(old);',
    'all = all.concat(all);',
    'all = all.concat(row); use(() => all);',
    'all = all.concat(...row);',
    'all = [...all, use(() => { all.push(1); all = all.concat(2); })];',
    'use(all = all.concat(row));',
    'all = all.concat(row); all = row;',
  ])
    assert.equal(rewrite(body(inside)), undefined, inside);
  assert.equal(rewrite(body('all = all.concat(row);', 'rows')), undefined, 'the list of the caller');
  assert.equal(
    rewrite(`function select(row: any) { let all: any[] = []; all = all.concat(row); return all; }`),
    undefined,
    'nothing to gain outside a loop',
  );
});
