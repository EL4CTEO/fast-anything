import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { NodePath } from '@babel/traverse';
import { recipe } from '../dist/recipes.js';
import { catalog, transform } from '../dist/ts/rewrites.js';

const symbol = { file: 'decode.js', name: 'decode', line: 1 };
const jsx = String.raw`function decode(text, seen) {
  return text.replaceAll(/&(?:[a-z]+|#\d+);/g, (entity) => {
    seen.push(entity);
    if (entity === '&bad;') throw new RangeError(entity);
    return entity === '&amp;' ? '&' : entity;
  });
}`;

function pair(source, target = symbol) {
  const result = transform(source, target);
  assert.equal(result?.rule.id, 'skip-replacement');
  assert.equal(result.rule.strategy, 'algorithm');
  assert.equal(transform(result.source, target), undefined);
  const compile = (text) =>
    Function(
      '"use strict"; ' +
        (target.file.endsWith('.ts') ? stripTypeScriptTypes(text) : text) +
        '\nreturn decode;',
    )();
  return [compile(source), compile(result.source)];
}

function run(fn, input) {
  const seen = [];
  /s(eed)/.exec('seed');
  let value;
  try {
    value = fn(input, seen);
  } catch (error) {
    value = [error.name, error.message];
  }
  return { value, seen, match: RegExp.lastMatch, group: RegExp.$1 };
}

