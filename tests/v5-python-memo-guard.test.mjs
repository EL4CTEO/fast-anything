import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { catalogPython, transformPython, transformPythonBatch } from '../dist/python/index.js';

const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-B', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const root = mkdtempSync(join(tmpdir(), 'fa-memo-guard-'));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));

async function memo(text) {
  const file = 'lib.py';
  writeFileSync(join(root, file), text);
  const line = text.split('\n').findIndex((s) => s.startsWith('def work(')) + 1;
  const symbol = { file, line, name: 'work' };
  const hot = [{ symbol, known: true, sampled: true, self: 1, calls: 4000, distinct: 10 }];
  await catalogPython({ hot }, root);
  const rule = hot[0].rewrites?.find((r) => r.id === 'python-memo');
  return rule && (await transformPython(text, symbol, rule));
}

async function compare(text, script) {
  const edited = await memo(text);
  assert.ok(edited, text);
  for (const body of [text, edited]) {
    execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-'], {
      input: body + '\n' + script,
      windowsHide: true,
      timeout: 10000,
    });
  }
}

const distinct = `
def fresh():
    return b'example/path'.decode()
x, y, z = fresh(), fresh(), fresh()
assert x == y == z and x is not y and y is not z and x is not z
`;

check('repeated strings retain the input alias, including the second of equal arguments', async () => {
  await compare(
    'def work(left, right):\n    return right.strip()\n',
    distinct +
      `
assert work(x, x) is x
assert work(x, y) is y
assert work(z, y) is y
assert work(y, x) is x
class Other(str):
    __hash__ = None
    def strip(self):
        return self
other = Other(x)
assert work(other, other) is other
`,
  );
});

check(
  'a previously computed result can become a new input without changing its identity behavior',
  async () => {
    await compare(
      'def work(s):\n    return s.lower()\n',
      distinct +
        `
first = work(x)
assert first == x
assert (work(first) is first) == (first.lower() is first)
assert (work(y) is y) == (y.lower() is y)
`,
    );
  },
);

check('a tuple from a split keeps the current input when no delimiter matches', async () => {
  await compare(
    `def work(url):
    path, sep, query = url.rpartition('?')
    if sep:
        return path, query
    return url, None
`,
    distinct +
      `
first = work(x)
second = work(y)
assert first[0] is x and second[0] is y
assert first is not second
assert work(x) is not first
query = x + '?q=1'
pair = work(query)
assert pair == (x, 'q=1') and work(query) is not pair
`,
  );
});

check(
  'tuple results can contain either of two equal inputs and alternate with scalar answers',
  async () => {
    await compare(
      `def work(left, right):
    if not right:
        return left.strip()
    if left:
        return right, left
`,
      distinct +
        `
assert work(x, x)[0] is x
pair = work(x, y)
assert pair[0] is y and pair[1] is x
assert work(z, y)[1] is z
assert work(x, '') is x and work(y, '') is y
assert work('', y) is None
`,
    );
    await compare(
      'def work(text):\n    return len(text), len(text.strip())\n',
      distinct + 'assert work(x) == work(y) and work(x) is not work(y)\n',
    );
  },
);

check('two equal integer inputs preserve the identity chosen by the original body', async () => {
  await compare(
    'def work(number: int):\n    return abs(number)\n',
    `
a, b = int('1' * 40), int('1' * 40)
assert a == b and a is not b
assert (work(a) is a) == (abs(a) is a)
assert (work(b) is b) == (abs(b) is b)
`,
  );
});

check('constant tuple identities and nested tuple aliases stay with the original code', async () => {
  for (const body of [
    '    pair = ("yes", "no")\n    if s.strip():\n        return pair\n',
    '    return ("yes", "no") if s.strip() else (s, None)\n',
    '    return tuple(enumerate((s,)))\n',
  ]) {
    assert.equal(await memo('def work(s):\n' + body), undefined);
  }
});

check('replacing or deleting either compiled pattern cannot expose stale answers', async () => {
  await compare(
    `import re
FIRST = re.compile('^docs')
LAST = re.compile('org$')
def work(text):
    if text and FIRST.search(text) and LAST.search(text):
        return True
    return False
`,
    `
text = 'docs.example.org'
first, last = FIRST, LAST
assert work(text) and work(text)
FIRST = re.compile('^images')
assert not work(text)
FIRST = first
LAST = re.compile('net$')
assert not work(text)
class Replacement:
    __hash__ = None
    def __eq__(self, other):
        raise AssertionError('unexpected equality check')
    def search(self, text):
        return False
LAST = Replacement()
assert not work(text)
del LAST
assert not work('')
try:
    work(text)
except NameError:
    pass
else:
    raise AssertionError('missing pattern was read')
LAST = last
assert work(text)
`,
  );
});

check('the cache does not introduce names already read elsewhere or invoke custom codecs', async () => {
  const body = 'def work(s):\n    return s.strip()\n';
  for (const name of ['_fa_work', '_fa_functools']) {
    assert.equal(await memo('def other():\n    return ' + name + '\n' + body), undefined);
  }
  assert.equal(await memo('def work(codec):\n    return str(b"data", codec)\n'), undefined);
  assert.equal(
    await memo("import re\ndef work(s):\n    return P.sub('', s)\nP = re.compile('x')\n"),
    undefined,
  );
});

check('a batch leaves private names and the next function’s helper distinct', async () => {
  const text = `def work(_fa_result):
    return _fa_result.strip()
def body_work(_fa_arg0):
    return _fa_arg0.upper()
def other():
    return _fa_body_work_
`;
  const change = (name, line) => ({
    focus: { file: 'lib.py', name, line },
    rewrite: { id: 'python-memo', line },
  });
  const [edited] = await transformPythonBatch([
    { text, changes: [change('work', 1), change('body_work', 3)] },
  ]);
  assert.equal(edited.match(/import functools as _fa_functools/g)?.length, 1);
  execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-'], {
    input:
      edited +
      distinct +
      `
assert work(x) is x and work(y) is y
assert body_work(x) == x.upper() and body_work(y) == y.upper()
assert _fa_work.cache_info().hits == _fa_body_work.cache_info().hits == 1
try:
    other()
except NameError:
    pass
else:
    raise AssertionError('captured another function’s private name')
`,
    windowsHide: true,
    timeout: 10000,
  });
});
