import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { stripTypeScriptTypes } from 'node:module';
import { transform } from '../dist/ts/rewrites.js';
const rewrite = (text, name = 'select', line = 1, file = 'src/feature.ts') =>
  transform(text, { name, line, file });
function executable(text, name) {
  const js = stripTypeScriptTypes(text.replaceAll('export ', ''), { mode: 'strip' });
  return Function(js + '\nreturn ' + name)();
}
function differential(text, inputs, name = 'select', line = 1) {
  const candidate = rewrite(text, name, line);
  assert.ok(candidate, text);
  const a = executable(text, name),
    b = executable(candidate.source, name);
  const run = (fn, values) => {
    try {
      return { value: fn(...values) };
    } catch (e) {
      return { error: e.name };
    }
  };
  for (const [i, example] of inputs.entries())
    assert.deepEqual(run(b, example), run(a, example), 'example ' + i);
  return candidate.source;
}
test('uses bindings rather than text, preserving comments, generic type arguments and CRLF', () => {
  const source = `// observed.push(ignored)
export function select<T>(records: readonly T[]) {
  const unrelated: T[] = [];
  const observed : Array<T> = [];
  for (const x of records) {
    // Includes must treat NaN as already seen.
    if (!observed.includes(x)) {
      observed.push(x);
      unrelated.push(x);
    }
  }
  return unrelated;
}
export function other() {
  const observed = [];
  observed.push(1);
  return observed.includes(1);
}`.replaceAll('\n', '\r\n');
  const rewritten = differential(source, [[[]], [[NaN, NaN, -0, 0, 'hello', 'hello']]], 'select', 2);
  assert.match(rewritten, /new Set<T>\(\)/);
  assert.equal(rewritten.split('export function other')[1], source.split('export function other')[1]);
  assert.equal(rewritten.split('\r\n').length, source.split('\r\n').length);
  assert.ok(rewritten.includes('// observed.push(ignored)'));
});
test('keeps negative zero, duplicates and object identity when returning the array', () => {
  const src = `function select<T>(values: T[]){
 const result:T[]=[];
 for (const item of values) if (!result.includes(item)) result.push(item)
 return result;
}`;
  const shared = { id: 1 };
  const updated = differential(src, [[[]], [[-0, 0, 1, 1, NaN, NaN]], [[shared, shared, { id: 1 }, null]]]);
  const actual = executable(updated, 'select')([shared, shared]);
  assert.equal(actual[0], shared);
});
test('indexOf membership does not change NaN, signed zero, string or undefined behavior', () => {
  const src = `function select(entries: Record<string,unknown>, input: unknown[]){
 const values = Object.values(entries);
 return input.filter(key => values.indexOf(key) !== -1)
}`;
  const cases = [];
  const domain = [-0, 0, 3, -4, '', NaN, Infinity, -Infinity, 'é', null, undefined, 'toString'];
  for (let n = 0; n < 27; n++) {
    const input = Array.from({ length: 16 }, (_, i) => domain[(n * 5 + i) % domain.length]);
    const entries = Object.fromEntries(input.slice(0, n % 11).map((v, i) => [i, v]));
    cases.push([entries, input]);
  }
  differential(src, cases);
});
test('handles declarations with different formatting, nested scopes and arrow functions', () => {
  const src = `const select = (items: string[]) => {
    const keys: string[] = []
    const out = []
    for(const x of items){if(keys.includes(x)) continue; keys.push(x); out.push(x);}
    return out.map((keys:string) => keys.toLowerCase())
 }`;
  const after = differential(src, [[['HELLO', 'HELLO', 'Hello', 'WORLD']]]);
  assert.ok(after.includes('keys.toLowerCase()'));
});
test('does not rewrite mutation, escaping aliases, unsupported index tests or shadowed builtins', () => {
  for (const body of [
    'const ids=[]; for (const i of keys){ ids.push(i); use(ids); if (ids.includes(i)) break; }',
    'const ids=[]; for (const i of keys){ if(!ids.includes(i, 2)) ids.push(i) }',
    'const ids=[]; for (const i of keys){ if(!ids.includes(i)) return ids.push(i) }',
    'const ids=[]; for (const i of keys){ if(!ids.includes(i)) ids.push(i, i) }',
    'const ids=[]; for (const i of keys){ if(!ids.includes(i)) ids.push(...i) }',
    'const Set = class {};const ids=[];for(const i of keys){ids.push(i);ids.includes(i)}',
    'const ids=[];for(const i of keys){ids.push(i);ids.includes(i);ids.pop()}',
    'const ids=Object.keys(keys);return keys.map(i=>ids.indexOf(i)+1)',
    'const ids=Object.keys(keys);return keys.map(i=>ids.indexOf(i)>0)',
    'const ids=[,];return keys.map(i=>ids.indexOf(i)<0)',
    'const ids=Object.keys(keys);return ids.includes("once")',
    'const ids=[];const alias=ids;for(const i of keys){ids.push(i);ids.includes(i)}',
    'const ids=[]; for(const i of keys){ ids.push(i); ids.indexOf(i)!==-1 }',
    'const ids=[]; for(const i of keys){ ids.push(i); ids.includes(i) } return ids.slice()',
    'const note = "values.includes(x)"; return note',
  ]) {
    assert.equal(rewrite('function select(keys){' + body + '}'), undefined, body);
  }
});
test('indexes readonly lists with a safe fallback for custom includes and iterators', () => {
  const select = `export const select = <T>(list: readonly T[], allowed: ReadonlyArray<T>) => list.filter(x => allowed.includes(x))`;
  const custom = [1, 2];
  custom.includes = (x) => x === 3;
  const odd = [4];
  odd[Symbol.iterator] = function* () {
    yield 10;
  };
  const result = differential(select, [
    [[1, 2, 3], custom],
    [[4, 10], odd],
    [
      [NaN, -0, undefined, 3],
      [NaN, 0, ,],
    ],
    [[], null],
    [
      [1, 2, 3],
      [1, 1, 2, 2, 2],
    ],
    [[undefined], new Array(3)],
    [['x'], { includes: (k) => k === 'x' }],
  ]);
  assert.match(result, /new Set\(allowed\)/);
  const keys = `function select(rows: {id:number}[], allowed:readonly number[]){
    return rows.some(row=>!allowed.includes(row.id))
 }`;
  differential(keys, [
    [
      [{ id: 1 }, { id: 2 }],
      [1, 2],
    ],
    [[{ id: 2 }], [1]],
  ]);
});
test('generated locals avoid escaped callback bindings and free identifiers', () => {
  for (const key of ['permi\\u0074sIndex', 'permitsInd\\u{65}x']) {
    const source = `function select(values: number[], permits: readonly number[]) {
      return values.filter(${key} => permits.includes(${key}))
    }`;
    differential(source, [
      [
        [12, 5, 12, 40],
        [12, 7, 40],
      ],
    ]);
  }
  const source = `function select(words) {
    return words.map(w => pat\\u0074ern + new RegExp("ok").test(w))
  }`;
  const candidate = rewrite(source, 'select', 1, 'src/feature.js');
  assert.equal(candidate?.rule.id, 'reuse-constructor');
  const select = Function('pattern', candidate.source + '\nreturn select;')('observed:');
  assert.deepEqual(select(['no', 'ok']), ['observed:false', 'observed:true']);
});
test('readonly membership preserves the number and order of observable reads', () => {
  const candidate = rewrite(
    'function select(keys: number[], permits: readonly number[]) { return keys.filter(k => permits.includes(k)) }',
  );
  assert.equal(candidate?.rule.id, 'readonly-membership');
  const select = executable(candidate.source, 'select');
  const calls = [];
  const permits = [23, 24];
  Object.defineProperties(permits, {
    0: { get: () => (calls.push('first'), 23) },
    1: { get: () => assert.fail('lookup continued past a match') },
  });
  assert.deepEqual(select([], permits), []);
  assert.deepEqual(calls, []);
  assert.deepEqual(select([23, 23], permits), [23, 23]);
  assert.deepEqual(calls, ['first', 'first']);
  Object.defineProperty(permits, 'includes', { get: () => assert.fail('empty query read a method') });
  assert.deepEqual(select([], permits), []);

  const available = [];
  const keys = [0];
  Object.defineProperty(keys, 0, { get: () => (available.push(17), 17) });
  assert.deepEqual(select(keys, available), [17]);
  class Tickets extends Array {
    filter(predicate) {
      available.push(34);
      return super.filter(predicate);
    }
  }
  const answer = select(Tickets.of(34), available);
  assert.ok(answer instanceof Tickets);
  assert.deepEqual([...answer], [34]);
});
test('readonly membership reads projected getters where the original callback did', () => {
  const candidate = rewrite(
    'function select(rows: readonly {code: number}[], permits: readonly number[]) { return rows.filter(r => permits.includes(r.code)) }',
  );
  assert.equal(candidate?.rule.id, 'readonly-membership');
  const select = executable(candidate.source, 'select');
  for (const inherited of [false, true]) {
    const permits = [];
    const source = {
      get code() {
        permits.push(47);
        return 47;
      },
    };
    const row = inherited ? Object.create(source) : source;
    assert.equal(select([row], permits)[0], row);
    assert.deepEqual(permits, [47]);
  }
  assert.deepEqual(select([{}, { code: 8 }], [8]), [{ code: 8 }]);
  assert.throws(() => select([null], [8]), TypeError);
});
test('readonly membership keeps its fallback independent of a binding named undefined', () => {
  const source = `function select(keys: string[], permits: readonly string[], undefined: number) {
    return keys.filter(k => permits.includes(k))
  }`;
  const permits = Object.assign([], { includes: () => true });
  differential(source, [[['x'], permits, 37]]);
});
test('keeps stateful regexps, mutable arrays, escapes and variable Intl settings unchanged', () => {
  for (const body of [
    'return rows.map(row=>new RegExp("a","g").test(row))',
    'return rows.map(row=>new RegExp("a","y").exec(row))',
    'return rows.map(row=>new RegExp(row).exec(row))',
    'return rows.map(row=>new Intl.NumberFormat(row).format(0))',
    'return rows.map(row=>new Intl.NumberFormat("en",{style:row}).format(0))',
    'return rows.map(row=>new Intl.NumberFormat("en").format)',
    'const Intl = custom;return rows.map(row=>new Intl.NumberFormat().format(row))',
    'return rows.filter(row=>allowed.includes(row))',
  ])
    assert.equal(
      rewrite('function select(rows: string[], allowed: string[]){' + body + '}'),
      undefined,
      body,
    );
  for (const body of [
    'return rows.filter(row=>allowed.includes(row,1))',
    'allowed.forEach(sideEffect);return rows.filter(row=>allowed.includes(row))',
    'return rows.filter(row=>allowed.includes(change(row)))',
    'const Set = other;return rows.filter(row=>allowed.includes(row))',
    'return rows.filter(row=>{ save(allowed);return allowed.includes(row) })',
    'return rows.filter(row => allowed.includes(row), recordContext())',
    'return rows.filter((row = next()) => allowed.includes(row))',
    'return rows.filter((row, i) => allowed.includes(row))',
    'return rows.filter(row => allowed.includes(current.key))',
    'return rows.filter(row => allowed.includes(external))',
  ])
    assert.equal(
      rewrite('function select(rows:string[], allowed:readonly string[]){' + body + '}'),
      undefined,
      body,
    );
  assert.equal(
    rewrite(
      `const Object = custom;
      function select(keys: number[], permits: readonly number[]) {
        return keys.filter(k => permits.includes(k))
      }`,
      'select',
      2,
    ),
    undefined,
  );
});
test('reuses formatters and stateless patterns within a single call, even on concise arrow expressions', () => {
  const examples = [
    [
      'const select = (values: number[]) => values.map(v => new Intl.NumberFormat("it-IT", {maximumFractionDigits:2}).format(v))',
      [22.1, NaN, -0, 0, Infinity, 0.14],
    ],
    [
      'function select(values: string[]){ return values.map(v=>new RegExp("a","iu").test(v)); }',
      ['a', 'ab', 'x', 'A'],
    ],
    [
      'function select(values: string[]){ return values.toSorted((a,b)=>new Intl.Collator("en", {numeric:true}).compare(a,b)) }',
      ['a2', 'b', 'a12', 'a1'],
    ],
    [
      'function select(values: number[]){const result=[];for(const n of values){ result.push(new Intl.PluralRules("en").select(n)) } return result }',
      [0, 1, 2, 3],
    ],
  ];
  for (const [text, input] of examples) {
    const after = differential(text, [[input], [[]]]);
    assert.ok(after.includes('??='));
  }
  const invalid =
    'function select(values: number[]){return values.map(value=>new Intl.NumberFormat("%%%").format(value))}';
  differential(invalid, [[[]], [[1]]]);
});
test('a first-match join preserves duplicates, missing keys, NaN and signed zero', () => {
  const src = `function select(ids:readonly number[], rows:ReadonlyArray<{id:number,name:string}>){
   return ids.map(id=>rows.find(row=>row.id === id)?.name ?? "missing")
 }`;
  const custom = [{ id: 2, name: 'beta' }];
  custom.find = (predicate) => ({ id: 9, name: 'override' });
  const inherited = Object.create({ id: 7, name: 'seven' });
  const cases = [
    [[], []],
    [
      [NaN, -0, 0, 9, 10],
      [
        { id: NaN, name: 'nan' },
        { id: 0, name: 'zero' },
        { id: -0, name: 'other' },
        { id: 9, name: 'nine' },
      ],
    ],
    [[7], [inherited]],
    [[1, 2], custom],
    [[1], [{ id: 1, name: 'ok' }, ,]],
    [[1], [,]],
    [
      [8],
      [
        {
          get id() {
            throw new Error('test getter');
          },
        },
      ],
    ],
  ];
  for (let length = 0; length < 50; length++) {
    const rows = Array.from({ length }, (_, i) => ({ id: i % 9, name: 'row ' + i }));
    cases.push([Array.from({ length: 11 }, (_, i) => (i + length) % 11), rows]);
  }
  const after = differential(src, cases);
  assert.match(after, /new Map/);
  const reverse =
    'const select = (requests:readonly {key:string}[], items:readonly {key:string}[]) => requests.map(x => items.find(i=>x.key===i.key))';
  const first = { key: 'a' },
    second = { key: 'a' };
  const alt = differential(reverse, [
    [
      [{ key: 'a' }, { key: 'b' }],
      [first, second],
    ],
  ]);
  assert.equal(executable(alt, 'select')([{ key: 'a' }], [first, second])[0], first);
});
test('joins reject non-strict comparison, shadowing, side effects and partial predicates', () => {
  for (const item of [
    'x => x.id == k',
    'k => k.id === k.other',
    'x => x.id === k && x.active',
    'x => x.id === next(k)',
    '(x,i) => x.id === i',
    'x=>x["id"]===k',
  ]) {
    assert.equal(
      rewrite(
        'function select(ids: readonly number[], items:readonly Item[]){return ids.map(k=>items.find(' +
          item +
          '))}',
      ),
      undefined,
      item,
    );
  }
  assert.equal(
    rewrite(
      'function select(ids:number[],items:readonly Item[]){return ids.map(k=>items.find(x=>x.id===k))}',
    ),
    undefined,
  );
  assert.equal(
    rewrite(
      'function select(ids:number[],items:readonly number[]){doIt();return ids.filter(k=>items.includes(k))}',
    ),
    undefined,
  );
});
test('a grouped join preserves strict keys, order, references and fresh independent arrays', () => {
  const text =
    'export function select(ids:readonly number[], entries:readonly Row[]){return ids.map(id=>entries.filter(row=>row.authorId===id))}';
  const a = { authorId: 7, name: 'first' },
    b = { authorId: 7, name: 'next' },
    nan = { authorId: NaN };
  const items = [a, { authorId: -0 }, b, nan, { authorId: 0 }];
  const keys = [7, 0, 9, 7, NaN, 9, -0];
  const alt = differential(text, [
    [[], []],
    [keys, []],
    [keys, items],
    [[1], new Array(4)],
    [[2], [null]],
    [[7, 7], Object.freeze([a, b])],
    [[undefined], [{}, { authorId: undefined }]],
    [keys, [a, ...items, b]],
    [[Infinity, -Infinity], [{ authorId: Infinity }]],
    ...Array.from({ length: 35 }, (_, i) => [
      Array.from({ length: i }, (_, n) => n % 15),
      Array.from({ length: i * 5 }, (_, n) => ({ authorId: (n * 7) % 13, sequence: n })),
    ]),
  ]);
  assert.equal(rewrite(text).rule.id, 'group-join');
  const output = executable(alt, 'select')(keys, items);
  assert.equal(output[0][0], a);
  assert.equal(output[0][1], b);
  assert.notEqual(output[0], output[3]);
  assert.notEqual(output[2], output[5]);
  output[0].pop();
  assert.equal(output[3].length, 2);
  assert.equal(items.length, 5);
  assert.equal(output[4].length, 0);
  const reverse =
    'const select=(users:ReadonlyArray<User>, posts: readonly Post[])=>users.map(u=>posts.filter(p=>u.id===p.user))';
  differential(reverse, [
    [
      [{ id: 1 }, { id: 2 }, { id: 1 }],
      [{ user: 2 }, { user: 1 }, { user: 2 }],
    ],
  ]);
});

