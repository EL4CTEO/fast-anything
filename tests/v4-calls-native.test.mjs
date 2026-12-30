import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { go } from '../dist/calls/go.js';
import { rust } from '../dist/calls/rust.js';
import { records, suite, answers, compare, verifyBaseline } from '../dist/calls/evidence.js';

const goText = `package main
// func work(a int) int {
const s = \`} func work(x int) int { return 1 } /*\`
func (r Reader[T]) method(n int) int { return n }
func work(a, b []uint16, ok bool, x [4]string) (x1, x2 int) {
    return 1, 2
}`;

const rustText = `/* /* nested */ fn work(n:i32)->i32 {n} */
const EX: &[u8] = br##" } fn work(x:i32) {} "##;
macro_rules! example { () => { fn inside(x:i32) {} } }
impl Reader { fn method(n: i32) {} }
#[inline]
pub(crate) fn work(mut x: Vec<String>, n: &mut [i32; 2], bonus: f64,) -> usize {
    let slash = '}'; x.len()
}`;

test('native discovery skips comments, raw literals, macros and methods and keeps original line numbers', () => {
  const tests = [
    [go, 'a.go', goText, 5, ['uints', 'uints', 'bool', 'strings'], [null, null, null, 4]],
    [rust, 'a.rs', rustText, 6, ['strings', 'ints', 'float'], [null, 2, null]],
  ];
  for (const [adapter, file, text, line, parameters, parameterLengths] of tests) {
    const declarations = adapter.discover(text, file);
    assert.equal(declarations.length, 1);
    const [target] = declarations;
    assert.deepEqual(
      { ...target, signature: undefined },
      { name: 'work', line, parameters, parameterLengths, signature: undefined },
    );
    const crlf = text.replaceAll('\n', '\r\n').replaceAll(', ', ',  ');
    assert.deepEqual(adapter.discover(crlf, file), declarations);
    const edited = adapter.instrument(crlf, file, target, 'replay');
    assert.ok(edited.includes('FAST_ANYTHING_INPUT'));
    assert.deepEqual(adapter.discover(edited, file), []);
    assert.deepEqual(adapter.discover(text, file + '.txt'), []);
    for (const changed of [
      { line: line + 1 },
      { name: 'other' },
      { signature: '' },
      { parameters: [] },
      { parameterLengths: undefined },
    ])
      assert.equal(adapter.instrument(text, file, { ...target, ...changed }, 'record'), undefined);
  }
});

test('native adapters decline ambiguous, shadowed, incomplete and unsupported declarations', () => {
  const cases = [
    [
      go,
      'a.go',
      'package main\n',
      'func work(n int) int { return n }',
      [
        'func work(n chan int) int { return 1 }',
        'func (x T[K]) work(n int) int { return n }',
        'func work(work int) int {return work}',
        'func work[T any](t T) T { return t }',
        'func work(a ...int) {}',
        'func work(_ int) {}',
        'func work(m map[int]func()) {}',
        'func work(m interface{}) {}',
        'func work(m any) {}',
        'func work(m error) {}',
        'func init() {}',
        'func main() {}',
        'func work(n int) int {',
      ],
      ['type int int64', 'var _faV4Original int', 'import . "bad"'],
    ],
    [
      rust,
      'a.rs',
      '',
      'fn work(n:i32)->i32 {n}',
      [
        'fn work(n:&str)->&str {n}',
        'impl T { fn work(n:i32){} }',
        'fn work(work:i32){}',
        'fn work<T>(a:T){}',
        'unsafe fn work(x:i32){}',
        'async fn work(x:i32){}',
        'const fn work(x:u32){}',
        'extern "C" fn work(x:i32){}',
        'fn work(x: *const u8) {}',
        'fn work(_: i32){}',
        'fn main(){}',
        'fn work(x:i32){',
      ],
      ['type i32 = i64;', 'const __fast_anything_v4: i32=1;', '#![no_std]'],
    ],
  ];
  for (const [adapter, file, prefix, valid, bad, shadows] of cases) {
    const original = prefix + valid;
    const [target] = adapter.discover(original, file);
    assert.ok(target);
    for (const text of [
      ...bad,
      ...shadows.map((s) => s + '\n' + valid),
      valid + '\n' + valid,
      valid + '\n' + bad[0],
      valid + '\n' + bad[1],
      valid + '\n/*',
    ]) {
      assert.deepEqual(adapter.discover(prefix + text, file), [], text);
      assert.equal(adapter.instrument(prefix + text, file, target, 'record'), undefined);
    }
  }
});

