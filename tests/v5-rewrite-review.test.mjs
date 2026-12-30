import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import { collectionRule } from '../dist/calls/collection-rules.js';
import { indexedCollection } from '../dist/collections.js';
import { transformPython } from '../dist/python/index.js';
import { transform } from '../dist/ts/rewrites.js';

const focus = (file) => ({ file, name: 'work', line: 1 });

test('Rust distinct preserves trait dispatch on the original Vec', () => {
  const source = `fn work(ids: &[u8]) -> usize {
    let mut seen = Vec::new();
    for x in ids {
        if !seen.contains(x) {
            seen.push(*x);
        }
    }
    seen.len()
}`;
  // Vec resolves this trait method before dereferencing to the slice.
  // On [1, 1, 2] the original count is zero, a byte index would return two.
  const custom =
    source +
    `
trait Custom { fn contains(&self, x: &u8) -> bool; }
impl Custom for Vec<u8> { fn contains(&self, _: &u8) -> bool { true } }
`;
  const symbol = focus('lib.rs');
  assert.equal(collectionRule(source, symbol)?.rule.id, 'rust-distinct-count');
  assert.equal(collectionRule(custom, symbol), undefined);
  assert.equal(indexedCollection(custom, { focus: { ...symbol, name: '[workload]' } }), undefined);
});

test('membership preserves observable Array, Set and Number method overrides', () => {
  const unique =
    'function work(items){const seen=[];for(const x of items){if(!seen.includes(x))seen.push(x)}return seen}';
  const lookup = 'function work(items){const seen=[NaN,1];return items.map(x=>seen.indexOf(x)>=0)}';
  const symbol = focus('lib.js');
  for (const fn of [unique, lookup]) assert.equal(transform(fn, symbol)?.rule.id, 'membership');
  for (const [prefix, fn, expected] of [
    ['Array.prototype.includes=function(){return true};', unique, []],
    ['Set.prototype.has=function(){return true};', unique, [1, 2]],
    ['globalThis.Set=class {has(){return true}};', unique, [1, 2]],
    ['Number.isNaN=()=>false;', lookup, [false, true, false]],
    ['globalThis.Number.isNaN=()=>false;', lookup, [false, true, false]],
    ['Array.prototype.filter=()=>[];', lookup, [false, true, false]],
  ]) {
    const source = prefix + fn;
    const call = fn === unique ? 'work([1,1,2])' : 'work([NaN,1,2])';
    const run = (text) => [...runInNewContext(text + ';' + call)];
    assert.deepEqual(run(source), expected, prefix);
    const candidate = transform(source, symbol);
    if (candidate) assert.deepEqual(run(candidate.source), expected, prefix);
  }
});

test('split preserves observable RegExp captures and reads a dynamic receiver only once', () => {
  const cases = [
    [
      'const R=RegExp;function work(items){return items.map(item=>{const pair=item.split(/:([^]+)/);return [pair,R.$1];})}',
      'work(["x:y"])',
      [[['x', 'y', ''], 'y']],
    ],
    [
      'function work(items){let item="M:N";with(items){for(const x of [0]){const pair=item.split(/:([^]+)/);return pair}}}',
      'work({i:0,get item(){return this.i++ ? "C:D" : "A:B"}})',
      ['A', 'B', ''],
    ],
  ];
  for (const [source, call, expected] of cases) {
    const run = (text) => structuredClone(runInNewContext(text + ';' + call));
    assert.deepEqual(run(source), expected);
    const candidate = transform(source, focus('lib.js'));
    if (candidate) assert.deepEqual(run(candidate.source), expected);
  }
});

test('Python streaming cannot turn an inner StopIteration into RuntimeError', async (t) => {
  const python = ['python', 'python3'].find(
    (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
  );
  if (!python) return t.skip('requires Python');
  const run = (text) => {
    const probe = 'try: print(work(iter([3])))\nexcept Exception as error: print(type(error).__name__)';
    const result = spawnSync(python, ['-I', '-S', '-'], { input: text + probe, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim();
  };
  const rewrite = (source) => transformPython(source, focus('lib.py'), { id: 'python-stream', line: 2 });
  assert.ok(await rewrite('def work(n):\n    return sum([i for i in range(n)])\n'));
  for (const inner of ['sum', 'max']) {
    const source = `def work(n):\n    return sum([${inner}(range(next(n))) for i in range(2)])\n`;
    assert.equal(run(source), 'StopIteration');
    assert.equal(run(source.replace('[', '').replace(']', '')), 'RuntimeError');
    const candidate = await rewrite(source);
    if (candidate) assert.equal(run(candidate), 'StopIteration', inner);
  }
});
