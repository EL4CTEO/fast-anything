import assert from 'node:assert/strict';
import { test } from 'node:test';
import { execFileSync, spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { recipe } from '../dist/recipes.js';

const python = ['python3', 'python'].find(
  (p) => spawnSync(p, ['-I', '-S', '-B', '-c', 'import ast'], { windowsHide: true }).status === 0,
);
const run = (name, fn) =>
  test(name, { skip: !python && 'requires Python' }, async (t) => {
    const dir = mkdtempSync(join(tmpdir(), 'fa-python-batch-'));
    t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 4 }));
    await fn(dir);
  });
const source = [
  '# shared module, café',
  'def title(value):',
  '    return value.strip().title()',
  '',
  'def key(value):',
  '    return value.lower().strip()',
  '',
].join('\r\n');
const site = (file, name, line, kind = 'python-memo', at = line) => ({
  focus: { file, name, line },
  rewrite: { id: kind, line: at },
});
const trial = (first, ...additional) => ({
  focus: first.focus,
  choice: { kind: 'local', rewrite: first.rewrite },
  additional,
});
const high = site('names.py', 'title', 2);
const low = site('names.py', 'key', 5);
const other = site('words.py', 'size', 1, 'python-split-count', 2);
const text = "def size(s):\n    return len(s.split(','))\n";

run('memoized functions in one source share a single import and keep independent caches', async (root) => {
  const file = join(root, 'names.py');
  writeFileSync(file, source);
  writeFileSync(join(root, 'words.py'), text);
  assert.equal(await recipe(root, trial(low, other, high)), true);
  const updated = readFileSync(file, 'utf8');
  assert.equal(updated.match(/import functools as _fa_functools/g)?.length, 1);
  assert.equal(updated.match(/lru_cache\(/g)?.length, 2);
  assert.equal(updated.replaceAll('\r\n', '').includes('\n'), false);
  assert.ok(updated.indexOf('import functools') < updated.indexOf('def _fa_title'));
  assert.ok(updated.startsWith('# shared module, café\r\n'));
  assert.notEqual(readFileSync(join(root, 'words.py'), 'utf8'), text);
  const program =
    updated +
    readFileSync(join(root, 'words.py'), 'utf8') +
    "assert size('one,two,three') == 3\n" +
    "\nfor value in ['Dan',' ', 'AA A', 'Český','先生']:\n    for _ in range(3):\n        assert title(value)==value.strip().title()\n        assert key(value)==value.lower().strip()\n" +
    'assert _fa_title.cache_info().hits == _fa_key.cache_info().hits == 10\n';
  execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-'], {
    input: program,
    cwd: root,
    windowsHide: true,
    timeout: 10000,
  });
  writeFileSync(file, source);
  assert.equal(await recipe(root, trial(high, low)), true);
  assert.equal(readFileSync(file, 'utf8'), updated);
});

run('two methods in one class never share the wrong compiled pattern', async (root) => {
  const file = join(root, 'syntax.py');
  writeFileSync(
    file,
    [
      'import re',
      'class Parser:',
      '    def word(self, s):',
      "        return bool(re.match('abc',s))",
      '    def number(self, s):',
      "        return bool(re.match('[0-9]',s))",
      '',
    ].join('\n'),
  );
  const word = site('syntax.py', 'Parser.word', 3, 'python-pattern', 4);
  const number = site('syntax.py', 'Parser.number', 5, 'python-pattern', 6);
  assert.equal(await recipe(root, trial(number, word)), true);
  const updated = readFileSync(file, 'utf8');
  assert.equal(updated.match(/= re\.compile\(/g)?.length, 2);
  execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-'], {
    input:
      updated +
      "p=Parser()\nassert p.word('abc') and not p.number('abc') and p.number('3') and not p.word('3')\n",
    cwd: root,
    windowsHide: true,
    timeout: 10000,
  });
});

run('a stale, repeated or shadowed selection never writes part of a Python batch', async (root) => {
  for (const [prefix, attempt] of [
    ['', trial(high, low, { ...other, rewrite: { ...other.rewrite, line: 200 } })],
    ['', trial(high, high)],
    ['', trial(high, site('names.py', 'key', 4))],
    ['\r\n_fa_functools = None\r\n', trial(high, low)],
  ]) {
    writeFileSync(join(root, 'names.py'), source + prefix);
    writeFileSync(join(root, 'words.py'), text);
    assert.equal(await recipe(root, attempt), false);
    assert.equal(readFileSync(join(root, 'names.py'), 'utf8'), source + prefix);
    assert.equal(readFileSync(join(root, 'words.py'), 'utf8'), text);
  }
});