const enabled = new Map([
  [go, spawnSync('go', ['version']).status === 0],
  [rust, spawnSync('rustc', ['--version']).status === 0],
]);
function check(adapter, title, fn) {
  const language = adapter.languages[0];
  test(
    language + ' ' + title,
    { skip: !enabled.get(adapter) && 'requires ' + language + ' toolchain' },
    (t) => {
      const cwd = mkdtempSync(join(tmpdir(), 'fa-v4-native-'));
      t.after(() => rmSync(cwd, { recursive: true, force: true, maxRetries: 5 }));
      const file = adapter === go ? 'main.go' : 'main.rs';
      const input = join(cwd, 'in.jsonl'),
        output = join(cwd, 'out.jsonl');
      const env = {
        ...process.env,
        GOWORK: 'off',
        FAST_ANYTHING_INPUT: input,
        FAST_ANYTHING_OUTPUT: output,
      };
      function compile(source, mode, name) {
        const [binding] = adapter.discover(source, file).filter((b) => !name || b.name === name);
        assert.ok(binding);
        const edited = adapter.instrument(source, file, binding, mode);
        writeFileSync(join(cwd, file), edited);
        const exe = join(cwd, mode + (process.platform === 'win32' ? '.exe' : ''));
        const args = adapter === go ? ['build', '-o', exe, file] : ['-O', file, '-o', exe];
        const build = spawnSync(adapter === go ? 'go' : 'rustc', args, {
          cwd,
          env,
          encoding: 'utf8',
          timeout: 120_000,
        });
        assert.equal(build.status, 0, build.error?.message ?? build.stderr);
        return (payload = '', fail = false) => {
          writeFileSync(input, payload);
          rmSync(output, { force: true });
          const run = spawnSync(exe, [], { cwd, env, encoding: 'utf8', timeout: 30_000 });
          assert.ifError(run.error);
          assert.equal(run.stderr, '');
          assert.equal(run.status, fail ? 1 : 0);
          if (fail) {
            assert.equal(existsSync(output), false);
            return;
          }
          if (mode === 'replay') assert.equal(run.stdout, '');
          const data = readFileSync(output, 'utf8');
          assert.ok(Buffer.byteLength(data) <= (mode === 'record' ? 8 : 32) * 1024 * 1024);
          const rows = data
            .trimEnd()
            .split('\n')
            .map((line) => JSON.parse(line));
          if (mode === 'record') {
            assert.ok(rows.length <= 16);
            for (const row of rows) {
              assert.ok(Number.isSafeInteger(row.ns) && row.ns >= 0);
              delete row.ns;
            }
          }
          return { data, rows, stdout: run.stdout.trimEnd() };
        };
      }
      fn(compile, file, language);
    },
  );
}

check(rust, 'bounds repeated rejected snapshots while keeping later small calls', (compile) => {
  const source = `fn count(xs: &[u32]) -> usize { xs.len() }
fn main() {
    let large = vec![123456789u32; 250000];
    let mut total = count(&[1, 2]);
    for _ in 0..8 { total += count(&large); }
    // A wide snapshot is no longer attempted after too many rejected bytes.
    total += count(&[8; 500]);
    total += count(&[7]);
    println!("{}", total);
}`;
  const report = compile(source, 'record', 'count')();
  assert.equal(report.stdout, '2000503');
  assert.deepEqual(report.rows, [
    { args: [[1, 2]], value: 2, after: [[1, 2]] },
    { args: [[7]], value: 1, after: [[7]] },
  ]);
});

