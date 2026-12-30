import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { Engine } from '../dist/engine.js';
import { adapter, measuredTarget } from '../dist/calls/catalog.js';
import { answers, compare, encode, records, suite, verifyBaseline } from '../dist/calls/evidence.js';
import { coverage } from '../dist/languages.js';
import { compact } from '../dist/compact.js';
import { plan } from '../dist/planner.js';
import { indexedCollection } from '../dist/collections.js';
import { sqlMembership } from '../dist/sql.js';

const root = mkdtempSync(join(tmpdir(), 'fa calls v4 '));
process.env.FAST_ANYTHING_HOME = join(root, 'artifacts');
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
function project(name, files = {}) {
  const dir = join(root, name);
  mkdirSync(dir);
  for (const [file, text] of Object.entries(files)) writeFileSync(join(dir, file), text);
  return new Engine(dir);
}
function available(program, flag) {
  return spawnSync(program, [flag], { encoding: 'utf8', timeout: 15000 }).status === 0;
}
const command = [process.execPath, '-e', 'console.log(42)'];
const callFile = 'call-inputs.jsonl';

test('a same-name method cannot steal a free function or its timing', () => {
  const row = (name, line) => ({ symbol: { name, line, file: 'app.rs' } });
  const method = row('Report.render', 4),
    other = row('Invoice::render', 4),
    exact = row('render', 9);
  assert.equal(measuredTarget([method, exact], exact.symbol), exact);
  assert.equal(measuredTarget([method], exact.symbol), undefined);
  assert.equal(measuredTarget([method], row('render', 4).symbol), method);
  assert.equal(measuredTarget([method, other], row('render', 4).symbol), undefined);
});

test('each advertised call probe loads from a closed registry', async () => {
  assert.equal(new Set(coverage.callProbes).size, coverage.callProbes.length);
  for (const kind of coverage.callProbes) {
    assert.ok(coverage.sources.includes(kind), kind);
    const a = await adapter(kind);
    assert.ok(a.languages.includes(kind), kind);
    assert.equal(typeof a.instrument, 'function');
    assert.equal(typeof a.discover, 'function');
  }
  for (const name of ['../engine', 'constructor', 'toString', '__proto__'])
    assert.equal(await adapter(name), undefined);
});

test('call inputs retain signed zero, enforce types and byte limits, and replay in both orders', () => {
  const b = { parameters: ['ints', 'string', 'float'], parameterLengths: [3, null, null] };
  const row = encode({ args: [[10, 11, 10], '💻à', -0], after: [[10, 11, 10], '💻à', -0], value: 2 });
  const data = records(row + '\r\n' + row + '\r\n', b);
  assert.ok(Object.is(data[0].args[2], -0));
  const cases = suite(b, data);
  assert.equal(cases.original, 1);
  assert.ok(cases.extra > 0 && cases.extra <= 8);
  assert.ok(cases.inputs.every((a) => a[0].length === 3 && a[1].isWellFormed()));
  const views = cases.payload
    .trimEnd()
    .split('\n')
    .map((s) => JSON.parse(s));
  assert.deepEqual(views, [...cases.inputs, ...cases.inputs.toReversed()]);
  const output = views.map((after) => encode({ value: 2, after })).join('\n') + '\n';
  const proof = answers(output, cases, true);
  verifyBaseline(data, cases, proof);
  compare(proof, answers(output, cases, false));
  assert.throws(
    () =>
      compare(
        proof,
        proof.map((p) => ({ ...p, after: [[], null, 0] })),
      ),
    /argument mutation/,
  );
  assert.throws(
    () =>
      compare(
        proof,
        proof.map((p) => ({ ...p, value: 3 })),
      ),
    /return value/,
  );
  assert.throws(() => answers(output.replace('"value":2', '"value":1'), cases, true), /not repeatable/);
  assert.throws(() => answers(output.replace('"value":2', '"value":1'), cases, false), /mismatch/);
  assert.throws(() => answers(output.split('\n')[0], cases, true), /incomplete/);
  assert.throws(() => verifyBaseline([{ ...data[0], value: 4 }], cases, proof), /disagrees/);
  assert.throws(() => records(row.repeat(2), b));
  assert.throws(() => records((row + '\n').repeat(17), b));
  for (const bad of [
    '{"args":[9007199254740992]}',
    '{"args":[1e999]}',
    '{"args":[1],"ns":-1}',
    '{"args":[1],"after":[]}',
    '{"args":[1],"text":"secret"}',
  ])
    assert.throws(() => records(bad, { parameters: ['int'] }));
  assert.throws(() => records('{"args":[[1]]}', { parameters: ['ints'], parameterLengths: [2] }));
  assert.throws(() => records(encode({ args: ['x'.repeat(2 * 1024 * 1024)] }), { parameters: ['string'] }));
});

