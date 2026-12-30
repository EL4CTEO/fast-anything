import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { mkdtempSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { recipe } from '../dist/recipes.js';

const source = `def first(n):
    total = 0
    for i in range(n):
        total += i * i
    return total

def second(n):
    total = 0
    for i in range(n):
        total += i * i
    return total
`;

const attempt = (name, choice) => ({
  id: 'attempt',
  focus: { file: 'lib.py', name, line: 7 },
  choice: { language: 'python', reason: 'test', available: true, ...choice },
});

test('the Python squares algorithm edits only the focused function', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fast-anything-recipes-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const file = join(root, 'lib.py');
  writeFileSync(file, source);
  assert.equal(await recipe(root, attempt('second', { kind: 'local', strategy: 'algorithm' })), true);
  const edited = readFileSync(file, 'utf8');
  assert.equal(
    edited.slice(0, edited.indexOf('def second')),
    source.slice(0, source.indexOf('def second')),
  );
  assert.match(edited.slice(edited.indexOf('def second')), /if type\(n\) is int:/);
  assert.equal(edited.match(/if type\(n\) is int:/g)?.length, 1);
});

test('the Python squares port edits only the focused function', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fast-anything-recipes-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const file = join(root, 'lib.py');
  writeFileSync(file, source);
  assert.equal(await recipe(root, attempt('second', { kind: 'port', language: 'cpp', tool: 'g++' })), true);
  const edited = readFileSync(file, 'utf8');
  assert.equal(
    edited.slice(0, edited.indexOf('def second')),
    source.slice(0, source.indexOf('def second')),
  );
  assert.match(edited.slice(edited.indexOf('def second')), /ctypes/);
  assert.equal(edited.match(/ctypes/g)?.length, 4);
});

test('the Python squares algorithm picks the same-named function nearest the focus line', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fast-anything-recipes-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const file = join(root, 'lib.py');
  const duplicate = source.replaceAll('first', 'squares').replaceAll('second', 'squares');
  writeFileSync(file, duplicate);
  const focus = { ...attempt('squares', { kind: 'local', strategy: 'algorithm' }).focus, line: 7 };
  assert.equal(
    await recipe(root, { ...attempt('squares', { kind: 'local', strategy: 'algorithm' }), focus }),
    true,
  );
  const edited = readFileSync(file, 'utf8');
  assert.equal(
    edited.slice(0, edited.lastIndexOf('def squares')),
    duplicate.slice(0, duplicate.lastIndexOf('def squares')),
  );
  assert.match(edited.slice(edited.lastIndexOf('def squares')), /if type\(n\) is int:/);
  assert.equal(edited.match(/if type\(n\) is int:/g)?.length, 1);
});

test('the Python squares algorithm keeps the rest of a CRLF file byte-identical', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fast-anything-recipes-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const file = join(root, 'lib.py');
  const crlf = [
    '# header',
    'def squares(n):',
    '    total = 0',
    '    for i in range(n):',
    '        total += i * i',
    '    return total',
    '',
    'def squares(n):',
    '    total = 0',
    '    for i in range(n):',
    '        total += i * i',
    '    return total',
    '# footer',
    '',
  ].join('\r\n');
  writeFileSync(file, crlf);
  const choice = { kind: 'local', strategy: 'algorithm' };
  const focus = { ...attempt('squares', choice).focus, line: 8 };
  assert.equal(await recipe(root, { ...attempt('squares', choice), focus }), true);
  const edited = readFileSync(file, 'utf8');
  const prefix = crlf.slice(0, crlf.lastIndexOf('def squares'));
  const suffix = crlf.slice(crlf.indexOf('\r\n# footer'));
  assert.equal(edited.slice(0, prefix.length), prefix);
  assert.equal(edited.slice(-suffix.length), suffix);
  assert.match(edited.slice(prefix.length), /if type\(n\) is int:/);
  assert.equal(edited.match(/if type\(n\) is int:/g)?.length, 1);
});

test('both squares recipes preserve CRLF inside a replacement between two namesakes', async (t) => {
  const block = source
    .slice(0, source.indexOf('def second'))
    .replace('first', 'squares')
    .replaceAll('\n', '\r\n');
  const prefix = '# header\r\n' + block;
  const suffix = block + '# footer\r\n';
  for (const choice of [
    { kind: 'local', strategy: 'algorithm' },
    { kind: 'port', language: 'cpp', tool: 'g++' },
  ]) {
    const root = mkdtempSync(join(tmpdir(), 'fast-anything-recipes-'));
    t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
    const file = join(root, 'lib.py');
    writeFileSync(file, prefix + block + suffix);
    // The focus is line 7, one line before the middle definition.
    assert.equal(await recipe(root, attempt('squares', choice)), true);
    const edited = readFileSync(file, 'utf8');
    assert.ok(edited.startsWith(prefix) && edited.endsWith(suffix));
    assert.match(edited.slice(prefix.length, -suffix.length), /if type\(n\) is int/);
    assert.ok(!edited.replaceAll('\r\n', '').includes('\n'));
  }
});