check(rust, 'small unrepresentable values do not consume the successful sample count', (compile) => {
  const source = `fn count(xs: &[u64]) -> usize { xs.len() }
fn main() {
    let mut total = 0;
    for _ in 0..100 { total += count(&[u64::MAX]); }
    for i in 0..25 { total += count(&[i]); }
    println!("{}", total);
}`;
  const report = compile(source, 'record', 'count')();
  assert.equal(report.stdout, '125');
  assert.deepEqual(
    report.rows.map((row) => row.args[0][0]),
    Array.from({ length: 16 }, (_, i) => i),
  );
});

const goShop = `package main

import (
	"errors"
	"fmt"
)

type Level int

type Order struct {
	ID    int
	Tags  []string
	price float64
	level Level
	next  *Order
}

type Report struct {
	Count  int
	ByID   map[int]float64
	Names  map[string][]string
	First  *Order
	Scores [2]float32
}

type Shop struct {
	orders []Order
	calls  int
}

func (s *Shop) Audit(wanted Level, skip map[string]bool, limit *int) (*Report, error) {
	s.calls++
	if limit != nil && *limit < 0 {
		return nil, errors.New("negative limit")
	}
	report := &Report{ByID: map[int]float64{}, Names: map[string][]string{}}
	for i := range s.orders {
		o := &s.orders[i]
		if o.level != wanted || len(o.Tags) > 0 && skip[o.Tags[0]] {
			continue
		}
		report.Count++
		report.ByID[o.ID] = o.price
		report.Names[fmt.Sprint(o.ID%2)] = append(report.Names[fmt.Sprint(o.ID%2)], o.Tags...)
		if report.First == nil {
			report.First = o
		}
		report.Scores[i%2] += float32(o.price)
	}
	if limit != nil {
		*limit = report.Count
	}
	return report, nil
}

func (o Order) Cost(extra float64) float64 { return o.price + extra }

func shared(a, b *Order) int { a.ID++; return a.ID + b.ID }

func main() {
	tail := &Order{ID: 9, price: 1}
	shop := &Shop{orders: []Order{
		{ID: 1, Tags: []string{"a", "b"}, price: 9.5, level: 1, next: tail},
		{ID: 2, price: 1, level: 0},
		{ID: 3, Tags: []string{"c \\"q\\" ☃"}, price: 0.25, level: 1},
	}}
	limit := 5
	first, _ := shop.Audit(1, map[string]bool{"zzz": true}, &limit)
	second, _ := shop.Audit(1, map[string]bool{"a": true}, nil)
	bad := -1
	_, err := shop.Audit(1, nil, &bad)
	fmt.Println(first.Count, second.Count, limit, err, shop.orders[0].Cost(0.5), shared(tail, tail), shared(tail, &shop.orders[1]))
}
`;