test('focus cannot silently switch away from required replay or choose the wrong adjacent function', () => {
  const target = { file: 'main.rb', name: 'second', line: 9 };
  const scan = {
    level: 'profile',
    ports: true,
    hot: [
      { symbol: { ...target, name: 'other' }, known: true, share: 0.8, self: 8, calls: 1 },
      { symbol: target, known: true, share: 0, calls: 3, self: 0 },
    ],
    issues: [],
    callReplay: { target, distinct: 3 },
  };
  const p = plan(scan, root, { calls: true });
  assert.equal(p.focus.name, 'second');
  assert.ok(!p.warnings.some((w) => /Tiny calls/.test(w)));
  assert.throws(() => plan(scan, root, { calls: true, focus: 'other' }), /requires call replay/);
  const text = readFileSync(resolve('examples/ruby/main.rb'), 'utf8');
  assert.equal(indexedCollection(text, { focus: { ...target, line: 1 } }), undefined);
});

test('the SQL edit stays inside a single positive correlated count with unchanged alias order', () => {
  const sql = readFileSync(resolve('examples/v4-driver/count.sql'), 'utf8');
  const edited = sqlMembership(sql);
  assert.ok(edited);
  assert.match(edited.source, /c\.id IN \(SELECT p\.customer_id FROM purchase AS p\)/);
  assert.equal(sqlMembership(edited.source), undefined);
  for (const s of [
    sql + 'select 1;',
    sql.replace('EXISTS', 'NOT EXISTS'),
    sql.replace('AND', 'OR'),
    sql.replace('c.id = p.customer_id', 'p.customer_id = c.id'),
    sql.replace('SELECT 1', 'SELECT *'),
    sql.replaceAll('AS p', 'AS c').replaceAll('p.', 'c.'),
    sql.replace('p.customer_id', 'p.customer_id AND p.active'),
    sql.replace('p.customer_id', 'p.customer_id COLLATE nocase'),
  ])
    assert.equal(sqlMembership(s), undefined, s);
});

test('a real SQL driver catches a wrong result on a generated case before whole-program timing', async () => {
  const dir = join(root, 'sql');
  cpSync(resolve('examples/v4-driver'), dir, { recursive: true });
  const e = new Engine(dir);
  const r = await e.execute('scan', { calls: true });
  const info = r.scan.callReplay;
  assert.equal(info.adapter, 'driver');
  assert.equal(info.recorded, 4);
  assert.equal(info.distinct, 3);
  assert.equal(r.scan.hot[0].rewrites[0].id, 'sql-membership');
  const draft = await e.execute('prepare', { session: r.session, mode: 'native' });
  const file = join(draft.workspace, 'count.sql');
  writeFileSync(file, readFileSync(file, 'utf8').replace('c.region = ?', 'c.region = ? AND c.region != 0'));
  const check = await e.execute('verify', { session: r.session, attempt: draft.attempt.id, runs: 3 });
  assert.equal(check.attempt.result.status, 'rejected');
  assert.match(check.attempt.result.reason, /mismatch on return value/);
  assert.equal(check.attempt.result.timing, undefined);
  assert.equal(check.winner, undefined);
  assert.ok(!readdirSync(e.vault.dir(r.session)).some((f) => f.startsWith('probe-')));
});