test('grouped joins leave custom arrays and getters on their original path', () => {
  const source =
    'const select=(users:readonly User[], posts:readonly Post[])=>users.map(u=>posts.filter(p=>p.user===u.id))';
  const result = executable(rewrite(source).source, 'select');
  const custom = [{ user: 1 }];
  custom.filter = () => ['custom'];
  assert.deepEqual(result([{ id: 1 }, { id: 1 }], custom), [['custom'], ['custom']]);
  let reads = 0;
  const item = {
    get user() {
      reads++;
      return reads;
    },
  };
  const groups = result([{ id: 1 }, { id: 2 }], [item]);
  assert.equal(reads, 2);
  assert.equal(groups[0][0], item);
  assert.equal(groups[1][0], item);
  reads = 0;
  const parent = {
    get id() {
      reads++;
      return reads;
    },
  };
  assert.equal(result([parent], [{ user: 1 }, { user: 2 }])[0].length, 2);
  assert.equal(reads, 2);
  let times = 0;
  const data = [];
  Object.defineProperty(data, 0, {
    get() {
      times++;
      return { user: 1 };
    },
  });
  result([{ id: 1 }, { id: 1 }], data);
  assert.equal(times, 2);
  class Parts extends Array {}
  const derived = result([{ id: 1 }], new Parts({ user: 1 }));
  assert.ok(derived[0] instanceof Parts);
});