check(go, 'replays methods with structs, maps, pointers, private fields and errors', (compile) => {
  assert.deepEqual(
    go.discover(goShop, 'main.go').map((b) => [b.name, b.parameters.join()]),
    [
      ['Audit', 'json,json,json,json'],
      ['Cost', 'json,float'],
      ['shared', 'json,json'],
    ],
  );
  const tail = { ID: 9, Tags: null, price: 1, level: 0, next: null };
  const orders = [
    { ID: 1, Tags: ['a', 'b'], price: 9.5, level: 1, next: tail },
    { ID: 2, Tags: null, price: 1, level: 0, next: null },
    { ID: 3, Tags: ['c "q" ☃'], price: 0.25, level: 1, next: null },
  ];
  const printed = '2 1 2 negative limit 10 20 13';
  const { rows, stdout } = compile(goShop, 'record', 'Audit')();
  assert.equal(stdout, printed);
  const value = {
    Count: 2,
    ByID: [
      [1, 9.5],
      [3, 0.25],
    ],
    Names: [['1', ['a', 'b', 'c "q" ☃']]],
    First: orders[0],
    Scores: [9.75, 0],
  };
  assert.deepEqual(rows, [
    {
      args: [{ orders, calls: 0 }, 1, [['zzz', true]], 5],
      value: [value, null],
      after: [{ orders, calls: 1 }, 1, [['zzz', true]], 2],
    },
    {
      args: [{ orders, calls: 1 }, 1, [['a', true]], null],
      value: [
        {
          ...value,
          Count: 1,
          ByID: [[3, 0.25]],
          Names: [['1', ['c "q" ☃']]],
          First: orders[2],
          Scores: [0.25, 0],
        },
        null,
      ],
      after: [{ orders, calls: 2 }, 1, [['a', true]], null],
    },
    {
      args: [{ orders, calls: 2 }, 1, null, -1],
      value: [null, { Error: 'negative limit' }],
      after: [{ orders, calls: 3 }, 1, null, -1],
    },
  ]);
  const replay = compile(goShop, 'replay', 'Audit');
  const lines = (...cases) => cases.map((c) => JSON.stringify(c) + '\n').join('');
  assert.deepEqual(
    replay(lines(...rows.map((row) => row.args))).rows,
    rows.map(({ value, after }) => ({ value, after })),
  );
  // What does not fit the declared types fails closed.
  for (const bad of [
    [{ orders }, 1, null, null],
    [{ orders, calls: 0, extra: 1 }, 1, null, null],
    [{ orders, calls: 1.5 }, 1, null, null],
    [
      { orders, calls: 0 },
      1,
      [
        ['a', true],
        ['a', false],
      ],
      null,
    ],
    [{ orders, calls: 0 }, 1, { a: true }, null],
    [{ orders: [{ ...orders[1], level: 'x' }], calls: 0 }, 1, null, null],
  ])
    replay(lines(bad), true);
  // A value receiver is recorded as a value; one object passed twice is not recorded.
  const cost = compile(goShop, 'record', 'Cost')();
  assert.equal(cost.stdout, printed);
  assert.deepEqual(cost.rows, [{ args: [orders[0], 0.5], value: 10, after: [orders[0], 0.5] }]);
  const twice = compile(goShop, 'record', 'shared')();
  assert.equal(twice.stdout, printed);
  assert.deepEqual(twice.rows, [
    {
      args: [{ ...tail, ID: 10 }, orders[1]],
      value: 13,
      after: [{ ...tail, ID: 11 }, orders[1]],
    },
  ]);
});

for (const adapter of [go, rust]) {
  check(
    adapter,
    'records the real example and replays typed slice cases at first entry',
    (compile, file, language) => {
      const source = readFileSync(new URL('../examples/' + language + '/' + file, import.meta.url), 'utf8');
      const { rows, stdout } = compile(source, 'record')();
      const isGo = adapter === go;
      assert.equal(stdout, isGo ? '205000' : '70000');
      assert.equal(rows.length, isGo ? 16 : 1);
      assert.equal(rows[0].args[0].length, isGo ? 8000 : 100000);
      assert.deepEqual(rows[0].after, rows[0].args);
      assert.equal(isGo ? rows[0].value.length : rows[0].value, isGo ? 4100 : 70000);
      const replay = compile(source, 'replay');
      const expected = [
        { value: isGo ? [3, -2] : 2, after: [[3, -2, 3]] },
        { value: isGo ? null : 0, after: [[]] },
        { value: isGo ? [3, -2] : 2, after: [[3, -2, 3]] },
      ];
      assert.deepEqual(replay('[[3,-2,3]]\n[[]]\n[[3,-2,3]]\n').rows, expected);
      for (const bad of ['[]\n', '[[null]]\n', '[[1.5]]\n', '[[9007199254740992]]\n', '[[3]] trailing\n'])
        replay(bad, true);
    },
  );
}

