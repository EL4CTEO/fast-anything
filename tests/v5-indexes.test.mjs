import { test } from 'node:test';
import assert from 'node:assert/strict';
import { stripTypeScriptTypes } from 'node:module';
import { transform } from '../dist/ts/rewrites.js';

const rewrite = (source, file = 'lib.ts') => transform(source, { file, line: 1, name: 'select' });

function executable(source, file = 'lib.ts') {
  return Function((file.endsWith('.ts') ? stripTypeScriptTypes(source) : source) + '\nreturn select;')();
}

test('body-local helpers cannot be used from parameter initializers', () => {
  for (const expression of [
    'xs.map(x => new RegExp("a").test(x))',
    'xs.map(x => new Intl.NumberFormat("it-IT").format(x))',
    '[...xs].sort((a, b) => a - b)[0]',
  ]) {
    const source = `function select(xs, ys = ${expression}) { return ys; }`;
    const result = rewrite(source, 'lib.js');
    assert.equal(result, undefined, expression);
  }
  const source = 'function select(xs = []) { return xs.map(x=>new RegExp("a").test(x)) }';
  const after = rewrite(source, 'lib.js');
  assert.equal(after?.rule.id, 'reuse-constructor');
  assert.deepEqual(executable(after.source, 'lib.js')(['a', 'b']), [true, false]);
});

test('read-only membership keeps accessor timing and falls back before touching methods', () => {
  const source =
    'function select(rows: Row[], allowed: readonly number[]) { return rows.some(x => allowed.includes(x.id)) }';
  const after = executable(rewrite(source).source);
  const allowed = [1];
  const rows = [
    {
      get id() {
        allowed.length = 0;
        return 1;
      },
    },
  ];
  assert.equal(after(rows, allowed), false);
  const unused = [1];
  Object.defineProperty(unused, 1, {
    get() {
      throw Error('short circuit');
    },
  });
  assert.equal(after([{ id: 1 }], unused), true);
  Object.defineProperty(unused, 'includes', {
    get() {
      throw Error('method');
    },
  });
  assert.equal(after([], unused), false);
  const probes = [];
  Object.defineProperty(probes, 0, {
    get() {
      allowed.push(1);
      return { id: 1 };
    },
  });
  assert.equal(after(probes, allowed), true);
  const custom = [{ id: 1 }];
  custom.some = (callback) => {
    allowed.length = 0;
    return callback(custom[0]);
  };
  assert.equal(after(custom, allowed), false);
});

test('first-match joins do not introduce reads or cache across projectors with effects', () => {
  const source =
    'function select(xs: readonly X[], rows: readonly Row[]) { return xs.map(x => rows.find(r => r.id === x.key)?.name ?? "missing") }';
  const after = executable(rewrite(source).source);
  const trap = {
    get key() {
      throw Error('unused key');
    },
  };
  assert.deepEqual(after([trap], []), ['missing']);
  const rows = [
    {
      id: 1,
      get name() {
        this.id = 2;
        return 'hit';
      },
    },
  ];
  assert.deepEqual(after([{ key: 1 }, { key: 1 }], rows), ['hit', 'missing']);
  const unused = [{ id: 1, name: 'first' }];
  Object.defineProperty(unused, 1, {
    get() {
      throw Error('unused tail');
    },
  });
  assert.deepEqual(after([{ key: 1 }], unused), ['first']);
  Object.defineProperty(unused, 'find', {
    get() {
      throw Error('unused method');
    },
  });
  assert.deepEqual(after([], unused), []);
  let count = 0;
  assert.deepEqual(
    after(
      [
        {
          get key() {
            return ++count;
          },
        },
      ],
      [
        { id: 2, name: 'a' },
        { id: 2, name: 'b' },
      ],
    ),
    ['b'],
  );
  assert.equal(count, 2);
});

test('indexing skips unknown probes, default or extra callback parameters and other arguments with effects', () => {
  for (const expr of [
    'rows.some(x => allowed.includes(other.id))',
    'rows.some((x = mutate()) => allowed.includes(x))',
    'rows.some((x, other = mutate()) => allowed.includes(x))',
    'rows.some(x => allowed.includes(x), mutate())',
    'rows.some(x => allowed.includes(globalValue))',
  ]) {
    assert.equal(
      rewrite(`function select(rows: number[], allowed: readonly number[]) {return ${expr}}`),
      undefined,
      expr,
    );
  }
});

test('plain JavaScript indexes repeated membership without changing equality, order, or fallback methods', () => {
  for (const expression of [
    'rows.filter(x => allowed.includes(x))',
    'rows.map(x => !allowed.includes(x))',
    'rows.find(x => allowed.includes(x))',
  ]) {
    const source = `function select(rows, allowed){ return ${expression} }`;
    const edit = rewrite(source, 'lib.js');
    assert.ok(edit && edit.source.includes('new Set(allowed)'), expression);
    const before = executable(source, 'lib.js'),
      after = executable(edit.source, 'lib.js');
    const shared = {};
    const custom = [2];
    custom.includes = (x) => x === 1;
    const modified = [1];
    modified[Symbol.iterator] = function* () {
      yield 2;
    };
    for (const args of [
      [
        [0, -0, NaN, NaN, 1, 3, 1, shared, {}],
        [1, NaN, -0, shared],
      ],
      [[1, 2], custom],
      [[1, 2], modified],
      [[, undefined, 0], [,]],
      [[], null],
      [['abc', 'a', 'd'], 'abc'],
      [[1, 3], new Uint8Array([3])],
    ])
      assert.deepEqual(after(...args), before(...args));
  }
});