test('grouped joins reject mutations, non-equality, shadowed names and other callbacks', () => {
  const src =
    'const select=(users:readonly User[], posts:readonly Post[])=>users.map(u=>posts.filter(p=>p.user===u.id))';
  for (const s of [
    src.replace('===', '=='),
    src.replace('===', '!=='),
    src.replace('p.user', 'p.getUser()'),
    src.replace('u.id', 'u.id && p.visible'),
    src.replace('readonly Post[]', 'Post[]'),
    src.replace('p=>', 'async p=>'),
    src.replace('users.map', 'users.flatMap'),
    src.replace('u.id', 'update(u)'),
    src.replace('u.id', 'u[key]'),
    'const Map = WeakMap; ' + src,
  ])
    assert.equal(rewrite(s), undefined, s);
});
test('split remainder preserves empty fields, newlines, further separators and custom implementations', () => {
  const values = [
    '',
    ':',
    ':first',
    'left:',
    'no delimiter',
    '::',
    ' left : value: with colon',
    'x:\n\n',
    'x:\0',
    'x:🙂',
    'x:\ud800',
    new String('boxed:value'),
    { split: () => ['custom'] },
    null,
  ];
  const spec =
    'const divide=/:([^]+)/; function select(list:string[]){return list.map(text=>{ const parts=text.split(divide); return parts; })}';
  for (const pattern of ['/:([^]+)/', '/:([\\s\\S]*)/', '/:([\\S\\s]+)/g', '/:(.*)/s', '/:(.+)/s']) {
    const source = spec.replace('/:([^]+)/', pattern);
    const patch = rewrite(source);
    assert.equal(patch?.rule.id, 'split-remainder', source);
    const code = differential(
      source,
      values.map((text) => [[text]]),
    );
    assert.match(code, /\.indexOf\(':'\)/);
  }
  const rows = ['a:b:c', 'd:e', '::', 'x:', 'missing'];
  const multi =
    'function select(rows:string[]){const result=[];for(const row of rows){const pair=row.split(/:([^]+)/);result.push(pair)}return result}';
  differential(multi, [[rows]]);
  const css = `const delimiter = /:([^]+)/
function select(values: string[]) {
  const result: Record<string,string> = {}
  values.forEach(item => {
    if (item) {
      const pair = item.split(delimiter)
      if (pair.length > 1) result[pair[0].trim()] = pair[1].trim()
    }
  })
  return result
}`;
  const text = differential(css, [[rows], [['a:a', 'b:  2:3', 'a: c']]], 'select', 2);
  assert.match(text, /separatorIndex/);
});
test('literal split rule leaves complex or observable regular expressions untouched', () => {
  const src =
    'const re=/:([^]+)/;function select(items:string[]){return items.map(item=>{const pair=item.split(re);return pair})}';
  for (const re of [
    '/:/',
    '/:(.*)/',
    '/:([^]+?)/',
    '/:([^]+)/i',
    '/::([^]+)/',
    '/:(.+)/',
    '/:([^]+)$/',
    '/(:)([^]+)/',
    '/.([^]+)/',
  ]) {
    assert.equal(rewrite(src.replace('/:([^]+)/', re)), undefined, re);
  }
  for (const s of [
    src.replace('split(re)', 'split(re,2)'),
    src.replace('const re', 'let re'),
    src.replace('return pair', 'return RegExp.$1'),
    src.replace('return pair', 'return re.test(item)'),
    src.replace('item.split', 'item.toString().split'),
    src.replace('return pair', 'item=pair[1];return pair'),
    src.replace('const re', 'export const re'),
    'function select(item:string){const parts=item.split(/:([^]+)/);return parts}',
  ])
    assert.equal(rewrite(s), undefined, s);
});

