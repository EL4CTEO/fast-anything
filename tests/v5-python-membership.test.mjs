import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'wins-python-'));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const symbol = { file: 'choices.py', line: 1, name: 'select' };
async function catalog(sources) {
  const hot = sources.map((text, index) => {
    const file = 'case' + index + '.py';
    writeFileSync(join(root, file), text);
    return { symbol: { ...symbol, file }, known: true, self: 1, sampled: true };
  });
  await catalogPython({ hot }, root);
  return hot.map((h) => h.rewrites ?? []);
}

function run(text, probes) {
  return execFileSync(python, ['-I', '-S', '-B', '-bb', '-X', 'utf8', '-'], {
    input: text + '\n' + probes,
    encoding: 'utf8',
    timeout: 5000,
  });
}
const comprehension = `def select(queries, allowed):
    return [x for x in queries if x in allowed]
`;
const loop = `def select(queries, allowed):
    result = []
    for x in queries:
        if x in allowed:
            result.append(x)
    return result
`;
const probes = String.raw`
import random
log = []
class Odd(list):
    def __iter__(self):
        log.append('iterator')
        return super().__iter__()
    def __contains__(self, value):
        log.append('membership')
        return True
class Custom(int):
    def __hash__(self): raise AssertionError('hashed user value')
    def __eq__(self, other):
        log.append('custom')
        return other == 42
def stream():
    for item in [1, 2, 1]:
        log.append(item)
        yield item
def show(keys, allowed):
    log.clear()
    try:
        values = select(keys, allowed)
        print(values)
        if type(values) is list and (type(keys) is list or type(keys) is tuple):
            print([next(i for i, original in enumerate(keys) if original is key) for key in values])
    except Exception as exc:
        print(type(exc).__name__, exc)
    print(log)
for keys, allowed in [
    ([1, 2, 3, 1, 1], (3, 1)), (('a', 'b', 'a', 'c'), ['c', 'a', 'a']),
    ([''.join(['k','ey']), ''.join(['ke','y'])], ['key']), ([2**72, 0, '0', -1], [0, 2**72]),
    ([], None), ([0], None), ([], []), ([1], []), ([False, True], [0, 1]),
    ([[1], [2]], [[1]]), ([42], [Custom(1)]), ([Custom(1)], [42]),
    ([1, 2], Odd([1])), (Odd([1, 2]), [1]), (stream(), [1]),
    ([1, 2, 1], stream()), ([b'a'], ['a']), (['a'], [b'a']), (['a'], 'ab')
]:
    show(keys, allowed)
rng = random.Random(217)
for _ in range(160):
    pool = [0, 1, -1, 2**61-1, 2*(2**61-1), 'a', 'A', '1', 'é', 'e\u0301', '\ud800']
    show(rng.choices(pool, k=rng.randrange(18)), tuple(rng.choices(pool, k=rng.randrange(11))))
`;

check('parameter membership retains ordered probes, nested identity and fallback behavior', async () => {
  const sources = [comprehension, loop].flatMap((source) => [
    source,
    source.replace('x in allowed', 'x not in allowed'),
  ]);
  const offered = await catalog(sources);
  for (const [i, source] of sources.entries()) {
    const [rule] = offered[i];
    assert.equal(rule?.id, 'python-filter', source);
    assert.equal(rule.strategy, 'algorithm');
    const changed = await transformPython(source, symbol, rule);
    assert.ok(changed && changed.includes('set(allowed)'), source);
    assert.equal(run(changed, probes), run(source, probes), changed);
    assert.equal(await transformPython(changed, symbol, rule), undefined);
    assert.equal(await transformPython(source, symbol, { ...rule, line: 99 }), undefined);
  }
});

check(
  'an exact integer or string list uses the index and other cases keep the original collection',
  async () => {
    const [[rule]] = await catalog([comprehension]);
    assert.ok(rule);
    const changed = await transformPython(comprehension, symbol, rule);
    const trace = `
import sys
observed = []
def inspect(frame, event, result):
    if event == 'return' and frame.f_code is select.__code__:
        observed.append(type(frame.f_locals['_fa_index']).__name__)
sys.setprofile(inspect)
select([1, 1, 2], [1])
select(('one', 'two'), ('two',))
select([1.5], [1])
select([[1]], [[1]])
select(iter([1, 1]), [1])
sys.setprofile(None)
print(observed)
`;
    assert.equal(run(changed, trace).trim(), "['set', 'set', 'list', 'list', 'list']");
  },
);

check(
  'preserves bytes around multiline expressions, comments, docstrings and Unicode identifiers',
  async () => {
    const source =
      '\ufeff' +
      `def select(queries, allowed):
    """Filtra città."""
    return [città for città in queries
            if città not in allowed]  # ordered

def adjacent(): return '雪'
`.replaceAll('\n', '\r\n');
    const [[rule]] = await catalog([source]);
    assert.equal(rule?.line, 4);
    const changed = await transformPython(source, symbol, rule);
    assert.ok(changed.startsWith(source.slice(0, source.indexOf('    return'))));
    assert.ok(
      changed.endsWith(
        source.slice(source.indexOf('    return')).replace('not in allowed', 'not in _fa_index'),
      ),
    );
    assert.ok(!changed.replaceAll('\r\n', '').includes('\n'));
  },
);

check('rejects uncertain binding, callback, comprehension, and iterator shapes', async () => {
  const bad = [
    comprehension.replace('queries, allowed', 'queries'),
    comprehension.replace('queries, allowed', 'queries, allowed, set'),
    comprehension.replace('queries, allowed', 'queries, allowed, _fa_index'),
    comprehension.replace('[x for', '[record(x) for'),
    comprehension.replace('in queries', 'in list(queries)'),
    comprehension.replace('in queries', 'in queries for y in queries'),
    comprehension.replace('x in allowed', 'x in allowed if visible(x)'),
    comprehension.replace('x in allowed', 'x in allowed and visible(x)'),
    comprehension.replace('x in allowed', 'x in allowed.items()'),
    comprehension.replace('x in allowed', 'x in queries'),
    comprehension.replace('for x in', 'for allowed in'),
    comprehension.replaceAll('allowed', '__keys'),
    loop.replace('result.append(x)', 'result.append(x); log(x)'),
    loop.replace('result.append(x)', 'result.append(transform(x))'),
    loop.replace('result = []', 'result = external'),
    loop.replace('result = []', 'result = []; save(result)'),
    loop.replace('return result', 'return result[:]'),
    loop.replace('return result', 'else: result.clear()\n    return result'),
    loop.replace('x in allowed', 'x in allowed or log(x)'),
    loop.replace('for x in queries:', 'allowed = external\n    for x in queries:'),
    loop.replaceAll('queries', 'result'),
    loop.replaceAll('result', '__result'),
    loop.replaceAll('x', 'result'),
    comprehension + 'import builtins\n',
    comprehension + 'from things import *\n',
    ...['all', 'type', 'int', 'str', 'list', 'tuple', 'set', '_fa_value'].map(
      (name) => loop + name + ' = custom\n',
    ),
  ];
  const offered = await catalog([...bad, loop]);
  assert.equal(offered.pop()[0]?.id, 'python-filter');
  for (const [i, choices] of offered.entries()) assert.deepEqual(choices, [], bad[i]);
});
