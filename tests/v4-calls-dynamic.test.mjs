import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { lua } from '../dist/calls/lua.js';
import { luau } from '../dist/calls/luau.js';
import { tcl } from '../dist/calls/tcl.js';
import { perl } from '../dist/calls/perl.js';
import { answers, compare, records, suite, verifyBaseline } from '../dist/calls/evidence.js';

function tool(names, argv, input = '') {
  return names.find(
    (cmd) => spawnSync(cmd, argv, { input, windowsHide: true, timeout: 10000 }).status === 0,
  );
}
const runtimes = [
  {
    adapter: perl,
    file: 'main.pl',
    command: tool(
      ['perl'],
      ['-MJSON::PP', '-MB', '-MScalar::Util', '-MConfig', '-e', 'exit($Config{ivsize} < 8 ? 1 : 0)'],
    ),
    source: `use strict;
use warnings;
sub change {
    my ($xs,$n,$label)=@_;
    $xs->[0]+=$n if @$xs;
    return [$label,$n];
}
my $xs=[4,5];
my $result=change($xs,-3,"007");
print $xs->[0];`,
    mutation: '$xs->[0]+=$n if @$xs;',
    recursive: `sub fib { my $n=shift; return $n if $n<2; return fib($n-1)+fib($n-2); }
print fib(6);`,
    many: `sub count_it { my ($x)=@_; return 9007199254740993; }
my $cycle=[];
push @$cycle,$cycle;
count_it($cycle);
count_it({x=>1});
count_it(1.5);
count_it(9007199254740992);
count_it("x" x 2097153);
for my $i (0..20) { count_it($i); }
print "done";`,
    unsupported: [
      'package A; sub work {my ($x)=@_;return $x;}',
      'sub work {my ($x)=@_;} sub work {my @rest=@_;}',
      'if (1) { sub work {my $x=shift;} }',
      'sub work ($) {my $x=shift;}',
      'sub work {my $x=shift;return wantarray ? (1,2) : 1;}',
      'sub work {my $x=shift;}\n*work = sub {1};',
      'my $text=<<HERE;\nsub work {my $x=shift;}\nHERE',
      '# sub work {my $x=shift;}\nmy $s="sub work {my $x=shift;}";',
    ],
  },
  {
    adapter: lua,
    file: 'main.lua',
    command: tool(
      ['lua', 'lua5.4', 'lua5.5', 'lua5.3'],
      ['-e', "assert(math.type(1)=='integer' and math.maxinteger > 9007199254740991)"],
    ),
    source: `local function change(xs,n,label)
  if #xs>0 then xs[1]=xs[1]+n end
  return {label,n}
end
local xs={4,5}
local result=change(xs,-3,"007")
print(xs[1])`,
    mutation: 'if #xs>0 then xs[1]=xs[1]+n end',
    recursive: `function fib(n)
  if n<2 then return n end
  return fib(n-1)+fib(n-2)
end
print(fib(6))`,
    many: `local function count_it(x) return 9007199254740993 end
local cycle={}
cycle[1]=cycle
count_it(cycle)
count_it({x=1,[1]=2})
count_it({[2]=1})
count_it(setmetatable({},{__len=function() error("touched") end}))
count_it(1/0)
count_it(9007199254740993)
count_it(string.rep("x",2097153))
for i=0,20 do count_it(i) end
print("done")`,
    unsupported: [
      'local function work(x,...) return x end',
      'if true then function work(x) return x end end',
      'function work(x) end; local function work(...) end',
      'function work(x) end; work=other',
      'local function work(work) end',
      '--[=[function work(x) end]=]\nlocal s = [[function work(x) end]]',
      'local s = "function work(x) end"',
      'function work(x) return x',
    ],
  },
];

const luaFixture = runtimes[1];
runtimes.push({
  ...luaFixture,
  adapter: luau,
  file: 'main.luau',
  command: tool(['luau'], ['--help']),
  source: luaFixture.source.replace(
    'function change(xs,n,label)',
    'function change(xs:{number},n:number,label:string): {any}',
  ),
  many: luaFixture.many.replace('9007199254740993', '42'),
  unsupported: [
    ...luaFixture.unsupported,
    'function m:work(x) return x end',
    'function work(x: number?) end',
    'function work(x) pcall(work,x) end',
  ],
});
const prefix = 'FA_0123456789abcdef01234567_';