test('plain JavaScript joins retain the first matching identity and independent groups', () => {
  const rows = [{ id: 4, name: 'first' }, { id: 4, name: 'next' }, { id: NaN }, { id: 0 }];
  const queries = [{ key: 4 }, { key: NaN }, { key: 4 }, { key: -0 }, { key: 8 }];
  for (const inner of [
    'find(r => x.key === r.id)',
    'filter(r => r.id === x.key)',
    'find(r => r.id === x.key)?.name ?? "missing"',
  ]) {
    const source = `function select(xs, rows){ return xs.map(x => rows.${inner}) }`;
    const edit = rewrite(source, 'lib.js');
    assert.ok(edit && edit.source.includes('new Map('), inner);
    const before = executable(source, 'lib.js'),
      after = executable(edit.source, 'lib.js');
    const actual = after(queries, rows);
    assert.deepEqual(actual, before(queries, rows));
    if (inner.startsWith('filter')) {
      assert.equal(actual[0][0], rows[0]);
      assert.notEqual(actual[0], actual[2]);
    } else if (!inner.includes('name')) assert.equal(actual[0], rows[0]);
    const hidden = [
      {
        get key() {
          throw Error('unused key');
        },
      },
    ];
    assert.deepEqual(after(hidden, []), before(hidden, []));
  }
});

test('plain JavaScript rejects ambiguous inputs, shadowed builtins, and arbitrary side effects', () => {
  for (const body of [
    'const Array = fake; return xs.filter(x => ids.includes(x))',
    'const Set = fake; return xs.filter(x => ids.includes(x))',
    'const Symbol = fake; return xs.filter(x => ids.includes(x))',
    'const Map = fake; return xs.map(x => ids.find(y => y.id === x))',
    'return xs.filter(x => ids.includes(x, 2))',
    'return xs.filter(x => ids.includes(lookup(x)))',
    'return xs.filter(x => ids.includes(x), mutate())',
    'return xs.filter(x => ids.includes(x) && mutate(x))',
    'return xs.map(x => ids.find(y => x == y.id))',
    'return xs.map(x => ids.find(y => x === y.id)?.method())',
    'return xs.map(x => ids.find(y => x === y.id) ?? mutate())',
    'return xs.map(x => ids.filter(y => x === y.id), mutate())',
  ])
    assert.equal(rewrite(`function select(xs, ids){${body}}`, 'lib.js'), undefined, body);
});

test('one local pure helper can perform the repeated membership check', () => {
  const shared = {};
  const probes = [{ id: 1 }, { id: shared }, { id: 1 }, { id: NaN }, { id: 8 }];
  const allowed = [1, shared, NaN, 1];
  for (const [definition, call] of [
    ['const contains = (id, list) => list.includes(id);', 'contains(x.id, allowed)'],
    ['const contains = (ids, key) => { return ids.includes(key); };', '!contains(allowed, x.id)'],
    ['function contains(id, keys) { return keys.includes(id) }', 'contains(x.id, allowed)'],
  ]) {
    const source = `${definition} function select(xs, allowed){return xs.filter(x => ${call})}`;
    const edit = rewrite(source, 'lib.js');
    assert.ok(edit?.source.includes('new Set(allowed)'), source);
    assert.ok(edit.source.startsWith(definition));
    const before = executable(source, 'lib.js'),
      after = executable(edit.source, 'lib.js');
    assert.deepEqual(after(probes, allowed), before(probes, allowed));
    const custom = [1];
    custom.includes = (x) => x === 8;
    assert.deepEqual(after(probes, custom), before(probes, custom));
    let reads = 0;
    after(
      [
        {
          get id() {
            reads++;
            return 1;
          },
        },
      ],
      allowed,
    );
    assert.equal(reads, 1);
    const stale = source.replace('.includes(', '.every(');
    assert.equal(transform(stale, { file: 'lib.js', line: 1, name: 'select' }, edit.rule), undefined);
  }
  const typed =
    'const contains = (id: number, list: readonly number[]) => list.includes(id); function select(xs: number[], allowed: readonly number[]) { return xs.filter(x => contains(x, allowed)) }';
  assert.deepEqual(executable(rewrite(typed).source)([1, 2, 1], [1]), [1, 1]);
});

test('membership helpers with effects, assignments, unsupported signatures and captures stay intact', () => {
  const use = 'function select(xs, allowed){return xs.filter(x => contains(x, allowed))}';
  for (const definition of [
    'let contains = (x, list) => list.includes(x); contains = custom;',
    'const contains = (x, list) => cache.includes(x);',
    'const contains = (x, list) => list.includes(item);',
    'const contains = (x, list) => list.includes(x, 1);',
    'const contains = (x, list) => list.includes(x) || log(x);',
    'const contains = (x, list) => {log(x); return list.includes(x)};',
    'const contains = async (x, list) => list.includes(x);',
    'const contains = (x, list=defaultList) => list.includes(x);',
    'const contains = (x, list, index) => list.includes(x);',
    'function* contains(x, list){ return list.includes(x); }',
    'import { contains } from "./helpers";',
  ])
    assert.equal(rewrite(definition + use, 'lib.js'), undefined, definition);
});

test('a late-bound const helper keeps its original temporal dead zone', () => {
  const definition = 'function select(xs, ids){return xs.filter(x => contains(x, ids))}';
  for (const [queries, throws] of [
    ['[1]', true],
    ['[]', false],
  ]) {
    const source = `${definition} select(${queries}, [1]); const contains = (x, list) => list.includes(x);`;
    const edit = rewrite(source, 'lib.js');
    assert.ok(edit);
    for (const text of [source, edit.source]) {
      if (throws) assert.throws(() => executable(text, 'lib.js'), ReferenceError);
      else assert.doesNotThrow(() => executable(text, 'lib.js'));
    }
  }
});