test('explicit file driver protects private inputs, compares mutations and refuses changed records', async () => {
  const token = 'do-not-export-this-argument';
  const driver = [
    "const fs=require('node:fs');",
    'const mode=process.env.FAST_ANYTHING_MODE;',
    "if(mode==='record'){fs.writeFileSync(process.env.FAST_ANYTHING_OUTPUT,JSON.stringify({args:[" +
      JSON.stringify(token) +
      '],value:1}));}',
    "else { const after=fs.readFileSync('main.foo','utf8')==='wrong';",
    "const rows=fs.readFileSync(process.env.FAST_ANYTHING_INPUT,'utf8').trimEnd().split('\\n').map(line=>JSON.stringify({value:1,after:after?['changed']:JSON.parse(line)}));",
    "fs.writeFileSync(process.env.FAST_ANYTHING_OUTPUT,rows.join('\\n')+'\\n');}",
  ].join('\n');
  const target = {
    file: 'main.foo',
    line: 1,
    name: 'f',
    parameters: ['string'],
    run: [process.execPath, 'check.cjs'],
    transport: 'files',
  };
  const e = project('files', {
    'main.foo': 'correct',
    'check.cjs': driver,
    'fast-replay.json': JSON.stringify({ version: 1, targets: [target] }),
  });
  const scan = await e.execute('scan', { calls: true, argv: command });
  const id = scan.session;
  const draft = await e.execute('prepare', { session: id, mode: 'native' });
  writeFileSync(join(draft.workspace, 'main.foo'), 'wrong');
  const a = await e.execute('verify', { session: id, attempt: draft.attempt.id, runs: 3 });
  assert.match(a.attempt.result.reason, /argument mutation/);
  const report = await e.execute('report', { session: id });
  const state = e.vault.dir(id);
  const disk = JSON.parse(readFileSync(join(state, 'report.json'), 'utf8'));
  assert.equal(disk.callReplay.recorded, 1);
  assert.equal(compact(scan).scan.callReplay.adapter, 'driver');
  const studio = await e.execute('studio');
  for (const item of [
    scan,
    draft,
    a,
    report,
    readFileSync(studio.studio.path, 'utf8'),
    readFileSync(join(state, 'session.json'), 'utf8'),
    disk,
  ])
    assert.equal(JSON.stringify(item).includes(token), false);
  writeFileSync(join(state, callFile), '{"args":["forged"]}\n');
  const b = await e.execute('verify', { session: id, attempt: draft.attempt.id, runs: 3 });
  assert.match(b.attempt.result.reason, /evidence changed/);
  assert.equal(b.attempt.result.timing, undefined);
});

test('text cases run literally over stdin, preserving quotes, newlines and input boundaries', async () => {
  const samples = ['Hello €\n', '; echo example && #', '" \\ \r\n', ''];
  const source =
    "const s=require('node:fs').readFileSync(0,'utf8');process.stdout.write(JSON.stringify(s));";
  const e = project('stdin', { 'cases.json': JSON.stringify(samples), 'runner.cjs': source });
  const o = { inputs: 'cases.json', focus: 'runner.cjs', argv: [process.execPath, 'runner.cjs'] };
  const scan = await e.execute('scan', o);
  assert.equal(scan.scan.callReplay.adapter, 'command');
  assert.equal(scan.scan.callReplay.provided, 4);
  assert.equal(scan.scan.callReplay.recorded, 0);
  assert.ok(!JSON.stringify(scan).includes('Hello €'));
  const draft = await e.execute('prepare', { session: scan.session, mode: 'native' });
  const file = join(draft.workspace, 'runner.cjs');
  writeFileSync(file, source.replace('stringify(s)', "stringify(s==='H'?'oh':s)"));
  const v = await e.execute('verify', { session: scan.session, attempt: draft.attempt.id, runs: 3 });
  assert.match(v.attempt.result.reason, /mismatch on stdout/);
  assert.equal(v.attempt.result.timing, undefined);
  for (const bad of [
    { inputs: '../outside' },
    { inputs: 'runner.cjs' },
    { focus: undefined },
    { argv: undefined },
    { whole: true },
    { quick: true },
  ])
    await assert.rejects(e.execute('scan', { ...o, ...bad }));
  assert.equal(e.vault.list().length, 1);
});

