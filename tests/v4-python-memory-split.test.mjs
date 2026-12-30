import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { analyzerCommand, catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'fa split '));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const bounds = { cwd: root, windowsHide: true, timeout: 10000, encoding: 'utf8' };
const python = (process.platform === 'win32' ? ['python', 'python3'] : ['python3', 'python']).find(
  (exe) => spawnSync(exe, ['-I', '-S', '-B', '-c', 'import ast'], bounds).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const count = 'python-split-count',
  edge = 'python-split-edge';
const symbol = { file: 'work.py', name: 'work', line: 1 };
const run = (input) =>
  execFileSync(python, ['-I', '-S', '-B', '-bb', '-X', 'utf8', '-'], { ...bounds, input });
async function catalog(sources) {
  const hot = sources.map((source, i) => {
    const file = 'work' + i + '.py';
    writeFileSync(join(root, file), source);
    return { symbol: { ...symbol, file }, known: true, self: 1, sampled: true };
  });
  await catalogPython({ hot }, root);
  return hot.map((row) => row.rewrites ?? []);
}
async function rewrite(source, id, line = 2) {
  const text = await transformPython(source, symbol, { id, line });
  assert.ok(text && text !== source, source);
  return text;
}

test('the isolated Python command has room for Windows quoting and the launcher', () => {
  const quoted = analyzerCommand.replace(/(\\*)"/g, '$1$1\\"');
  assert.ok(('python3 -I -S -B -X utf8 -c "' + quoted + '"\0').length < 31000);
});

check(
  'catalog and transform select a unique rule and retain source bytes outside the expression',
  async () => {
    const text =
      '\ufeff' +
      [
        'def work(données):',
        '    """Count CSV records."""',
        "    résultat = len(données.rsplit('\\r\\n')) - 1  # trailing newline",
        "    return résultat, données.split('\\r\\n')[0]",
        '',
        'def other(s): return s',
        '',
      ].join('\r\n');
    const [rules] = await catalog([text]);
    assert.deepEqual(
      rules.map(({ id, line, strategy }) => [id, line, strategy]),
      [
        [count, 3, count],
        [edge, 4, edge],
      ],
    );
    const edited = await rewrite(text, count, 3);
    assert.equal(
      edited,
      text.replace(
        "len(données.rsplit('\\r\\n'))",
        "(données.count('\\r\\n') + 1 if type(données) is str else len(données.rsplit('\\r\\n')))",
      ),
    );
    assert.equal(await transformPython(edited, symbol, rules[0]), undefined);
    assert.equal(await transformPython(text, symbol, { ...rules[0], line: 4 }), undefined);
    assert.equal(await transformPython(text, { ...symbol, line: 2 }, rules[0]), undefined);
    const both = await rewrite(edited, edge, 4);
    assert.equal(await transformPython(both, symbol, rules[1]), undefined);
    assert.deepEqual(await catalog([both]), [[]]);
  },
);

check('split and rsplit counts agree for overlapping separators and exact boundary fields', async () => {
  const scripts = [
    String.raw`
from itertools import product
def compare(before, after, sep):
    binary = type(sep) is bytes
    words = [''.join(chars) for width in range(9) for chars in product('ab', repeat=width)]
    words += ['', 'a/b/', 'a\r\nb\r\n', 'e\u0301', '🍉', '\ud800', '\udfff', '\0']
    values = [x.encode('utf8','surrogatepass') for x in words] if binary else words
    for value in values:
        for text in (value, sep + value, value + sep, value + sep * 2 + value):
            a, b = before(text), after(text)
            assert type(a) is type(b) and a == b, (ascii(sep), ascii(text), ascii(a), ascii(b))
`,
  ];
  // Reverse searches are safe for the opposite edge only when the delimiter
  // cannot overlap itself. Both forward and reverse counts always agree.
  for (const [sep, overlap] of [
    ["'aba'", true],
    ["b'aa'", true],
    ["'/'", false],
    ["b'\\xff'", false],
    ["'🍉⚡'", false],
    ["b'\\r\\n'", false],
    ["'\\ud800'", false],
    ["'\\x00'", false],
  ]) {
    for (const direction of ['split', 'rsplit']) {
      const call = 'text.' + direction + '(' + sep + ')';
      const cases = [
        ['len(' + call + ')', count],
        [call + (direction === 'split' ? '[0]' : '[-1]'), edge],
      ];
      if (!overlap) cases.push([call + (direction === 'split' ? '[-1]' : '[0]'), edge]);
      for (const [expr, id] of cases) {
        const source = 'def work(text):\n    return ' + expr + '\n';
        const out = await rewrite(source, id);
        scripts.push(
          source.replace('def work', 'def before'),
          out.replace('def work', 'def after'),
          'compare(before, after, ' + sep + ')',
        );
      }
    }
  }
  assert.equal(run(scripts.join('\n')), '');
});

check(
  'the original protocol runs exactly once for subclasses, mismatched types, custom results and errors',
  async () => {
    const probe = String.raw`
events = []
class Meta(type):
    def __eq__(self, other): raise AssertionError('metaclass equality')
    def __hash__(self): raise AssertionError('metaclass hash')
class Parts:
    def __len__(self):
        events.append('len')
        return 17
    def __getitem__(self, index):
        events.append(('get', index))
        return ('custom', index)
class Methods(metaclass=Meta):
    def split(self, *args, **kw):
        events.append(('split', args, kw))
        return Parts()
    def rsplit(self, *args, **kw):
        events.append(('rsplit', args, kw))
        return Parts()
    def count(self, *args): raise AssertionError('called count')
    def __contains__(self, item): raise AssertionError('searched')
    def find(self, *args): raise AssertionError('called find')
    def rfind(self, *args): raise AssertionError('called rfind')
class S(Methods, str): pass
class B(Methods, bytes): pass
class Throwing:
    @property
    def split(self):
        events.append('property')
        raise LookupError('raised during lookup')
    rsplit = split
class Empty:
    def split(self,*args): return []
    rsplit = split
class Disguised(Methods):
    @property
    def __class__(self): raise AssertionError('read class')
def outcome(fn, value):
    events.clear()
    try:
        result = fn(value)
        return ('ok', type(result).__name__, ascii(result), events.copy())
    except Exception as exc:
        return ('error', type(exc).__name__, str(exc), events.copy())
def compare(before,after):
    for value in (S('x/y'),B(b'a/b'), Methods(), Throwing(), Empty(), Disguised(),
                  b'x/y', 'x/y', bytearray(b'x/y'), memoryview(b'x/y'), 7, None):
        old = outcome(before, value)
        new = outcome(after, value)
        assert old == new, (old, new)
`;
    const scripts = [probe];
    for (const [expr, id] of [
      ["len(text.split('/'))", count],
      ["len(text.rsplit(b'/'))", count],
      ["text.split('/')[0]", edge],
      ["text.split('/')[-1]", edge],
      ["text.rsplit('::')[-1]", edge],
      ["text.rsplit(b'/')[-1]", edge],
    ]) {
      const source = 'def work(text):\n    return ' + expr + '\n';
      const out = await rewrite(source, id);
      scripts.push(
        source.replace('def work', 'def before'),
        out.replace('def work', 'def after'),
        'compare(before,after)',
      );
    }
    assert.equal(run(scripts.join('\n')), '');
  },
);

check('local aliases and loop variables keep evaluation order and short-circuit conditions', async () => {
  const source = [
    'def work(lines, fetch, flag):',
    '    text = fetch()',
    "    total = flag and len(text.split('|'))",
    '    for row in lines:',
    "        total += len(row.split('|'))",
    '    return total',
    '',
  ].join('\n');
  const once = await rewrite(source, count, 3);
  const both = await rewrite(once, count, 5);
  const probe = String.raw`
def fetch():
    print('fetch')
    return 'a|b|c'
def stream():
    for row in ['a|b', '', 'c||', '|', 'd']:
        print('yield', row)
        yield row
for flag in (True, False):
    print(work(stream(), fetch, flag))
`;
  assert.equal(run(source + probe), run(both + probe));
});

check(
  'reject ambiguous edges, dynamic access, side effects, aliases and builtin shadows without importing code',
  async () => {
    const read = "len(text.split('/'))";
    const single = (expr) => 'def work(text, sep):\n    return ' + expr + '\n';
    const control = single(read);
    const marker = join(root, 'imported');
    const cases = [
      ...[
        'len(text.split())',
        'len(text.rsplit(None))',
        "len(text.split(''))",
        "text.split(b'')[0]",
        'len(text.split(sep))',
        "len(text.split(sep='/'))",
        "len(text.split('/',1))",
        "len(text.split('/',maxsplit=1))",
        'len(text.split(*sep))',
        'len(text.split(**sep))',
        "len(text.value.split('/'))",
        "len(read().split('/'))",
        "len(obj[0].split('/'))",
        "len(text.split('/'), 1)",
        "size(text.split('/'))",
        "text.split('/')[1]",
        "text.split('/')[False]",
        "text.split('/')[-True]",
        "text.split('/')[-1.0]",
        "text.split('/')[::]",
        "text.split('/')[sep]",
        "text.split('/')[0:1]",
        "text.split('aa')[-1]",
        "text.rsplit('aba')[0]",
        "text.split(b'::')[-1]",
        "text.split('/').pop()",
        "text.split('/')[0] if sep else text",
        "len(text.split('/')) + len(text.rsplit('/'))",
        "text.split('/')[0], text.split('/')[-1]",
        "len(unknown.split('/'))",
        "len(text.split(\n        '/'))",
        'f"{len(text.split(\'/\'))=}"',
        "len(text.split(f'{sep}'))",
        "[len(row.split('/')) for row in text]",
      ].map(single),
      control + control,
      control + 'from utils import *\n',
      control + 'import builtins as b\n',
      control + 'from alternate import size as len\n',
      control + "globals()['str'] = other\n",
      control + 'type = other\n',
      control + 'bytes = other\n',
      control.replace('text, sep', 'text, len'),
      control.replace('text, sep', 'text, str'),
      control.replace('text, sep', 'text, type'),
      control.replace('text, sep', 'text, bytes'),
      control.replace('return', 'text = normalize(text)\n    return'),
      control.replace('return', 'del text\n    return'),
      control.replace('return', 'locals()\n    return'),
      control.replace('return', 'exec(sep)\n    return'),
      control.replace('return', 'inspect.currentframe()\n    return'),
      control.replace('return', 'def nested(): pass\n    return'),
      control.replace('return', 'try: pass\n    except Exception as len: pass\n    return'),
      control.replace('return', 'match sep:\n        case {"name": str}: pass\n    return'),
      "def work(text):\n    fields = text.split('/')\n    return len(fields)\n",
      "def work(text):\n    split = text.split\n    return len(split('/'))\n",
      "def work(text):\n    text.split('/')[0] = 3\n",
      "def work(text):\n    del text.split('/')[-1]\n",
      "def work(text):\n    answer: len(text.split('/')) = 1\n    return answer\n",
      "def work(text, other=len(text.split('/'))):\n    return other\n",
      "def work[type](text):\n    return len(text.split('/'))\n",
      "def work(text):\n    return len(text.split('/'))\n(",
    ];
    const matches = await catalog([
      ...cases,
      control + 'open(' + JSON.stringify(marker) + ',"w").close()\n',
    ]);
    assert.equal(matches.at(-1)?.[0]?.id, count, 'a parse failure must not look like a rejection');
    assert.equal(existsSync(marker), false);
    for (const [i, source] of cases.entries()) assert.deepEqual(matches[i], [], source);
    const classSource =
      "class Reader[str]:\n    def work(self, text):\n        return len(text.split('/'))\n";
    const method = { ...symbol, name: 'Reader.work', line: 2 };
    const rule = { id: count, line: 3 };
    assert.ok(await transformPython(classSource.replace('[str]', ''), method, rule));
    assert.equal(await transformPython(classSource, method, rule), undefined);
  },
);

check('delimited log records avoid the large temporary list on CPython', async (t) => {
  if (
    spawnSync(
      python,
      ['-I', '-S', '-B', '-c', "import sys,tracemalloc; assert sys.implementation.name=='cpython'"],
      bounds,
    ).status !== 0
  )
    return t.skip('requires CPython with tracemalloc');
  const scripts = [
    String.raw`
import gc, json, tracemalloc
def peak(fn, value):
    gc.collect()
    tracemalloc.start()
    result = fn(value)
    high = tracemalloc.get_traced_memory()[1]
    tracemalloc.stop()
    return result, high
def compare(name, before, after, data, expected):
    old, original = peak(before, data)
    new, candidate = peak(after, data)
    assert type(old) is type(new) and old == new == expected
    print(json.dumps([name,len(data),original,candidate]))
rows = 65536
def record(i):
    return '2026-10-25T18:44:00Z,west,200,%03d' % (i % 1000)
logs = ''.join(record(i) + '\n' for i in range(rows))
binary = logs.encode('ascii')
`,
  ];
  for (const [expr, id, argument, expected] of [
    ["len(text.split('\\n')) - 1", count, 'logs', 'rows'],
    ["len(text.rsplit(b'\\n'))", count, 'binary', 'rows + 1'],
    ["text.split('\\n')[0]", edge, 'logs', 'record(0)'],
    ["text.split(b'\\n')[-1]", edge, 'binary[:-1]', "record(rows - 1).encode('ascii')"],
  ]) {
    const source = 'def work(text):\n    return ' + expr + '\n';
    const out = await rewrite(source, id);
    scripts.push(
      source.replace('def work', 'def before'),
      out.replace('def work', 'def after'),
      'compare(' + JSON.stringify(expr) + ', before, after, ' + argument + ', ' + expected + ')',
    );
  }
  const lines = run(scripts.join('\n')).trim().split(/\r?\n/);
  assert.equal(lines.length, 4);
  for (const line of lines) {
    const [expr, bytes, original, candidate] = JSON.parse(line);
    t.diagnostic(
      expr + ', input ' + bytes + ' bytes, traced peak ' + original + ' -> ' + candidate + ' bytes',
    );
    assert.ok(original > 65536 * 4 && candidate < original * 0.1, line);
  }
});