check(
  go,
  'preserves nil, byte slices, named results, recursion, wide integers and parameter rebinding',
  (compile) => {
    const source = String.raw`package main
import ("encoding/json"; "fmt"; "math"; "os")
func work(a []byte, n uint8, s string, x [2]int16, v float64) (out []byte, text string, big uint64) {
    if n > 0 { return work(a,n-1,s,x,v) }
    if len(a)>0 { a[0]+=byte(x[0]) }
    out=a
    a=nil
    return out, s, math.MaxUint64
}
func main() {
    _ = json.Valid; _ = os.Getenv
    fmt.Println(work([]byte{1,2},1,"雪\n",[2]int16{4,5},math.Copysign(0,-1)))
}`;
    const { rows, stdout } = compile(source, 'record')();
    assert.match(stdout, /^\[5 2\]/);
    const wide = '18446744073709551615';
    const expected = (n) => ({
      args: [[1, 2], n, '雪\n', [4, 5], -0],
      value: [[5, 2], '雪\n', wide],
      after: [[5, 2], n, '雪\n', [4, 5], -0],
    });
    assert.deepEqual(rows, [expected(0), expected(1)]);
    const replay = compile(source, 'replay');
    const text = '😇\\"); panic("never")';
    const payload = [null, [], [1, 2]]
      .map((a) => JSON.stringify([a, 1, text, [4, 5], 0]))
      .join('\n')
      .replaceAll('😇', '\\ud83d\\ude07');
    assert.deepEqual(
      replay(payload).rows,
      [null, [], [5, 2]].map((a) => ({ value: [a, text, wide], after: [a, 1, text, [4, 5], 0] })),
    );
    for (const bad of [
      '[[256],0,"",[1,2],0]',
      '[[],null,"",[1,2],0]',
      '[[],0,"",[1],0]',
      '[[],0,"\\ud800",[1,2],0]',
      '["aA==",0,"",[1,2],0]',
    ])
      replay(bad, true);
  },
);

check(rust, 'preserves borrowed mutations, moved values, Unicode and exact u128 outputs', (compile) => {
  const source = String.raw`#![deny(warnings)]
#[inline]
pub(crate) fn work(a:&mut [u8], mut words: Vec<String>, s:&str, x:&[i16;2], v:f32, yes:bool) -> u128 {
    if yes && !a.is_empty() { a[0]+=x[0] as u8; }
    words.push(s.to_string());
    u128::MAX - words.len() as u128 + v as u128
}
fn main() {
    println!("{}",work(&mut [3,4],vec!["雪\n".into()],"😇", &[1,2],-0.0,true));
}`;
  const value = String((1n << 128n) - 3n);
  const before = [[3, 4], ['雪\n'], '😇', [1, 2], -0, true];
  const after = before.with(0, [4, 4]);
  const { rows, stdout } = compile(source, 'record')();
  assert.equal(stdout, value);
  assert.deepEqual(rows, [{ args: before, value, after }]);
  const replay = compile(source, 'replay');
  const payload = '[[3,4],["雪\\n"],"\\ud83d\\ude07",[1,2],-0,true]';
  assert.deepEqual(replay(payload).rows, [{ value, after }]);
  for (const bad of ['[3,4]', '\\ude07', '[1,2]', 'true']) replay(payload.replace(bad, 'null'), true);
  replay(payload.replace('[3,4]', '[256]'), true);
  replay(payload.replace('true', 'true,false'), true);
});

