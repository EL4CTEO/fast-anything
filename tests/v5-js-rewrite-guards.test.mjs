import { test } from 'node:test';
import assert from 'node:assert/strict';
import { runInNewContext } from 'node:vm';
import { transform } from '../dist/ts/rewrites.js';

const focus = { file: 'lib.js', name: 'work', line: 1 };
const remainder =
  'function work(items) {return items.map(item => {const pair = item.split(mark); return pair;});}';
const pairs =
  'function work(text){const out={};text.split(rows).forEach(row=>{const p=row.split(mark); if (p.length>1) out[p[0]]=p[1]});return out}';
const guarded = pairs
  .replace('=>{const p', '=>{if(row){const p')
  .replace('});return out', '}});return out');
function evaluate(source) {
  try {
    return JSON.stringify(runInNewContext(source + ';result'));
  } catch (e) {
    return e.name + ': ' + e.message;
  }
}
test('inlined separators keep module initialization errors and ignore unvisited rows', () => {
  const rows = "const rows=';';";
  const mark = 'const mark=/:([^]+)/;';
  for (const [fn, expression, before, after, expected] of [
    [remainder, 'work(["x:y"])', '', mark, "ReferenceError: Cannot access 'mark' before initialization"],
    [remainder, 'work([])', '', mark, '[]'],
    [remainder, 'work(["x:y"])', mark, '', '[["x","y",""]]'],
    [pairs, 'work("x:y")', mark, rows, "ReferenceError: Cannot access 'rows' before initialization"],
    [pairs, 'work("")', rows, mark, "ReferenceError: Cannot access 'mark' before initialization"],
    [guarded, 'work(";;")', rows, mark, '{}'],
    [guarded, 'work(";x:y")', rows, mark, "ReferenceError: Cannot access 'mark' before initialization"],
    [guarded, 'work(";x:y")', rows + mark, '', '{"x":"y"}'],
  ]) {
    const source = before + 'const result=' + expression + ';' + after + fn;
    const candidate = transform(source, focus);
    assert.equal(candidate?.rule.id, fn === remainder ? 'split-remainder' : 'parse-pairs', source);
    assert.equal(evaluate(source), expected);
    assert.equal(evaluate(candidate.source), expected);
  }
});
test('split fast paths decline visible changes to built-in methods', () => {
  const overrides = [
    'String.prototype.split = function(){return ["custom","value"]};',
    'RegExp.prototype[Symbol.split] = function(){return ["custom","value"]};',
  ];
  for (const prefix of overrides)
    for (const fn of [remainder, pairs]) {
      const source = prefix + "const rows=';';const mark=/:([^]+)/;" + fn;
      assert.equal(transform(source, focus), undefined, source);
    }
});

test('returned arrays can be changed before suspended or retained callbacks use them', async () => {
  const callback =
    'function work(items){const seen=[];items.forEach(item=>{if(!seen.includes(item))seen.push(item)});return seen}';
  const deferred = callback.replace('item=>{', 'async item=>{await 0;');
  const get = (source) => runInNewContext(source + ';work');
  let saved;
  const fromCustom = get(callback)({
    forEach(cb) {
      saved = cb;
    },
  });
  fromCustom.push(1);
  saved(1);
  assert.deepEqual([...fromCustom], [1]);
  const fromAsync = get(deferred)([1]);
  fromAsync.push(1);
  await Promise.resolve();
  assert.deepEqual([...fromAsync], [1]);
  for (const source of [callback, deferred]) assert.equal(transform(source, focus), undefined);
});

test('direct eval and with can reach local membership arrays without explicit binding references', () => {
  const loop =
    'function work(items){const seen=[];for(const x of items){if(!seen.includes(x)) seen.push(x);}return seen}';
  const positive = transform(loop, focus);
  assert.equal(positive?.rule.id, 'membership');
  for (const src of [loop, positive.source]) {
    const values = runInNewContext(src + ';work([1,1,-0,0,NaN,NaN])');
    assert.deepEqual([...values], [1, -0, NaN]);
  }
  const dynamic = loop.replace('for(', 'eval("seen.push(1)");for(');
  const scope = loop.replace('for(', 'with({seen:[1]}) for(');
  assert.deepEqual([...runInNewContext(dynamic + ';work([1,2])')], [1, 2]);
  assert.deepEqual([...runInNewContext(scope + ';work([1,2])')], []);
  for (const source of [dynamic, scope]) assert.equal(transform(source, focus), undefined);
});
