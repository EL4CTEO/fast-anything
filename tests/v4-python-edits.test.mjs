import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'fa-python-'));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const target = (name = 'work', line = 1, file = 'lib.py') => ({ file, name, line });
const measured = (symbol = target()) => ({ symbol, sampled: true, known: true, self: 1 });
async function catalog(text, symbol = target()) {
  writeFileSync(join(root, symbol.file), text);
  const hot = [measured(symbol)];
  await catalogPython({ hot }, root);
  return hot[0].rewrites ?? [];
}

// Only these test fixtures are executed. The application analyzer reads ASTs.
function output(source, script) {
  return execFileSync(python, ['-I', '-S', '-X', 'utf8', '-'], {
    input: source + '\n' + script,
    encoding: 'utf8',
    timeout: 5000,
  });
}
async function compare(source, expected, script, symbol = target()) {
  const [rule] = await catalog(source, symbol);
  assert.equal(rule?.id, expected);
  const edited = await transformPython(source, symbol, rule);
  assert.ok(edited && edited !== source);
  assert.equal(output(edited, script), output(source, script), edited);
  return edited;
}

const member = `def work(values, probes):
    allowed = list(values)
    out = []
    for item in probes:
        if item in allowed:
            out.append(item)
    return out
`;
const growth = `def work(values):
    result = []
    for x in values:
        result = result + [x]
    return result
`;
const regex = String.raw`import re
def work(lines):
    out = []
    for line in lines:
        if re.search(r'^\w+$', line):
            out.append(line)
    return out
`;

const unique = `def work(values):
    """Keep the original order."""
    seen = []
    for item in values:
        if item not in seen:
            seen.append(item)
    return seen
`;

const grouped = `def work(authors, posts):
    result = []
    for author in authors:
        matches = []
        for post in posts:
            if post['author_id'] == author['id']:
                matches.append(post)
        result.append(matches)
    return result
`;