function probe(t, runtime, source, payload, fail = false) {
  const { adapter, file, command } = runtime;
  const [binding, ...rest] = adapter.discover(source, file);
  assert.ok(binding);
  assert.deepEqual(rest, []);
  const mode = payload === undefined ? 'record' : 'replay';
  const code = adapter.instrument(source, file, binding, mode, { payload, prefix });
  assert.ok(code && code !== source);
  const root = mkdtempSync(join(tmpdir(), 'fa dynamic '));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
  const output = join(root, 'output.jsonl'),
    input = join(root, 'input.jsonl');
  writeFileSync(join(root, file), code);
  if (payload !== undefined && !adapter.inline) writeFileSync(input, payload);
  const result = spawnSync(command, [file], {
    cwd: root,
    encoding: 'utf8',
    timeout: 20000,
    windowsHide: true,
    env: adapter.inline
      ? process.env
      : { ...process.env, FAST_ANYTHING_INPUT: input, FAST_ANYTHING_OUTPUT: output },
  });
  assert.ifError(result.error);
  if (fail && adapter.inline) {
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /Call replay failed/);
  } else {
    assert.equal(result.status, fail ? 86 : 0, result.stderr);
    assert.equal(result.stderr, '');
  }
  let data = existsSync(output) ? readFileSync(output, 'utf8') : '',
    stdout = result.stdout;
  if (adapter.inline) {
    const lines = stdout.split(/\r?\n/);
    data = lines
      .filter((line) => line.startsWith(prefix))
      .map((line) => line.slice(prefix.length) + '\n')
      .join('');
    stdout = lines.filter((line) => !line.startsWith(prefix)).join('\n');
  }
  if (payload !== undefined) assert.equal(stdout, '');
  if (fail) assert.equal(data, '');
  return { binding, data, stdout: stdout.trim() };
}

for (const rt of runtimes) {
  const { adapter, source, file } = rt;
  const language = adapter.languages[0];
  const run = (title, body) =>
    test(language + ' · ' + title, { skip: rt.command ? false : 'Requires ' + language }, body);
  test(language + ' · unique declarations and stable signatures only', () => {
    for (const text of rt.unsupported) assert.deepEqual(adapter.discover(text, file), [], text);
    const [target] = adapter.discover(source, file);
    assert.equal(target.name, 'change');
    assert.equal(target.parameters.length, 3);
    const moved = '\n' + source.replaceAll(',', ', ');
    assert.equal(adapter.discover(moved, file)[0].signature, target.signature);
    assert.equal(adapter.instrument(moved, file, target, 'record'), undefined);
  });
  run('records before mutation and catches a change with identical returns', (t) => {
    const capture = probe(t, rt, source.replaceAll('\n', '\r\n'));
    assert.equal(capture.stdout, '1');
    const rows = records(capture.data, capture.binding);
    assert.deepEqual(rows, [{ args: [[4, 5], -3, '007'], after: [[1, 5], -3, '007'], value: ['007', -3] }]);
    const cases = suite(capture.binding, rows);
    const reference = answers(probe(t, rt, source, cases.payload).data, cases, true);
    verifyBaseline(rows, cases, reference);
    const edited = source.replace(rt.mutation, '');
    const candidate = answers(probe(t, rt, edited, cases.payload).data, cases, false);
    assert.throws(() => compare(reference, candidate), /argument mutation/);
  });
  run('keeps escaped strings as data, accepts empty input and does not re-enter the replay loop', (t) => {
    const label = '"; exit(1); os.exit(1); \\\n\f\t\b\r\u0000 東京 📦';
    const out = probe(t, rt, source, JSON.stringify([[], 0, label]) + '\n');
    assert.deepEqual(JSON.parse(out.data), { value: [label, 0], after: [[], 0, label] });
    const rows = probe(t, rt, rt.recursive, '[6]\n[-1]\n[0]\n')
      .data.trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    assert.deepEqual(rows, [
      { after: [6], value: 8 },
      { after: [-1], value: -1 },
      { after: [0], value: 0 },
    ]);
  });
  run('skips unsafe calls, limits records and rejects malformed replay data', (t) => {
    const capture = probe(t, rt, rt.many);
    assert.equal(capture.stdout, 'done');
    assert.deepEqual(
      records(capture.data, capture.binding).map((r) => r.args),
      Array.from({ length: 16 }, (_, i) => [i]),
    );
    const out = probe(t, rt, rt.many, '[1]\n');
    assert.deepEqual(JSON.parse(out.data), {
      value: adapter === luau ? 42 : '9007199254740993',
      after: [1],
    });
    for (const bad of ['[9007199254740992]\n', '[1,2]\n', '[os.exit(0)]\n', '[{"@":"Unknown"}]\n'])
      probe(t, rt, rt.many, bad, true);
  });
}
test('Luau requires a valid prefix and complete bounded input', () => {
  const text = 'local function work(x) return x end';
  const binding = luau.discover(text, 'app.luau')[0];
  const replay = (inline) => luau.instrument(text, 'app.luau', binding, 'replay', inline);
  assert.equal(replay(), undefined);
  assert.equal(replay({ prefix: '";error("x")', payload: '[1]\n' }), undefined);
  assert.equal(replay({ prefix, payload: '[1]' }), undefined);
  assert.equal(replay({ prefix, payload: 'X'.repeat(256 * 1024) + '\n' }), undefined);
  const marker = '"];error("unsafe");--';
  assert.ok(!replay({ prefix, payload: JSON.stringify([marker]) + '\n' }).includes('unsafe'));
});

