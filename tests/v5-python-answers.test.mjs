import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'fa-answers-'));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);

async function offered(source, name = 'work', counts = { calls: 5000, distinct: 10 }) {
  writeFileSync(join(root, 'lib.py'), source);
  const last = name.split('.').at(-1);
  const line = source.split('\n').findIndex((l) => new RegExp('def ' + last + '\\b').test(l)) + 1;
  const symbol = { file: 'lib.py', name, line };
  const hot = [{ symbol, sampled: true, known: true, self: 1, ...counts }];
  await catalogPython({ hot }, root);
  return { symbol, rules: hot[0].rewrites ?? [] };
}
async function edit(source, id, name) {
  const { symbol, rules } = await offered(source, name);
  const rule = rules.find((r) => r.id === id);
  assert.ok(rule, id + ' was not offered for\n' + source);
  const edited = await transformPython(source, symbol, rule);
  assert.ok(edited && edited !== source);
  const again = await offered(edited, name);
  assert.ok(!again.rules.some((r) => r.id === id), 'offered twice\n' + edited);
  return edited;
}
// Only these fixtures run. The analyzer itself reads the text.
const run = (source, script) =>
  execFileSync(python, ['-I', '-S', '-X', 'utf8', '-W', 'error', '-'], {
    input: source + '\n' + script,
    encoding: 'utf8',
    timeout: 20000,
  });

const probes = `
import inspect, pickle
class Text(str):
    def __len__(self): return 99
    def strip(self, *a): return 'mine'
class Number(int):
    pass
VALUES = ['', ' ', 'a', 'abc', '  a-b\\tc ', '\\x1b[31mred\\x1b[0m', 'x' * 300, '1', '01', '\\u00c9\\u0130', '\\ud800',
          0, 1, -1, 7, True, False, None, 1.0, -0.0, 0.0, float('nan'), b'abc', b'', [], ['a'], {}, (), ('a', 1),
          Text(' text '), Number(3), object]
def tell(f, *a, **k):
    try:
        r = f(*a, **k)
    except Exception as e:
        return type(e).__name__, str(e)
    return type(r).__name__, repr(r)
def show(f, n):
    import itertools
    for _ in range(2):
        for args in itertools.product(VALUES, repeat=n):
            print(tell(f, *args))
print(inspect.signature(work), work.__doc__, work.__name__, pickle.loads(pickle.dumps(work)) is work)
print(tell(work), tell(work, 1, 2, 3, 4, 5), tell(work, nothing=1))
`;

const pure = {
  pattern: [
    "import re\nCODE = re.compile('\\x1b\\\\[[^m]+m')\n\ndef work(string):\n    return CODE.sub('', string)\n",
    1,
  ],
  documented: [
    'def work(text, limit=5):\n    """Cut a text."""\n    # the longest word wins\n    words = text.split()\n    best = ""\n    for n, word in enumerate(words):\n        if len(word) > len(best) and n < limit:\n            best = word\n    return best.upper() or None\n',
    2,
  ],
  builder: [
    "def work(text):\n    out = []\n    for char in text:\n        if char.isalnum():\n            out.append(char)\n        elif out and out[-1] != '-':\n            out.append('-')\n    return ''.join(out).strip('-')\n",
    1,
  ],
  numbers: [
    'def work(n, base=7):\n    total = 0\n    for _ in range(40):\n        total += n % base\n        n //= base\n    return total, str(total)\n',
    2,
  ],
  attempt: [
    'def work(value, default=None):\n    try:\n        return int(value)\n    except (ValueError, TypeError):\n        return default\n',
    2,
  ],
  oneMatch: [
    "import re\ndef work(line):\n    found = re.search(r'(\\w+)-(\\w)?', line, re.I)\n    if found is None:\n        return False\n    return found.group(1), found[2]\n",
    1,
  ],
  helperImport: [
    "import functools\n\ndef work(a):\n    return f'{a:>8}' + '%s|%r' % (a, a.strip())\n\n\ndef other():\n    return functools\n",
    1,
  ],
};
for (const [title, [source, arity]] of Object.entries(pure))
  check('answers kept for texts and numbers are the ones the original gives: ' + title, async () => {
    for (const text of [source, source.replaceAll('\n', '\r\n')]) {
      const edited = await edit(text, 'python-memo');
      assert.equal(text.includes('\r'), edited.includes('\r'));
      assert.ok(!/[^\r]\n/.test(edited) || !text.includes('\r'), 'line endings stay');
      const script = probes + `show(work, ${arity})\n`;
      assert.equal(run(edited, script), run(text, script), edited);
      const kept = run(edited, `print(_fa_work.cache_info().maxsize)\n`);
      assert.equal(kept.trim(), '1024');
    }
  });