check(
  rust,
  'records and replays structs, methods, options, tuples, results and unit enums',
  (compile, file) => {
    const source = String.raw`#![deny(warnings)]
type V3 = [f64; 3];
pub enum Mode { Sum, Max }
pub struct Point(pub f32, pub f32);
pub struct Mesh {
    pub co: Vec<f32>,
    pub uv: Option<Vec<f32>>,
    origin: V3,
    pub tags: Vec<(String, u8)>,
}
pub struct Report { pub total: f64, pub count: usize, pub first: Option<Point> }
impl Mesh {
    pub fn scale(&mut self, by: f32, mode: Mode) -> Result<Report, String> {
        if by == 0.0 { return Err("zero".into()) }
        for v in &mut self.co { *v *= by; }
        let total = match mode {
            Mode::Sum => self.co.iter().map(|v| *v as f64).sum(),
            Mode::Max => self.co.iter().fold(0.0f64, |a, v| a.max(*v as f64)),
        };
        let first = self.uv.as_ref().map(|u| Point(u[0], u[1]));
        Ok(Report { total, count: self.co.len() + self.tags.len(), first })
    }
    fn len(&self) -> usize { self.co.len() }
}
fn audit(m: &Mesh, shift: V3, limit: (usize, bool)) -> Option<Report> {
    if m.len() > limit.0 || !limit.1 { return None }
    Some(Report { total: m.origin[2] + shift[0], count: m.len(), first: None })
}
fn main() {
    let mut m = Mesh { co: vec![1.5, 0.1], uv: Some(vec![0.25, 0.5]), origin: [0.0, 1.0, 2.0], tags: vec![("a\"".into(), 7)] };
    let a = audit(&m, [0.5, 0.0, 0.0], (2, true)).unwrap();
    let none = audit(&m, [0.5, 0.0, 0.0], (1, true)).is_none();
    let r = m.scale(2.0, Mode::Sum).ok().unwrap();
    let max = m.scale(1.0, Mode::Max).ok().unwrap().total;
    println!("{} {} {} {} {} {}", a.total, none, r.total, r.count, r.first.unwrap().1, max);
}`;
    assert.deepEqual(
      rust.discover(source, file).map((b) => [b.name, b.line, b.parameters.join()]),
      [
        ['audit', 25, 'json,json,json'],
        ['Mesh::scale', 13, 'json,float,json'],
        ['Mesh::len', 23, 'json'],
      ],
    );
    const mesh = { co: [1.5, 0.1], uv: [0.25, 0.5], origin: [0, 1, 2], tags: [['a"', 7]] };
    const doubled = { ...mesh, co: [3, 0.2] };
    const report = { total: 3.2000000029802322, count: 3, first: [0.25, 0.5] };

    const audited = compile(source, 'record', 'audit')();
    assert.equal(audited.stdout, '2.5 true 3.2000000029802322 3 0.5 3');
    assert.deepEqual(audited.rows, [
      {
        args: [mesh, [0.5, 0, 0], [2, true]],
        value: { total: 2.5, count: 2, first: null },
        after: [mesh, [0.5, 0, 0], [2, true]],
      },
      { args: [mesh, [0.5, 0, 0], [1, true]], value: null, after: [mesh, [0.5, 0, 0], [1, true]] },
    ]);
    const scaled = compile(source, 'record', 'Mesh::scale')();
    assert.deepEqual(scaled.rows, [
      { args: [mesh, 2, 'Sum'], value: { Ok: report }, after: [doubled, 2, 'Sum'] },
      { args: [doubled, 1, 'Max'], value: { Ok: { ...report, total: 3 } }, after: [doubled, 1, 'Max'] },
    ]);

    const replay = compile(source, 'replay', 'Mesh::scale');
    const input = JSON.stringify([mesh, 2, 'Sum']);
    assert.deepEqual(replay(input + '\n' + JSON.stringify([mesh, 0, 'Max'])).rows, [
      { value: { Ok: report }, after: [doubled, 2, 'Sum'] },
      { value: { Err: 'zero' }, after: [mesh, 0, 'Max'] },
    ]);
    for (const bad of [
      ['"Sum"', '"Other"'],
      ['"origin"', '"start"'],
      ['[0.25,0.5]', '[null]'],
      ['7]', '7,8]'],
    ])
      replay(input.replace(...bad), true);
    const whole = compile(source, 'replay', 'audit');
    assert.deepEqual(whole(JSON.stringify([{ ...mesh, uv: null }, [1, 0, 0], [9, true]])).rows, [
      { value: { total: 3, count: 2, first: null }, after: [{ ...mesh, uv: null }, [1, 0, 0], [9, true]] },
    ]);

    // Generic, borrowed and recursive types, and types with private fields from
    // another file, are left to the whole-workload check.
    for (const text of [
      'struct A<T> { v: T }\nfn work(a: A<u8>) {}',
      "struct A<'a> { v: &'a str }\nfn work(a: &A) {}",
      'struct A { next: Vec<A> }\nfn work(a: &A) {}',
      'struct A { f: fn() }\nimpl A { fn work(&self) {} }',
      'struct A { v: u8 }\nimpl A { fn work(self: Box<Self>) {} }',
      'fn work(a: Option<Option<u8>>) {}',
      'fn work(a: &Missing) {}',
    ])
      assert.deepEqual(rust.discover(text, file), [], text);
  },
);