check('group join keeps order, duplicates and fresh lists, and falls back for other keys', async () => {
  const probe = `
class Rows(list):
    pass
class Row(dict):
    pass
class Key:
    def __init__(self, value): self.value = value
    def __eq__(self, other):
        print('compare', getattr(other, 'value', other))
        return isinstance(other, Key) and self.value == other.value
    def __hash__(self): raise AssertionError('hashed custom key')
    def __repr__(self): return 'Key(' + str(self.value) + ')'
authors = [{'id': 2}, {'id': 1}, {'id': 2}, {'id': 3}]
posts = [{'author_id': 1, 'n': 'a'}, {'author_id': 2, 'n': 'b'},
         {'author_id': 2, 'n': 'c'}, {'author_id': 4, 'n': 'd'}]
out = work(authors, posts)
print(out)
print(out[0] is out[2], out[0][0] is posts[1])
out[0].append('x')
print(out[2])
print(work([], posts), work(authors, []), work([], [{'author_id': None}]))
print(work([{'id': True}, {'id': 1.0}, {'id': None}],
           [{'author_id': 1}, {'author_id': True}, {'author_id': None}]))
print(work(Rows(authors), posts), work(authors, Rows(posts)))
print(work([Row(id=1)], posts), work(authors, [Row(author_id=2)]))
print(work([{'id': Key(1)}], [{'author_id': Key(1)}, {'author_id': Key(2)}]))
print(work(iter(authors), posts))
for pair in (([{'name': 1}], posts), (authors, [{'n': 1}])):
    try: work(*pair)
    except KeyError as err: print('KeyError', err)
print(work([{'name': 1}], []), work([], [{'n': 1}]))
`;
  const [rule] = await catalog(grouped);
  assert.equal(rule.strategy, 'algorithm');
  const edited = await compare(grouped, 'python-group-join', probe);
  assert.match(edited, /_fa_index\.setdefault\(_fa_row\['author_id'\]/);
  const swapped = grouped.replace("post['author_id'] == author['id']", "author['id'] == post['author_id']");
  await compare(swapped, 'python-group-join', probe);
});

check(
  'ordered deduplication retains the first equal value and preserves iterator and subclass behavior',
  async () => {
    const probe = `
class Meta(type):
    def __eq__(self, other): raise AssertionError('unsafe type test')
class Custom(metaclass=Meta):
    def __hash__(self): raise AssertionError('hashed user value')
    def __eq__(self, other): return type(other) is Custom
    def __repr__(self): return 'custom'
class SinglePass(list):
    started = False
    def __iter__(self):
        if self.started: raise AssertionError('iterated twice')
        self.started = True
        return super().__iter__()
nan = float('nan')
print(work.__doc__)
for items in ([], (4, 2, 4), [True, 1, 1.0, -0.0, False, None, 'a', 'a', 0, nan, nan, float('nan')],
              [[1], [1], [2]], [Custom(), Custom()], SinglePass([3, 5, 3]), iter([7, 4, 7])):
    print(work(items))
`;
    const [rule] = await catalog(unique);
    assert.equal(rule.strategy, 'algorithm');
    const edited = await compare(unique, 'python-dedupe', probe);
    assert.match(edited, /list\(dict\.fromkeys\(values\)\)/);
    assert.ok(edited.indexOf('Keep the original order.') < edited.indexOf('dict.fromkeys'));
  },
);

check('membership keeps order, duplicates and the original comparisons for non-scalars', async () => {
  const probe = `
class Meta(type):
    def __eq__(self, other): raise AssertionError('metaclass comparison')
class Custom(metaclass=Meta):
    def __hash__(self): raise AssertionError('hashing user values')
    def __eq__(self, other):
        print('compare', type(other).__name__)
        return other == 'a'
    def __repr__(self): return 'custom'
class Derived(int):
    def __hash__(self): raise AssertionError('hashing int subtype')
print(work(['a', 1, 2, 'a'], ['a', 1, 2, True, 1.0, [], 2, 'b', Custom(), Derived(2)]))
print(work([Custom(), ['a']], ['a', ['a'], 3]))
print(work([], [[], {}]))
print(work((i for i in [3, 5]), iter([3, 5, 6])))
`;
  const edited = await compare(member, 'python-membership', probe);
  assert.match(edited, /set\(allowed\)/);
  await compare(member.replace('item in allowed', 'item not in allowed'), 'python-membership', probe);
});

check('private list growth preserves element order, alias identity and exception timing', async () => {
  const probe = `
obj = []
result = work([obj, obj])
print(result, result[0] is obj, result[-1] is obj)
print(work([]))
def stream():
    yield 1
    print('second')
    raise LookupError('stop')
try: work(stream())
except LookupError as exc: print(str(exc))
`;
  const single = await compare(growth, 'python-append', probe);
  assert.match(single, /result\.append\(x\)/);
  const multi = await compare(growth.replace(' + [x]', ' + [x, x]'), 'python-append', probe);
  assert.match(multi, /result\.extend\(\[x, x\]\)/);
});

check('constant regex compilation stays lazy for empty inputs and invalid patterns', async () => {
  const symbol = target('work', 2);
  const probe = `
print(work([]))
try: print(work(['hello', 'a.', '42', '雪']))
except re.error as err: print(type(err).__name__, err.pos)
`;
  const out = await compare(regex, 'python-regex', probe, symbol);
  assert.match(out, /_fa_pattern\.search\(line\)/);
  await compare(regex.replace('^\\w+$', '['), 'python-regex', probe, symbol);
  assert.deepEqual(await catalog(regex.replace('import re', 'import re as alternate'), symbol), []);
  assert.deepEqual(await catalog(regex.replace('import re', 'import re; re.search = other'), symbol), []);
  assert.deepEqual(await catalog(regex.replace('lines):', 'lines, re):'), symbol), []);
});

check('repeated compile statements stay after early exits and never expose pattern identity', async () => {
  const source = String.raw`import re
def work(lines):
    values = []
    for row in lines:
        if row.startswith('#'):
            continue
        pattern = re.compile(r'^\d+')  # first number
        values.extend(pattern.findall(row))
    return values
`;
  const probe = `
for lines in ([], ['#'], ['#', '123 cats', 'dogs', '77 fish']):
    try: print(work(lines))
    except re.error as err: print(type(err).__name__, err.pos)
`;
  const symbol = target('work', 2);
  const edited = await compare(source, 'python-regex', probe, symbol);
  assert.match(edited, /continue\n        if pattern is None:\n            pattern = re\.compile/);
  await compare(source.replace('^\\d+', '['), 'python-regex', probe, symbol);
  assert.deepEqual(await catalog(source.replace('return values', 'return pattern'), symbol), []);
  assert.deepEqual(
    await catalog(source.replace('import re', 'import re; setattr(re, "compile", other)'), symbol),
    [],
  );
  assert.deepEqual(
    await catalog(source.replace('return values', 'else:\n        pattern.findall("x")'), symbol),
    [],
  );
});

check('edits retain BOM, Unicode columns, CRLF, comments and adjacent functions', async () => {
  const text =
    '\ufeff' +
    `class Example:
    def work(self, values):
        result = []
        for città in values:
            result = result + [città + '©']  # unchanged
        return result

def other(): return '雪'
`.replaceAll('\n', '\r\n');
  const symbol = target('Example.work', 2);
  const [rule] = await catalog(text, symbol);
  assert.equal(rule?.id, 'python-append');
  assert.equal(
    await transformPython(text, symbol, rule),
    text.replace("result = result + [città + '©']", "result.append(città + '©')"),
  );
  assert.equal(await transformPython(text, symbol, { ...rule, line: 12 }), undefined);
  assert.equal(await transformPython(text, symbol, { ...rule, id: 'unknown' }), undefined);
  assert.equal(await transformPython(text, target('Example.work', 3), rule), undefined);
  assert.equal(
    await transformPython(text.replace('return result', 'return result[:]'), symbol, rule),
    undefined,
  );
});

check('no changes to escaping, writable, shadowed, dynamic or ambiguous targets', async () => {
  const cases = [
    unique.replace('work(values)', 'work(values, dict)'),
    unique + 'type = my_type\n',
    unique.replace('in seen:', 'in seen and item:'),
    unique.replace('seen.append(item)', 'seen.append(item); log(item)'),
    unique.replace('seen = []', 'seen = []; save(seen)'),
    unique.replace('not in', 'in'),
    unique.replace('return seen', 'return tuple(seen)'),
    member.replace('out = []', 'out = []; mutate(allowed)'),
    member.replace('out = []', 'out = []; copy = allowed'),
    member.replace('out = []', 'out = []; allowed.append(0)'),
    member.replace('out = []', 'out = []; _fa_index = 1'),
    member.replace('out = []', 'out = []; locals()'),
    member.replace('out = []', 'out = []; other = [v for v in probes]'),
    member.replace('values, probes', 'values, probes, set'),
    member.replace('out = []', 'out = []; type = fake'),
    member.replace('out = []', 'out = []; del allowed'),
    member + 'list = my_list\n',
    member + 'from utils import *\n',
    member + member,
    growth.replace('result = []', 'result = supplied'),
    growth.replace('result = []', 'result = []; save(result)'),
    growth.replace('result = []', 'result = []; alias = lambda: result'),
    growth.replace(
      'result = []',
      'result = []\n    def mutate():\n        nonlocal result\n        result = []',
    ),
    growth.replace('result = []', 'global result\n    result = []'),
    growth.replace(' + [x]', ' + x'),
    growth.replace(' + [x]', ' + [result]'),
    growth.replace('return result', 'return result, 0'),
    grouped.replace('authors, posts', 'authors, posts, type'),
    grouped.replace('result = []', 'result = []; _fa_index = {}'),
    grouped.replace("post['author_id']", "post.get('author_id')"),
    grouped.replace("author['id']", 'author[key]'),
    grouped.replace('matches.append(post)', 'matches.append(post); log(post)'),
    grouped.replace('result.append(matches)', 'result.append(matches); log(matches)'),
    grouped + 'list = my_list\n',
    growth + 'unclosed(\n',
  ];
  const hot = cases.map((source, i) => {
    const symbol = target('work', 1, 'case' + i + '.py');
    writeFileSync(join(root, symbol.file), source);
    return measured(symbol);
  });
  await catalogPython({ hot }, root);
  for (const [i, h] of hot.entries()) assert.equal(h.rewrites, undefined, cases[i]);
});

check('discovery never loads project modules and only visits measured eligible rows', async () => {
  const marker = join(root, 'loaded');
  const source = growth + 'open(' + JSON.stringify(marker) + ', "w").close()\n';
  writeFileSync(join(root, 'lib.py'), source);
  writeFileSync(join(root, 'test_app.py'), source);
  writeFileSync(join(root, 'oversize.py'), source + '#'.repeat(512 * 1024));
  const hot = [
    measured(),
    { ...measured(), sampled: false },
    { ...measured(), known: false },
    { ...measured(), self: 0, calls: 0, total: 0 },
    measured(target('work', 1, 'test_app.py')),
    measured(target('work', 1, 'oversize.py')),
    measured(target('work', 1, '../outside.py')),
    measured(target('work', 1, 'lib.js')),
  ];
  await catalogPython({ hot }, root);
  assert.equal(hot[0].rewrites?.[0]?.id, 'python-append');
  assert.ok(hot.slice(1).every((h) => !h.rewrites));
  const counted = { ...measured(), sampled: false, self: 0, total: 0, calls: 2 };
  await catalogPython({ hot: [counted] }, root);
  assert.equal(counted.rewrites?.[0]?.id, 'python-append');
  assert.equal(existsSync(marker), false);
});