check('a function whose answer can change, or be changed, keeps no answers', async () => {
  const refused = {
    'a list goes back to the caller': 'def work(a):\n    return a.split()\n',
    'a setting of the module': 'WIDTH = 4\ndef work(a):\n    return a.ljust(WIDTH)\n',
    'a table of the module': 'NAMES = {}\ndef work(a):\n    return NAMES.get(a.strip())\n',
    'it prints': 'def work(a):\n    print(a)\n    return a.strip()\n',
    'the clock': 'import time\ndef work(a):\n    return a.strip() + str(time.time())\n',
    identity: 'def work(a):\n    b = a.strip()\n    return b is a\n',
    'a function given to sub':
      "import re\ndef work(a):\n    return re.sub('a', make, a)\ndef make(m):\n    return ''\n",
    'an unknown method': 'def work(a):\n    return a.custom()\n',
    'the text of the locale': "def work(a):\n    return f'{int(a):n}'\n",
    'another meaning of len': 'def work(a):\n    return len(a.strip())\ndef len(x):\n    return 1\n',
    'a decorator': 'import functools\n@functools.wraps(int)\ndef work(a):\n    return a.strip()\n',
    'it calls itself': "def work(a):\n    return work(a[1:]) if a.strip() else ''\n",
    'an inner function': 'def work(a):\n    def f():\n        return a.strip()\n    return f()\n',
    'any number of arguments': 'def work(*a):\n    return len(a)\n',
    'a changing default': 'def work(a, seen=[]):\n    return a.strip()\n',
    'a pattern set twice':
      "import re\nP = re.compile('a')\ndef work(a):\n    return P.sub('', a)\ndef change():\n    global P\n    P = re.compile('b')\n",
    'two names for one list':
      'def work(a):\n    x = a.split()\n    y = x\n    y.append(a)\n    return len(x)\n',
    'nothing to save': 'def work(a):\n    return a\n',
  };
  for (const [why, source] of Object.entries(refused)) {
    const { rules } = await offered(source);
    assert.ok(!rules.some((r) => r.id === 'python-memo'), why + '\n' + source);
  }
  const method = 'class A:\n    def work(a):\n        return a.strip()\n';
  assert.deepEqual((await offered(method, 'A.work')).rules, []);
});

check('answers are only worth keeping when the same arguments come back', async () => {
  const source = pure.pattern[0];
  for (const counts of [{}, { calls: 5000 }, { calls: 5000, distinct: 4000 }, { calls: 200, distinct: 1 }])
    assert.deepEqual((await offered(source, 'work', counts)).rules, [], JSON.stringify(counts));
});