test('rust reads a struct that another file of the crate defines', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-v4-crate-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  mkdirSync(join(root, 'geom', 'src', 'deep'), { recursive: true });
  writeFileSync(join(root, 'geom', 'Cargo.toml'), '[package]\nname = "geom"\n');
  writeFileSync(
    join(root, 'geom', 'src', 'lib.rs'),
    'pub struct Mesh { pub co: Vec<f32>, pub kind: Kind }\npub enum Kind { Open }\n',
  );
  writeFileSync(join(root, 'geom', 'src', 'deep', 'hidden.rs'), 'pub struct Hidden { pub a: u8, b: u8 }\n');
  const text =
    'use crate::{Mesh, Hidden};\npub fn islands(m: &Mesh) -> Vec<u32> { vec![] }\nfn hidden(h: &Hidden) {}\n';
  writeFileSync(join(root, 'geom', 'src', 'uv.rs'), text);
  assert.deepEqual(rust.discover(text, 'geom/src/uv.rs'), []);
  const found = rust.discover(text, 'geom/src/uv.rs', root);
  // A nested type of another file may not be imported here, so Kind stops Mesh.
  assert.deepEqual(found, []);
  writeFileSync(
    join(root, 'geom', 'src', 'lib.rs'),
    'pub struct Mesh { pub co: Vec<f32>, pub uv: Option<Vec<f32>> }\n',
  );
  const [binding, ...rest] = rust.discover(text, 'geom/src/uv.rs', root);
  assert.deepEqual(rest, []);
  assert.equal(binding.signature, 'islands(&Mesh)->(Vec<u32>)');
  const edited = rust.instrument(text, 'geom/src/uv.rs', binding, 'replay', undefined, root);
  assert.ok(edited.includes('impl Get for super::Mesh'));
});

for (const adapter of [rust, go]) {
  check(
    adapter,
    'skips unsupported captures and detects a changed mutation on a void call',
    (compile, file) => {
      const source =
        adapter === go
          ? `package main
func touch(a []int, n uint64) { if len(a)>0 { a[0]++ } }
func main() {
    touch([]int{5}, 9007199254740992)
    large:=make([]int,250000)
    for i:=range large { large[i]=123456789 }
    touch(large,1)
    touch([]int{4},1)
}`
          : `fn touch(a:&mut [i32], _n:u64) { if !a.is_empty(){ a[0]+=1; } }
fn main() {
    touch(&mut [5], 9007199254740992);
    touch(&mut vec![123456789;250000],1);
    touch(&mut [4],1);
}`;
      const observed = { value: null, after: [[5], 1] };
      const recorded = compile(source, 'record')();
      assert.deepEqual(recorded.rows, [{ args: [[4], 1], ...observed }]);
      const replay = compile(source, 'replay');
      assert.deepEqual(replay('[[4],1]\n').rows, [observed]);
      replay('[[1],9007199254740992]\n', true);
      const [binding] = adapter.discover(source, file);
      const calls = records(recorded.data, binding);
      const cases = suite(binding, calls);
      const reference = answers(replay(cases.payload).data, cases, true);
      verifyBaseline(calls, cases, reference);
      const edited = source.replace(adapter === go ? 'a[0]++' : 'a[0]+=1', 'a[0]+=2');
      const candidate = compile(edited, 'replay')(cases.payload);
      assert.throws(() => compare(reference, answers(candidate.data, cases, false)), /argument mutation/);
    },
  );
}