const pairSource = `export function select(text: string) {
  const values: Record<string, string> = {}
  text.split('&').forEach(row => {
    const pair = row.split('=')
    if (pair.length > 1) values[pair[0].trim()] = pair[1]
  })
  return values
}`;

test('a fused key-value parser preserves two-field splits, duplicate keys and custom receivers', () => {
  const inputs = [
    '',
    '&',
    'a',
    'a=',
    '=b',
    ' k=1&k=2=3&y= z ',
    'x=1&&x=2&',
    'x=😀&a=東京',
    '__proto__=x&constructor=y',
    null,
    3,
  ];
  const src = differential(
    pairSource,
    inputs.map((x) => [x]),
  );
  assert.equal(rewrite(pairSource).rule.id, 'parse-pairs');
  assert.match(src, /nextIndex/);
  const object = { split: () => ['k=1', 'z=3=4'] };
  assert.deepEqual(executable(src, 'select')(object), { k: '1', z: '3' });
  const js = pairSource.replace(': string', '').replace(': Record<string, string>', '');
  assert.equal(rewrite(js, 'select', 1, 'dict.js').rule.id, 'parse-pairs');
  assert.equal(
    rewrite(pairSource.replaceAll('\n', '\r\n')).source.replaceAll('\r\n', '').includes('\n'),
    false,
  );
});