test('entity replacement avoids absent markers and preserves callbacks, exceptions and RegExp state', () => {
  const [before, after] = pair(jsx);
  assert.match(transform(jsx, symbol).source, /text\.indexOf\(['"]&['"]\)/);
  const parts = ['', 'plain', '\0', '\n', '\ud800', '🍉', '&', '&amp;', '&bad;', '&#65;', '&n;o;'];
  for (const a of parts) {
    for (const b of parts) assert.deepEqual(run(after, a + b), run(before, a + b));
  }
  for (const value of [null, undefined, {}, new String('x'), 0]) {
    assert.deepEqual(run(after, value), run(before, value));
  }
  const receiver = {
    replaceAll(pattern, callback) {
      assert.equal(this, receiver);
      assert.equal(arguments.length, 2);
      assert.ok(pattern.global);
      return callback('&amp;');
    },
    get indexOf() {
      throw new Error('must not inspect a custom receiver');
    },
  };
  assert.deepEqual(run(after, receiver), run(before, receiver));
});

test('shadowed globals, custom getters and replacement templates keep their behavior', () => {
  const [before, after] = pair(`function decode(text, seen) {
    const String = null, RegExp = null, Symbol = null, Object = null;
    return text.replace(/&([a-z]+);/g, function(match, word) {
      seen.push(match, word);
      return word;
    });
  }`);
  const effects = (fn) => {
    const events = [];
    const object = {
      get indexOf() {
        throw new Error('unexpected lookup');
      },
      get replace() {
        events.push('get');
        return function (pattern, callback) {
          events.push(this === object, pattern.source, pattern.lastIndex, arguments.length);
          pattern.lastIndex = 5;
          return callback('&foo;', 'foo');
        };
      },
    };
    return [run(fn, object), run(fn, object), events];
  };
  assert.deepEqual(effects(after), effects(before));
  const [original, edited] = pair(
    'function decode(text) { return text.replaceAll(/&(?<name>[a-z]+);/g, "$$:$1:$<name>:$&"); }',
  );
  for (const input of ['plain', '&&', '&a;,&b;', '\u0000&abc;']) {
    assert.deepEqual(run(after, input), run(before, input));
    assert.deepEqual(run(edited, input), run(original, input));
  }
});

test('visible method changes through aliases rule out skipping the call', () => {
  for (const mutation of [
    'const Ctor = String; Ctor[`prototype`].replaceAll = patch;',
    'const key = `proto\\u0074ype`; Reflect.get(RegExp, key).exec = patch;',
    'Object.assign(Reflect.get(String, `prototype`), overrides);',
    'const proto = getPrototype(); proto.replaceAll = patch;',
    'proto["indexOf"] = patch;',
    'delete proto.exec;',
    'Reflect.set(proto, "replaceAll", patch);',
    'Object.defineProperty(proto, "exec", descriptor);',
    'Object.assign(proto, { replaceAll() { return "patched"; } });',
    'Object.defineProperties(proto, { replaceAll: { value: patch } });',
    'proto.__defineGetter__("replaceAll", () => patch);',
    'const key = "replaceAll"; proto[key] = patch;',
    'const symbols = Symbol; proto[symbols.replace] = patch;',
  ]) {
    assert.equal(transform(jsx + '\n' + mutation, symbol), undefined, mutation);
  }
});

test('YAML separators, escaped punctuation and CRLF replacement work on TypeScript strings', () => {
  for (const literal of [String.raw`/_/g`, String.raw`/\\(.)/g`, String.raw`/\r\n?/g`, String.raw`/\?/g`]) {
    const source = `function decode(input: string) {\r\n  return input.replace(${literal}, '$1');\r\n}`;
    const [before, after] = pair(source, { ...symbol, file: 'decode.ts' });
    for (const s of ['0', '1_000', '0xFF', 'a\\b', 'x\ry\r\n', '?', '😀']) {
      assert.deepEqual(run(after, s), run(before, s));
    }
  }
});

test('preserves diagnostics when an unexpected replacement result is consumed', () => {
  // V8 names the expression in the error. A conditional would change a
  // caller-visible "text.replace(...)" into "(intermediate value)".
  for (const body of [
    'const { value } = CALL; return value;',
    'let value; ({value} = CALL); return value;',
    'const { values: [value] = CALL } = {}; return value;',
    'return [...CALL];',
    'return Math.max(...(CALL ?? null));',
    'for (const value of CALL) return value;',
    'yield* CALL;',
    'return CALL();',
    'return CALL?.trim();',
    'return (CALL ?? null)();',
    'return new (CALL)();',
    'return CALL`tag`;',
  ]) {
    const star = body.startsWith('yield') ? '*' : '';
    const source = `function${star} decode(text) { ${body.replace('CALL', 'text.replace(/a/g, "")')} }`;
    assert.equal(transform(source, symbol), undefined, source);
  }
});

test('no rewrite when the marker is optional, a receiver can change or an argument has effects', () => {
  const source = (expr) => 'function decode(text) { return ' + expr + '; }';
  for (const pattern of [
    '/a|b/g',
    '/a(?:b|c)|d/g',
    '/a[()]|b/g',
    '/a?/g',
    '/a*/g',
    '/a{0,3}/g',
    '/[a]/g',
    '/./g',
    '/^a/g',
    '/a/gi',
    '/a/gy',
    '/a/u',
    '/a/',
    String.raw`/\w/g`,
    String.raw`/\x26/g`,
    String.raw`/\b/g`,
    String.raw`/\u0061/g`,
  ])
    assert.equal(transform(source(`text.replace(${pattern}, '')`), symbol), undefined, pattern);
  for (const input of [
    source("text.replace(shared, '')"),
    source('text.replace(/a/g, build())'),
    source('text.replace(/a/g, table.next)'),
    source("text.replace(/a/g, '', log())"),
    source("read().replace(/a/g, '')"),
    source("text.value.replace(/a/g, '')"),
    source("text?.replace(/a/g, '')"),
    source("other.replace(/a/g, '')"),
    jsx + '\nString.prototype.replaceAll = custom;',
    jsx + '\nRegExp.prototype[Symbol.replace] = custom;',
    jsx + '\nString["proto\\u0074ype"].indexOf = custom;',
    jsx + '\neval(code);',
    jsx.replace('return text', 'text = next(); return text'),
    jsx.replace('return text', 'log()\n  text'),
    jsx.replace('return text', 'with (obj) return text'),
  ])
    assert.equal(transform(input, symbol), undefined, input);
  const unknown = jsx.replace('text, seen', 'text: CustomString, seen: string[]');
  assert.equal(transform(unknown, { ...symbol, file: 'decode.ts' }), undefined);
});

test('catalogued replacements retain their address and reject stale edits', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-decode-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const file = join(dir, symbol.file);
  writeFileSync(file, jsx);
  const hot = { symbol, known: true, self: 1 };
  catalog({ hot: [hot], issues: [] }, dir);
  const rewrite = hot.rewrites?.[0];
  assert.equal(rewrite?.id, 'skip-replacement');
  assert.equal(rewrite.line, 2);
  const trial = { focus: symbol, choice: { kind: 'local', rewrite } };
  assert.equal(await recipe(dir, trial), true);
  assert.equal(readFileSync(file, 'utf8'), transform(jsx, symbol).source);
  for (const changed of ['\n' + jsx, jsx.replace('/&', '/&?')]) {
    writeFileSync(file, changed);
    assert.equal(await recipe(dir, trial), false);
    assert.equal(readFileSync(file, 'utf8'), changed);
  }
});

test('catalog avoids repeated scope traversals for parser functions with no possible edit', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-catalog-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const file = 'parser.ts';
  const functions = Array.from(
    { length: 40 },
    (_, i) =>
      `function scan${i}(s: string, n: number) { return token.match(n) && s.charCodeAt(n) === ${i}; }`,
  );
  const source = [
    ...functions,
    '// split, match, new RegExp and includes are words in a comment',
    'function unmeasured(s: string) { return s.split(":")[0] }',
  ].join('\n');
  writeFileSync(join(dir, file), source);
  const hot = functions.map((_, i) => ({
    symbol: { file, name: 'scan' + i, line: i + 1 },
    known: true,
    self: 1,
  }));
  const traversals = t.mock.method(NodePath.prototype, 'traverse');
  catalog({ hot, issues: [] }, dir);
  assert.ok(hot.every((entry) => !entry.rewrites));
  assert.equal(traversals.mock.callCount(), 0);
});

test('scoped edits stay discoverable through the catalog, including escaped and nested syntax', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-catalog-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const file = 'parse.js';
  const cases = [
    String.raw`function pick(rows) { const ids=[]; for (const x of rows) if (!ids.\u0069ncludes(x)) ids.push(x); return ids; }`,
    'function pick(rows, ids) { return rows.some(x => has(ids,x)) } function has(ids,x) { return ids.includes(x) }',
    'function pick(rows, ids) { return rows.map(x => ids.find(y => y.id === x)) }',
    'function pick(rows, ids) { return rows.map(x => ids.filter(y => y.id === x.key)); }',
    'function pick(rows) { let a=[]; for (const x of rows) a=[...a, x]; return a; }',
    'function pick(rows) { let a={}; for (const x of rows) a={ ...a, [x.key]:x }; return a; }',
    'function pick(rows) { return rows.reduce((a,x) => [...a,x], []); }',
    'function pick(rows) { return rows.reduce((a,x) => ({...a, [x.key]:x}), {}); }',
    'function pick(rows) { return rows.reduce((a,x) => ({...a, [x.key]:[...(a[x.key] || []), x]}), {}); }',
    'function pick(rows) { const a=[]; for(const x of rows) a.push(x*15); return a.reduce((x,y)=>x+y, 0); }',
    'function pick(rows) { return rows.toSorted((a,b) => a-b).at(0); }',
    'function pick(rows) { for(const x of rows) if(new RegExp("a").test(x)) return true; }',
    'function pick(rows) { for(const x of rows) log(new Intl.NumberFormat("en").format(x)); }',
    'function pick(a,i,b,j) { while(i<a.length && j<b.length) { if(a[i]===b[j]){i++} j++ } return i; }',
    'function pick(s) { return s.split(":")[0]; }',
    'const pick = s => s.split(":").length;',
    'const obj = { pick(s) { return s.split(":").pop(); } };',
    'function pick(rows) { return rows.map(s => {const a=s.split(/:([^]+)/); return a; }); }',
    'function pick(s) { const a={}; s.split("&").forEach(row=>{ const pair=row.split("="); if(pair.length>1) a[pair[0].trim()]=pair[1]; }); return a; }',
    'function pick(rows) { return rows.map(x => x.split(":")[0]); }',
    'function pick(s) { return s.match(/X+|./g).map(token => { const h=token[0]; if(h==="X") return "z"; return token; }).join("").match(/./g); }',
    'function pick(s) { return s.replace(/_/g, ""); }',
    String.raw`function pick(s) { return s. /* keep */ \u0072eplace(/_/g, ""); }`,
    'function pick(rows) { function add() { let a=[]; for (const x of rows) a=a.concat(x); return a; } return add(); }',
  ];
  for (const source of cases) {
    writeFileSync(join(dir, file), source);
    for (const name of ['pick', '[workload]']) {
      const target = { file, name, line: 1 };
      const direct = transform(source, target);
      assert.ok(direct, source);
      const hot = { symbol: target, known: true, self: 1 };
      catalog({ hot: [hot], issues: [] }, dir);
      assert.deepEqual(hot.rewrites, [direct.rule], source);
    }
  }
});

test('filtering by syntax preserves ambiguous names, method ranges and private names', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-catalog-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const file = 'parser.js';
  const source = [
    'class A { pick(s) { return s.length; } }',
    'class B { pick(s) { return s.split(":").length; } }',
    'class C { #pick(s) { return s.split(":").pop(); } }',
  ].join('\n');
  writeFileSync(join(dir, file), source);
  const hot = [
    ['pick', 0],
    ['A.pick', 1],
    ['B.pick', 2],
    ['C.#pick', 3],
  ].map(([name, line]) => ({ symbol: { file, name, line }, known: true, self: 1 }));
  catalog({ hot, issues: [] }, dir);
  assert.deepEqual(
    hot.map((h) => h.rewrites?.[0]?.id),
    [undefined, undefined, 'split-count', 'split-suffix'],
  );
  for (const h of hot) assert.deepEqual(h.rewrites?.[0], transform(source, h.symbol)?.rule);
});
