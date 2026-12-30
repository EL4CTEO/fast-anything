import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { collectionRule } from '../dist/calls/collection-rules.js';
import { indexedCollection } from '../dist/collections.js';
import { recipe } from '../dist/recipes.js';

const integers = ['i8', 'u8', 'i16', 'u16', 'i32', 'u32', 'i64', 'u64', 'i128', 'u128', 'isize', 'usize'];
const count = `fn count(ids: &[i32]) -> usize {
    let mut seen = Vec::new();
    for x in ids {
        if !seen.contains(x) {
            seen.push(*x);
        }
    }
    seen.len()
}`;
const values = count
  .replace('count', 'values')
  .replace('usize', 'Vec<i32>')
  .replace('seen.len()', 'seen')
  .replace('in ids', 'in ids.iter()');
const focus = { file: 'main.rs', name: 'count', line: 1 };
const fallback = (source, name = '[workload]', line = 1) =>
  indexedCollection(source, { focus: { ...focus, name, line } });
const temporary = (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa-distinct-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
};

test('Rust workload fallback never rewrites data, nested code, ambiguous functions or shadowed types', () => {
  for (const source of [
    `const DATA: &str = r###"\n${count}\n"###;`,
    `/* /* nested */\n${count}\n*/`,
    `macro_rules! example { () => {\n${count}\n} }`,
    `fn other() {\n${count}\n}`,
    `${count}\n${count}`,
    `#![no_std]\n${count}`,
    `struct Vec;\n${count}`,
    `struct r#Vec;\n${count}`,
    `use other::Vec;\n${count}`,
    `use other::{/* ; */ Vec};\n${count}`,
    `use other::*;\n${count}`,
    `type i32 = f32;\n${count}`,
    count.replaceAll('i32', 'f32'),
    count.replace('if !', 'if '),
    count.replace('push(*x)', 'push(1)'),
    count.replace('push(*x);', 'push(*x); // comment'),
    count.replace('push(*x);', 'push(*x); log(x);'),
    count.replace('in ids', 'in OTHER'),
    count.replace('seen.len()', 'seen.capacity()'),
    count.replaceAll('seen', 'fa_membership'),
    count.replaceAll('seen', 'fa_remaining'),
    count.replaceAll('seen', 'fa_slot'),
    `mod Vec {}\n${count}`,
  ]) {
    assert.equal(fallback(source), undefined, source);
    assert.equal(
      collectionRule(source, {
        ...focus,
        line: source.slice(0, source.indexOf('fn count')).split('\n').length,
      }),
      undefined,
      source,
    );
  }
  assert.ok(fallback(`use std::vec::Vec;\n${count}`));
  assert.equal(fallback(count + '\n' + values), undefined);
  assert.equal(fallback(count, 'missing'), undefined);
  assert.equal(fallback(count, 'Other::count'), undefined);
  assert.equal(collectionRule(count, { ...focus, line: 2 }), undefined);
});

test('Rust distinct edits preserve the selected declaration and leave unmatched bytes intact', () => {
  const literal = `const DATA: &str = r#"\n${count}\n"#;\n`;
  const source = literal + 'pub ' + count.replaceAll('\n', '\r\n') + '\n' + values;
  const line = literal.split('\n').length;
  assert.equal(fallback(source, 'count', 2), undefined);
  const edited = fallback(source, 'count', line);
  assert.equal(fallback(source, 'count', 1), edited);
  assert.ok(edited.startsWith(literal + 'pub fn count(ids: &[i32]) -> usize {\r\n'));
  assert.ok(edited.endsWith('\n' + values));
  assert.equal(fallback(edited, 'count', line), undefined);
  for (const ty of integers) {
    const input = count.replaceAll('i32', ty);
    assert.equal(collectionRule(input, focus)?.rule.id, 'rust-distinct-count', ty);
  }
});

test('Rust selected rules recheck their IDs and support bottom-up grouped edits', async (t) => {
  const dir = temporary(t);
  const path = join(dir, focus.file);
  const source = count + '\n' + values;
  writeFileSync(path, source);
  const lower = { ...focus, name: 'values', line: 10 };
  const first = collectionRule(source, focus).rule;
  const second = collectionRule(source, lower).rule;
  assert.equal(second.id, 'rust-distinct-values');
  const attempt = {
    focus,
    choice: { kind: 'local', rewrite: first },
    additional: [{ focus: lower, rewrite: second }],
  };
  assert.equal(
    await recipe(dir, { ...attempt, choice: { kind: 'local', rewrite: { ...first, id: second.id } } }),
    false,
  );
  assert.equal(readFileSync(path, 'utf8'), source);
  assert.equal(await recipe(dir, attempt), true);
  assert.equal(
    readFileSync(path, 'utf8'),
    collectionRule(collectionRule(source, lower).source, focus).source,
  );
});

test('Rust distinct edits match counts and first occurrence order on duplicate, empty and extreme inputs', (t) => {
  if (spawnSync('rustc', ['--version'], { stdio: 'ignore' }).status !== 0)
    return t.skip('rustc unavailable');
  const cwd = temporary(t);
  const exe = join(cwd, process.platform === 'win32' ? 'test.exe' : 'test');
  const checks = integers.map((ty) => {
    const number = count.replaceAll('i32', ty);
    const list = values.replaceAll('i32', ty);
    return `{
        ${number}
        ${list}
        ${fallback(number).replace('fn count', 'fn indexed_count')}
        ${fallback(list).replace('fn values', 'fn indexed_values')}
        let mut input = Vec::new();
        for n in [0, 1, 254, 255, 256, 257, 512] {
            input.clear();
            input.extend((0..n).map(|i| i as ${ty}));
            assert_eq!(count(&input), indexed_count(&input));
            assert_eq!(values(&input), indexed_values(&input));
            input.extend([0, ${ty}::MAX, ${ty}::MIN, 1, ${ty}::MAX]);
            input.extend((0..n).rev().map(|i| i as ${ty}));
            assert_eq!(count(&input), indexed_count(&input));
            assert_eq!(values(&input), indexed_values(&input));
        }
    }`;
  });
  const source = `fn main() {
${checks.join('\n')}
}`;
  writeFileSync(join(cwd, focus.file), source);
  const options = { cwd, encoding: 'utf8', timeout: 120_000 };
  const build = spawnSync('rustc', ['--edition=2024', focus.file, '-o', exe], options);
  assert.equal(build.status, 0, build.error?.message ?? build.stderr);
  const result = spawnSync(exe, [], options);
  assert.equal(result.status, 0, result.error?.message ?? result.stderr);
});