const nestedPairs = String.raw`const fields = /,(?![^(]*\))/g
const rest = /=([\s\S]+)/
export function select(source: string) {
  const dict: Record<string, string> = {}
  source.replace(/#[^\n]*/g,'').split(fields).forEach(token=>{
    if(token){
      const parts=token.split(rest)
      parts.length>1 && (dict[parts[0].trim()]=parts[1].trim())
    }
  })
  return dict
}`;

test('nested separators keep the original parser and run the receiver expression only once', () => {
  let seed = 3617;
  const rand = (n) => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed % n;
  };
  const alphabet = [
    'a',
    'b',
    '=',
    ',',
    ' ',
    '\r\n',
    '\u0000',
    '東京',
    '\ud800',
    ')',
    '(',
    '#',
    '\n',
    '=',
    ',',
  ];
  const inputs = ['', 'a=b=c,x=y', 'x=fn(a,b), y=(', 'a=,b==', '=1,=2', 'k=1#x,\n,b=2', 'foo,bar=8)'];
  for (let i = 0; i < 3500; i++)
    inputs.push(Array.from({ length: rand(90) }, () => alphabet[rand(alphabet.length)]).join(''));
  const src = differential(
    nestedPairs,
    inputs.map((x) => [x]),
    'select',
    3,
  );
  assert.match(src, /preparedText/);
  assert.equal(rewrite(nestedPairs, 'select', 3).rule.id, 'parse-pairs');
  let count = 0;
  const read = executable(src, 'select');
  const obj = {
    replace: () => {
      count++;
      return 'k=fn(1,2),z=3';
    },
  };
  assert.deepEqual(read(obj), { k: 'fn(1,2)', z: '3' });
  assert.equal(count, 1);
});