test(
  'a Node launcher can select a Ruby function, seed its inputs and return a configured nonzero exit',
  { skip: !available('ruby', '--version') },
  async () => {
    const e = project('wrapper', {
      'fast.toml': [
        '[[workload]]',
        'name="wrapped"',
        'run=["node","launch.cjs"]',
        'allow_failure=true',
        'reset=[["node","seed.cjs"]]',
        'env={ START="41" }',
      ].join('\n'),
      '.gitignore': 'offset\n',
      'seed.cjs': "require('node:fs').writeFileSync('offset',process.env.START);",
      'launch.cjs':
        "const result=require('node:child_process').spawnSync('ruby',['main.rb'],{stdio:'inherit'}); process.exit(result.status ?? 1);",
      'main.rb': "def increment(n)\n  n + 1\nend\nputs increment(Integer(File.read('offset')))\nexit 3\n",
    });
    const result = await e.execute('scan', { calls: true, focus: 'main.rb::increment' });
    assert.equal(result.scan.callReplay.adapter, 'ruby');
    assert.equal(result.scan.callReplay.recorded, 1);
    assert.equal(result.scan.callReplay.target.name, 'increment');
    assert.ok(!readdirSync(e.vault.root).includes('offset'));
  },
);

test('a driver resets state for every stdin case and a timed-out candidate is inconclusive', async () => {
  const projectFiles = {
    'fast.toml': [
      '[[workload]]',
      'name="batch"',
      'run=["node","main.cjs"]',
      'timeout="7s"',
      'reset=[["node","seed.cjs"]]',
      'outputs=["tmp.txt"]',
    ].join('\n'),
    'seed.cjs':
      "const fs=require('node:fs'); if(fs.existsSync('tmp.txt'))process.exit(1);fs.writeFileSync('tmp.txt','ready');",
    'main.cjs':
      "const fs=require('node:fs'); if(fs.readFileSync('tmp.txt','utf8')!=='ready')process.exit(1); fs.writeFileSync('tmp.txt','done');process.stdout.write('ok');",
    'fast-replay.json': JSON.stringify({
      version: 1,
      targets: [
        {
          file: 'main.cjs',
          line: 1,
          name: 'check',
          parameters: ['string'],
          run: ['node', 'main.cjs'],
          transport: 'text',
          cases: [['one'], ['two']],
          generate: false,
        },
      ],
    }),
  };
  const e = project('case-reset', projectFiles);
  const scan = await e.execute('scan', { calls: true });
  assert.equal(scan.scan.callReplay.provided, 2);
  const draft = await e.execute('prepare', { session: scan.session, mode: 'native' });
  writeFileSync(join(draft.workspace, 'main.cjs'), "setTimeout(()=>console.log('ok'),30000);");
  const result = await e.execute('verify', { session: scan.session, attempt: draft.attempt.id, runs: 3 });
  assert.equal(result.attempt.result.status, 'inconclusive', result.attempt.result.reason);
  assert.match(result.attempt.result.reason, /timed out/);
  assert.equal(result.attempt.result.timing, undefined);
});

test(
  'ambiguous and stateful automatic probes fall back, required probes fail closed',
  { skip: !available('ruby', '--version') },
  async () => {
    const text =
      'def next_number(x)\n  $counter += 1\n  x + $counter\nend\ndef second(y)\n  y+1\nend\n$counter = 0\nputs next_number(3)\nputs next_number(3)\n';
    const e = project('counter', { 'main.rb': text });
    const argv = ['ruby', 'main.rb'];
    for (const focus of ['main.rb', 'main.rb::next_number']) {
      const s = await e.execute('scan', { argv, focus });
      assert.equal(s.scan.callReplay, undefined);
      await assert.rejects(
        e.execute('scan', { argv, focus, calls: true }),
        /Ambiguous|No usable|No supported/,
      );
    }
    assert.equal(e.vault.list().length, 2);
  },
);

test(
  'Rust gets replay on ordinary native trials with an independent clean build',
  { skip: !available('rustc', '--version') },
  async () => {
    const dir = join(root, 'rust');
    cpSync(resolve('examples/rust'), dir, { recursive: true });
    const e = new Engine(dir);
    const r = await e.execute('go', { mode: 'native', runs: 3 });
    assert.equal(r.scan.callReplay.adapter, 'rust');
    const a = r.attempts[0];
    assert.equal(a.result.level, 'replay', a.result.reason);
    assert.equal(a.result.replay.adapter, 'rust');
    assert.ok(a.result.replay.generated > 0);
    assert.ok(a.result.checks.includes('build'));
    assert.equal(a.result.timing.samples.base.length, 3);
    assert.equal(readFileSync(join(dir, 'main.rs'), 'utf8').includes('HashSet'), false);
  },
);