const tclRuntime = {
  adapter: tcl,
  file: 'main.tcl',
  command: tool(
    ['tclsh', 'tclsh86', 'tclsh8.6', 'tclsh9.0'],
    [],
    'exit [expr {[package vcompare [info patchlevel] 8.6] < 0}]\n',
  ),
};
const tclRun = (title, body) =>
  test('tcl · ' + title, { skip: tclRuntime.command ? false : 'Requires Tcl 8.6 or newer' }, body);

test('tcl · ignores nested definitions, dynamic names, aliases, defaults and comments', () => {
  for (const text of [
    'if {1} {proc work {x} {return $x}}',
    'proc work {x} {return $x}\nproc work args {}',
    'proc work {{x 1}} {}',
    'proc work args {}',
    'proc $name {x} {}',
    'proc work {x} {upvar 1 $x alias}',
    'proc work {x} {}\nrename work other',
    '# proc work {x} {}\nset s {proc work {x} {}}',
    'set s "proc work {x} {}"',
    'proc work {x} {return $x',
  ])
    assert.deepEqual(tcl.discover(text, 'app.tcl'), [], text);
});
tclRun('integer lists replay without exposing mutations of local copies', (t) => {
  const source =
    'proc total {xs n} {\n  set sum $n\n  foreach x $xs {incr sum $x}\n  lappend xs 7\n  return $sum\n}\nputs [total {1 2 3} -4]';
  const capture = probe(t, tclRuntime, source);
  assert.equal(capture.stdout, '2');
  const rows = records(capture.data, capture.binding);
  assert.deepEqual(rows, [{ args: [[1, 2, 3], -4], after: [[1, 2, 3], -4], value: 2 }]);
  const cases = suite(capture.binding, rows);
  const reference = answers(probe(t, tclRuntime, source, cases.payload).data, cases, true);
  verifyBaseline(rows, cases, reference);
  const edited = source.replace('return $sum', 'return 2');
  const changed = answers(probe(t, tclRuntime, edited, cases.payload).data, cases, false);
  assert.throws(() => compare(reference, changed), /return value/);
});

tclRun('retains exact strings and rejects malformed data', (t) => {
  const source = 'proc echoOne x {return $x}\nputs [echoOne "hello"]';
  const samples = ['001', '[exit 0] $x; puts hello', '\\\n\f\t\b\r\u0000 東京 📦', '', '1  2'];
  const replay = probe(t, tclRuntime, source, samples.map((s) => JSON.stringify([s]) + '\n').join(''));
  assert.deepEqual(
    replay.data
      .trim()
      .split('\n')
      .map((l) => JSON.parse(l)),
    samples.map((s) => ({ value: s, after: [s] })),
  );
  const escaped = probe(t, tclRuntime, source, '["\\uD83D\\uDCE6\\u0000"]\n');
  assert.deepEqual(JSON.parse(escaped.data), { value: '📦\0', after: ['📦\0'] });
  for (const bad of ['[1,2]\n', '[9007199254740992]\n', '[[exit 0]]\n', '["\\uD800"]\n', '["\\uDC00"]\n'])
    probe(t, tclRuntime, source, bad, true);
});
tclRun('limits captured arguments and replay lines by UTF-8 bytes', (t) => {
  const source = 'proc work x {return ok}\nwork [string repeat "\\u20ac" 699051]\nputs [work small]';
  const capture = probe(t, tclRuntime, source);
  assert.equal(capture.stdout, 'ok');
  assert.deepEqual(JSON.parse(capture.data), { args: ['small'], after: ['small'], value: 'ok' });

  // Count the JSON delimiters, and exclude the newline that ends each line.
  const value = '€'.repeat(699049) + 'a';
  const line = JSON.stringify([value]);
  assert.equal(Buffer.byteLength(line), 2097152);
  const row = JSON.parse(probe(t, tclRuntime, source, line + '\n').data);
  assert.equal(row.value, 'ok');
  assert.equal(row.after[0], value);
  probe(t, tclRuntime, source, JSON.stringify([value + 'b']) + '\n', true);
});
tclRun('skips wide input, stringifies wide returns, limits capture and permits recursion', (t) => {
  const source =
    'proc work {x} {if {$x == 0} {return [work 1]} ; return 9007199254740993}\nwork 9007199254740992\nfor {set i 0} {$i<20} {incr i} {work $i}\nputs done';
  const capture = probe(t, tclRuntime, source);
  assert.equal(capture.stdout, 'done');
  assert.deepEqual(
    records(capture.data, capture.binding).map((r) => r.args),
    Array.from({ length: 16 }, (_, i) => [i]),
  );
  assert.deepEqual(JSON.parse(probe(t, tclRuntime, source, '[0]\n').data), {
    value: '9007199254740993',
    after: [0],
  });
});

test('lua replays methods over the file’s own classes and keeps decimals', () => {
  const text = `local Card = {}
Card.__index = Card
function Card:worth(rate) return self.rank * rate end
function Card.make(rank) return setmetatable({ rank = rank }, Card) end
`;
  assert.deepEqual(
    lua.discover(text, 'main.lua').map((b) => [b.name, b.parameters.length]),
    [
      ['Card.worth', 2],
      ['Card.make', 1],
    ],
  );
});