check('a variable called vars and an attribute set on an object do not stop the edits', async () => {
  const body = 'def work(a):\n    return a.strip()\n';
  const fine = [
    'def f(vars={}):\n    return vars[1]\n',
    'def f(self, k, v):\n    setattr(self, k, v)\n',
    'def f(x):\n    return vars(x), locals()\n',
  ];
  for (const other of fine) assert.equal((await offered(body + other)).rules[0]?.id, 'python-memo', other);
  const risky = [
    'import sys\nsetattr(sys.modules[__name__], "str", 1)\n',
    'import lib\ndef f():\n    setattr(lib, "len", 1)\n',
    'import sys\ndef f(m):\n    vars(m)["len"] = sys.modules\n',
    'locals()["len"] = 1\n',
    'globals()["len"] = 1\n',
    'change = setattr\n',
    'import builtins\n',
  ];
  for (const other of risky) assert.deepEqual((await offered(body + other)).rules, [], other);
});

const patterns = String.raw`import re


class Reader:
    """Reads lines."""

    @staticmethod
    def work(text, flag=False):
        if not re.match(r'(?P<name>\w+)', text, re.I | re.ASCII):
            return re.split('[,;]', text, maxsplit=2)
        if flag:
            return re.sub(r'\s+', lambda m: '_' * len(m[0]), text, count=1), re.findall(
                r'\d', text
            )
        parts = [m.start() for m in re.finditer(
            'a'
            'b', text, flags=re.I)]
        return parts, bool(re.match(r'(?P<name>\w+)', text)), re.sub(string=text, pattern='x', repl='y')
`;

check('constant patterns are compiled once and every call keeps its arguments', async () => {
  for (const text of [patterns, patterns.replaceAll('\n', '\r\n')]) {
    const edited = await edit(text, 'python-pattern', 'Reader.work');
    assert.match(edited, /_fa_pattern = re\.compile\(r'\(\?P<name>\\w\+\)', re\.I \| re\.ASCII\)/);
    assert.match(edited, /_fa_pattern\.match\(text\)/);
    assert.match(edited, /_fa_pattern_2\.split\(text, maxsplit=2\)/);
    assert.match(edited, /re\.sub\(string=text, pattern='x', repl='y'\)/);
    assert.ok(edited.indexOf('_fa_pattern =') < edited.indexOf('class Reader'));
    const script = probes.split('\n').slice(0, -3).join('\n') + '\nwork = Reader.work\nshow(work, 2)\n';
    assert.equal(run(edited, script), run(text, script), edited);
  }
});

check('patterns that are not constant, or a call that would change, stay as they are', async () => {
  const refused = [
    "import re\ndef work(a):\n    return re.match('(', a)\n",
    "import re\ndef work(a):\n    return re.match('[[a]', a)\n",
    'import re\ndef work(a, p):\n    return re.match(p, a)\n',
    "import re\ndef work(a, f):\n    return re.match('a', a, f)\n",
    "import re\ndef work(a):\n    return re.sub('a', 'b', a, 1)\n",
    "import re\ndef work(a):\n    return re.match('a', *a)\n",
    "import re\ndef work(a):\n    return re.match('a', (a))\n",
    "import re\ndef work(a):\n    return re.match('a', # why\n        a)\n",
    "import re as r\ndef work(a):\n    return r.match('a', a)\n",
    "import re\ndef work(a):\n    re.purge()\n    return re.match('a', a)\n",
    "def work(a):\n    return re.match('a', a)\nimport re\n",
    "def work(a):\n    import re\n    return re.match('a', a)\n",
  ];
  for (const source of refused) {
    const { rules } = await offered(source);
    assert.ok(!rules.some((r) => r.id === 'python-pattern'), source);
  }
  const few = "import re\ndef work(a):\n    return re.match('a', a)\n";
  assert.deepEqual((await offered(few, 'work', { calls: 10, distinct: 9 })).rules, []);
  // Where the lines are known, the ones with the pattern must take some of the time.
  const often = { calls: 5000, distinct: 9 };
  const rules = async (lines) => (await offered(few, 'work', { ...often, lines })).rules.map((r) => r.id);
  assert.ok((await rules([[3, 0.05]])).includes('python-pattern'));
  assert.ok(!(await rules([[2, 0.3]])).includes('python-pattern'));
});