test('the fused parser rejects observable callbacks, extra arguments and unproven separators', () => {
  for (const code of [
    pairSource.replace('forEach(row =>', 'forEach(async row =>'),
    pairSource.replace('const pair =', 'log(row); const pair ='),
    pairSource.replace('pair.length > 1', 'pair.length === 2'),
    pairSource.replace('pair[1]', 'pair[2]'),
    pairSource.replace('pair[1]', 'pair[1].toUpperCase()'),
    pairSource.replace("split('&')", "split('&', 2)"),
    pairSource.replace("split('=')", "split('=', 1)"),
    pairSource.replace("split('=')", 'split(/(=)/)'),
    pairSource.replace("split('&')", "split('')"),
    pairSource.replace('return values', 'return RegExp.$1'),
    pairSource.replace('= {}', '= {last: ""}'),
    pairSource.replace('row =>', '(row,index) =>'),
    pairSource.replace('const pair', 'let pair'),
    pairSource.replace('values[pair[0].trim()]', 'values[pair[0].toLowerCase()]'),
    pairSource.replace("split('&')", 'split(/&(?=x)/)'),
    pairSource.replace('pair.length > 1', 'pair.length >= 1'),
  ])
    assert.equal(rewrite(code), undefined, code);
});

test('a pattern or locale held in a const, and the less common array methods, are reused too', () => {
  for (const [source, input] of [
    [
      'const source = "^a+"; function select(values: string[]){ return values.map(v=>new RegExp(source).test(v)); }',
      ['a', 'b', 'aa'],
    ],
    [
      'function select(values: number[]){ const locale = "it-IT"; return values.map(v=>new Intl.NumberFormat(locale).format(v)); }',
      [1234.5, 0],
    ],
    [
      'function select(values: string[]){ return values.findLast(v=>new RegExp("a").test(v)); }',
      ['ab', 'x', 'ca', 'z'],
    ],
    [
      'function select(values: string[]){ return values.reduceRight((n: number, v)=>new RegExp("a").test(v) ? n + 1 : n, 0); }',
      ['ab', 'x'],
    ],
  ]) {
    // The outer const is part of the program around the function.
    const line = 1;
    const candidate = rewrite(source, 'select', line);
    assert.equal(candidate?.rule.id, 'reuse-constructor', source);
    assert.deepEqual(executable(candidate.source, 'select')(input), executable(source, 'select')(input));
  }
  for (const source of [
    // The value can change, or is not one literal.
    'let source = "^a"; function select(values: string[]){ return values.map(v=>new RegExp(source).test(v)); }',
    'const options = { style: "percent" }; function select(values: number[]){ return values.map(v=>new Intl.NumberFormat("en", options).format(v)); }',
    'const flags = "g"; function select(values: string[]){ return values.map(v=>new RegExp("a", flags).test(v)); }',
    'const source = "a"; function select(values: string[], source: string){ return values.map(v=>new RegExp(source).test(v)); }',
  ])
    assert.equal(rewrite(source, 'select', 1), undefined, source);
});
