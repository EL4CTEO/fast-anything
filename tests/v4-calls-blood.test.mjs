import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { blood } from '../dist/calls/blood.js';
import { answers, records, suite } from '../dist/calls/evidence.js';

const prefix = 'FA_' + 'a'.repeat(24) + '_';
const source = `namespace shop

@derive(Eq, std.Json)
pub struct Line { sku: str, qty: u64 }

/// Counts pairs. "fn fake(x: u64) -> u64 {" is only text here.
pub fn duplicates(xs: Vec<u64>, by: f64) -> u64 {
    let n: u64 = 0
    let _odd: str = "\${"}"} { ' $$"
    let _quote: u8 = '"'
    for x in xs { for y in xs { if x == y { n += 1 } } }
    n
}
pub fn grow(mut xs: Vec<i64>, move names: Vec<str>) -> str {
    xs.push(-3)
    names.push("é $1")
    std.json.encode<Vec<str>>(names)
}
fn Line.total(l: Line, wide: bool) -> u64 {
    if wide { 18446744073709551615 } else { l.qty }
}
fn sum(xs: [u64]) -> u64 {
    let n: u64 = 0
    for x in xs { n += x }
    n
}
fn longest(names: [str], fallback: Option<str>) -> Option<str> {
    if names.len() > 0 { .Some(names[0].clone()) } else { fallback }
}
fn risky(x: u64) -> u64 fails { std.Malformed } { x }
fn say(x: u64) needs { std.sys.Stdio } fails { std.sys.IoError } { std.sys.Stdio.write_out("$x")? }
fn any<T: Copy>(x: T) -> T { x }

pub fn main() needs { std.sys.Stdio } fails { std.sys.IoError } {
    std.sys.Stdio.write_out("\${duplicates([1, 2, 2], 0.5)}\\n")?
}
`;
const target = (name) => blood.discover(source, 'main.blood').find((b) => b.name === name);

test('Blood functions that need nothing but their arguments can be replayed', () => {
  assert.deepEqual(
    blood.discover(source, 'main.blood').map((b) => [b.name, b.line, b.parameters]),
    [
      ['duplicates', 7, ['uints', 'float']],
      ['grow', 14, ['ints', 'strings']],
      ['Line.total', 19, ['json', 'bool']],
      ['sum', 22, ['uints']],
      ['longest', 27, ['strings', 'json']],
    ],
  );
  assert.deepEqual(blood.discover(source, 'main.txt'), []);
  assert.deepEqual(blood.discover(source + '}', 'main.blood'), [], 'unbalanced source is left alone');
  assert.deepEqual(
    blood
      .discover(source + '\nfn sum(xs: [u8]) -> u64 { 0 }\n', 'main.blood')
      .filter((b) => b.name === 'sum'),
    [],
    'a name declared twice is ambiguous',
  );
  assert.equal(blood.entry('replay'), 'fa_v5.main');
  assert.equal(blood.entry('record'), undefined);
});

const compiler = process.env.FAST_ANYTHING_BLOOD ?? 'blood';
const env = { ...process.env, BLOOD_NO_UPDATE: '1' };
const missing = spawnSync(compiler, ['--version'], { env }).status !== 0 && 'needs blood';

test('Blood replays typed values in its own virtual machine', { skip: missing }, (t) => {
  const cwd = mkdtempSync(join(tmpdir(), 'fa-blood-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true, maxRetries: 4 }));
  writeFileSync(
    join(cwd, 'package.blood'),
    'Package { name: "shop", version: "0.1.0", entry: "shop.main" }\n',
  );
  const run = (...args) => {
    const done = spawnSync(compiler, args, { cwd, env, encoding: 'utf8', timeout: 60_000 });
    return { ok: done.status === 0, text: done.stdout + done.stderr };
  };
  const cases = [
    ['duplicates', [[1, 2, 2], 0.5], '5', ['[1,2,2]', '0.5']],
    [
      'grow',
      [[5], ['a"\\\n', '$x ${y} ü']],
      JSON.stringify(JSON.stringify(['a"\\\n', '$x ${y} ü', 'é $1'])),
      ['[5,-3]', JSON.stringify(['a"\\\n', '$x ${y} ü'])],
    ],
    ['Line.total', [{ sku: 'k', qty: 4 }, true], '18446744073709551615', ['{"sku":"k","qty":4}', 'true']],
    ['sum', [[1, 2]], '3', ['[1,2]']],
    ['longest', [['ab', 'c'], null], '"ab"', ['["ab","c"]', 'null']],
  ];
  for (const [name, args, value, after] of cases) {
    const binding = target(name);
    const inline = { prefix };
    writeFileSync(
      join(cwd, 'main.blood'),
      blood.instrument(source, 'main.blood', binding, 'record', inline),
    );
    const recording = run('check');
    assert.ok(recording.ok, name + ' records: ' + recording.text);

    const inputs = suite(binding, records(JSON.stringify({ args }) + '\n', binding), false);
    const replay = blood.instrument(source, 'main.blood', binding, 'replay', {
      prefix,
      payload: inputs.payload,
    });
    // Once forwards and once backwards.
    const row = prefix + JSON.stringify({ value, after }) + '\n';
    const text =
      '"' +
      (row + row)
        .replaceAll('\\', '\\\\')
        .replaceAll('"', '\\"')
        .replaceAll('\n', '\\n')
        .replaceAll('$', '$$$$') +
      '"';
    writeFileSync(
      join(cwd, 'main.blood'),
      replay + `\ntest "answers" { assert shop.fa_v5_answers()? == ${text} }\n`,
    );
    const checked = run('check');
    assert.ok(checked.ok, name + ' replays: ' + checked.text);
    const played = run('test', '--engine', 'vm');
    assert.match(played.text, /passed=1 failed=0/, name + ': ' + played.text);
    answers((row + row).replaceAll(prefix, ''), inputs, true);
  }
});
