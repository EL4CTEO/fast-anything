import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync, mkdirSync, rmSync, symlinkSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';
import { git, commit } from '../dist/workspace.js';
import { compact } from '../dist/compact.js';
import { render } from '../dist/ui.js';
import { symbolId } from '../dist/model.js';

const temp = mkdtempSync(join(tmpdir(), 'FA workload-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
function fixture(name, files) {
  const root = join(temp, name);
  mkdirSync(root);
  for (const [file, source] of Object.entries(files)) writeFileSync(join(root, file), source);
  return new Engine(root);
}

const phaseFixture = (change) =>
  fixture('output-' + change, {
    'filter.ts': `export function allowedAccounts(accounts: readonly number[], allowed: readonly number[]) {
    return accounts.filter(id => allowed.includes(id));
  }`,
    'report.ts': `import { readFileSync } from 'node:fs';
import { allowedAccounts } from './filter.ts';
const config = process.env.FAST_PROBE_SPEC;
const mode = config ? JSON.parse(readFileSync(config, 'utf8')).mode : 'clean';
const data = Array.from({length: 4000},(_,i) => i);
const ids = data.filter(x => x%2);
let total = 0;
for(let i=0;i<32;i++) total+=allowedAccounts(data,ids).length;
console.log(mode === '${change}' ? 'private-mismatching-value' : total);
`,
  });

test(
  'different output during the census invalidates counts and reaches both interfaces',
  { timeout: 90000 },
  async () => {
    const e = phaseFixture('census');
    const v = await e.execute('scan', { argv: ['node', 'report.ts'] });
    assert.deepEqual(v.scan.stdoutChecks, { profile: true, census: false });
    assert.deepEqual(compact(v).scan.stdoutChecks, v.scan.stdoutChecks);
    assert.equal(v.actions[0].tool, 'fast_context');
    assert.match(v.summary, /Output changed/);
    assert.ok(!v.actions.some((a) => a.tool === 'fast_go'));
    const target = v.scan.hot.find((h) => h.symbol.name === 'allowedAccounts');
    assert.ok(target?.self > 0);
    assert.ok(target.calls == null && target.distinct == null);
    const text = render(v);
    assert.match(text, /Output changed while counting calls/);
    const c = await e.execute('context', { session: v.session, focus: 'allowedAccounts' });
    assert.match(c.context.constraints.join(' '), /counts were discarded/);
    const p = await e.execute('plan', { session: v.session, mode: 'native' });
    assert.match(p.plan.warnings.join(' '), /counts were discarded/);
    assert.ok(!p.plan.choices.some((x) => x.strategy === 'cache'));
    const r = await e.execute('report', { session: v.session });
    const html = readFileSync(r.report, 'utf8');
    assert.match(html, /counts were discarded/);
    assert.doesNotMatch(JSON.stringify([v, p, c]) + html, /private-mismatching-value/);
  },
);

test('a changing recorder cannot certify a patch or proceed to timing', { timeout: 90000 }, async () => {
  const e = phaseFixture('capture');
  const scan = await e.execute('scan', { argv: ['node', 'report.ts'], quick: true });
  assert.deepEqual(scan.scan.stdoutChecks, { profile: true });
  const v = await e.execute('go', {
    session: scan.session,
    mode: 'native',
    focus: 'allowedAccounts',
    runs: 3,
    limit: 1,
  });
  assert.equal(v.winner, undefined);
  const outcome = v.attempts[0].result;
  assert.equal(outcome.status, 'inconclusive', outcome.reason);
  assert.match(outcome.reason, /Output changed during call recording/);
  assert.ok(!outcome.timing);
  await assert.rejects(e.execute('apply', { session: v.session }), /No verified change to apply/);
});

test(
  'explicit stdout filters keep useful results and cannot make an empty comparison pass',
  { timeout: 90000 },
  async () => {
    const config = (patterns) => `[project]
languages=["other"]
[[workload]]
name="report"
run=["node","report.cjs"]
ignore_lines=${JSON.stringify(patterns)}
`;
    const engine = fixture('filtered-result', {
      'fast.toml': config(['^elapsed=[0-9]+$']),
      'calc.unknown': '100',
      'report.cjs':
        "console.log('elapsed='+Date.now());console.log('total='+require('node:fs').readFileSync('calc.unknown','utf8'));",
    });
    const trial = async () => {
      const v = await engine.execute('scan', { whole: true });
      assert.equal(v.scan.stdoutPolicy.mode, 'filtered');
      assert.equal(compact(v).scan.stdoutPolicy.patterns, 1);
      assert.match(render(v), /excludes lines matching 1 pattern/);
      const prep = await engine.execute('prepare', {
        session: v.session,
        focus: 'calc.unknown',
        mode: 'native',
      });
      writeFileSync(join(prep.workspace, 'calc.unknown'), '101');
      const verified = await engine.execute('verify', {
        session: v.session,
        attempt: prep.attempt.id,
        runs: 3,
      });
      assert.ok(!verified.winner && !verified.attempt.result.timing);
      return verified.attempt.result;
    };
    const incorrect = await trial();
    assert.equal(incorrect.status, 'rejected');
    assert.match(incorrect.reason, /candidate output/);
    const toml = join(engine.vault.root, 'fast.toml');
    writeFileSync(toml, config(['.*']));
    const empty = await trial();
    assert.equal(empty.status, 'inconclusive');
    assert.match(empty.reason, /insufficient whole-workload evidence/);
    writeFileSync(toml, config(['[']));
    await assert.rejects(engine.execute('scan', { whole: true }), /invalid ignore_lines/);
    assert.equal(readFileSync(join(engine.vault.root, 'calc.unknown'), 'utf8'), '100');
  },
);

test(
  'a measured SQLite query loop is actionable without exposing the queries in agent context',
  { timeout: 90000 },
  async () => {
    const e = fixture('orders', {
      'report.py': `import sqlite3

def load_totals(connection, ids):
    totals = []
    for customer in ids:
        row = connection.execute("select sum(price) from local_orders where buyer = ?", (customer,)).fetchone()
        totals.append(row[0])
    return totals

db = sqlite3.connect(':memory:')
db.execute("create table local_orders(buyer integer, price integer)")
db.execute("with recursive n(x) as (values(0) union all select x+1 from n where x<35000) insert into local_orders select x%150,x%100 from n")
print(sum(load_totals(db, range(150))))
db.close()
`,
    });
    const v = await e.execute('scan', { argv: ['python', 'report.py'], quick: true });
    const c = await e.execute('context', { session: v.session, focus: 'load_totals' });
    const o = c.context.opportunity;
    assert.equal(
      o.kind,
      'n-plus-one',
      JSON.stringify(v.scan.issues.map((i) => [i.kind, i.share, i.targets])),
    );
    assert.ok(c.context.facts.io.some((row) => row.kind === 'sql' && row.count === 150));
    assert.doesNotMatch(JSON.stringify(c.context), /select sum|local_orders/i);
    const p = await e.execute('plan', { session: v.session });
    assert.equal(p.plan.focus.name, 'load_totals');
    assert.equal(p.plan.choices[0].strategy, 'batch-io');
    assert.ok(!p.plan.choices.some((item) => item.kind === 'port'));
    const a = await e.execute('prepare', { session: v.session, mode: 'native' });
    assert.match(a.brief, /batch/i);
    assert.match(a.brief, /duplicate keys/);
    assert.doesNotMatch(a.brief, /select sum|local_orders/i);
  },
);

for (const [runtime, filename, source] of [
  [
    'node',
    'refresh.mjs',
    `import {setTimeout as delay} from 'node:timers/promises';
async function refresh(items) {
  const values=[];
  for(const item of items) {
    const value=await delay(12,item);
    values.push(value);
  }
  return values;
}
console.log((await refresh(Array.from({length:24},(_,i)=>i))).join(','));
`,
  ],
  [
    'python',
    'refresh.py',
    `import asyncio

async def refresh(items):
    values = []
    for item in items:
        value = await asyncio.sleep(.012, result=item)
        values.append(value)
    return values

print(asyncio.run(refresh(range(24))))
`,
  ],
])
  test(
    runtime + ' recognizes a serial wait even when sampling never sees the caller on CPU',
    { timeout: 90000 },
    async () => {
      const e = fixture('wait-' + runtime, { [filename]: source });
      const v = await e.execute('scan', { argv: [runtime, filename], quick: true });
      const o = v.scan.opportunities.find((x) => x.focus.name === 'refresh');
      assert.equal(
        o?.kind,
        'sequential-waits',
        JSON.stringify([v.scan.hot, v.scan.issues.map((x) => x.kind)]),
      );
      const p = await e.execute('plan', { session: v.session });
      assert.equal(p.plan.choices[0].strategy, 'concurrency');
      assert.ok(!p.plan.choices.some((c) => c.kind === 'port'));
      const c = await e.execute('context', { session: v.session, focus: symbolId(o.focus) });
      assert.match(o.caution, /cancellation/);
      assert.ok(
        c.context.facts.io.some((row) => row.kind === 'sleep' && row.count === 24 && row.seconds > 0.15),
      );
      assert.equal(c.context.facts.async, true);
    },
  );

test('allocation measurements identify a large retained collection', { timeout: 90000 }, async () => {
  const e = fixture('arrays', {
    // Five short-lived buffers for each one kept: the run lasts long enough to be sampled on a fast machine.
    'aggregate.py': `def build_rows(count):
    result = []
    for n in range(count * 6):
        row = bytearray(2048 + n%17)
        if n % 6 == 0:
            result.append(row)
    return result

rows = build_rows(18000)
print(sum(len(row) for row in rows))
`,
  });
  const v = await e.execute('scan', { argv: ['python', 'aggregate.py'], quick: true, alloc: true });
  const c = await e.execute('context', { session: v.session, focus: 'build_rows' });
  assert.ok(c.context.facts.allocation?.bytes > 10_000_000, JSON.stringify(c.context.facts));
  assert.equal(c.context.opportunity.kind, 'memory-churn');
  assert.match(c.context.opportunity.caution, /memory/);
});

test(
  'a grouped TypeScript join goes through type checking, held-out replay and a real trial',
  { timeout: 180000 },
  async () => {
    const original = `type Row = { userId: number, title: string };
export function postsByUser(ids: readonly number[], posts: readonly Row[]): Row[][] {
  return ids.map(id => posts.filter(post => post.userId === id));
}
`;
    const e = fixture('feed', {
      'package.json': '{"type":"module","private":true}',
      'group.ts': original,
      'report.ts': `import {postsByUser} from './group.ts';
const ids=Array.from({length:1050},(_,i)=>(i*31)%751);
const items=Array.from({length:2700},(_,i)=>({userId:(i*17)%810,title:'post-'+i}));
let digest=0;
for(let page=0;page<45;page++) {
  for(const rows of postsByUser(ids.slice(page%6),items)) {
    for(const row of rows)digest=(Math.imul(digest,31)+row.title.length+row.userId)>>>0;
  }
}
console.log(digest);
`,
      'check.ts': `import assert from 'node:assert/strict';
import {postsByUser} from './group.ts';
const rows=[{userId:1,title:'a'},{userId:0,title:'b'},{userId:1,title:'c'},{userId:NaN,title:'d'}];
const groups=postsByUser([1,1,-0,NaN,7],rows);
assert.deepEqual(groups,[[rows[0],rows[2]],[rows[0],rows[2]],[rows[1]],[],[]]);
assert.equal(groups[0][0],rows[0]);
assert.notEqual(groups[0],groups[1]);
assert.notEqual(groups[3],groups[4]);
`,
      'fast.toml': `[[workload]]
name = "feed"
run = ["node", "report.ts"]
[checks]
test = ["node", "check.ts"]
typecheck = ${JSON.stringify(['node', resolve('node_modules/typescript/bin/tsc'), '--ignoreConfig', '--target', 'ES2022', '--strict', '--noEmit', '--noUncheckedIndexedAccess', '--skipLibCheck', 'group.ts'])}
[proof]
runs = 3
fuzz = 6
planted_bugs = 2
max_memory_growth = "60%"
[capture]
limit = 16
`,
    });
    git(e.vault.root, ['init', '-q']);
    mkdirSync(join(e.vault.root, 'notes'));
    for (let i = 0; i < 130; i++) writeFileSync(join(e.vault.root, 'notes', i + '.md'), 'inventory ' + i);
    git(e.vault.root, ['add', '-A']);
    commit(e.vault.root, 'fixture');
    const done = await e.execute('go', { focus: 'group.ts::postsByUser', mode: 'native', limit: 1 });
    const a = done.attempts[0];
    assert.equal(a.choice.rewrite?.id, 'group-join');
    assert.equal(a.implementation, 'builtin');
    assert.ok(a.result.replay?.caught > 0, a.result.reason);
    assert.ok(a.result?.timing, a.result?.reason);
    assert.ok(a.result.replay.heldOut > 0);
    assert.ok(a.result.checks.includes('typecheck') && a.result.checks.includes('test'));
    const context = await e.execute('context', { session: done.session, attempt: a.id });
    assert.equal(context.context.opportunity.focus.file, 'group.ts');
    assert.equal(readFileSync(join(e.vault.root, 'group.ts'), 'utf8'), original);
    const diff = await e.execute('diff', { session: done.session, attempt: a.id });
    assert.match(diff.diff, /new Map/);
    if (done.winner) {
      const note = join(e.vault.root, 'notes', '12.md');
      writeFileSync(note, 'unrelated edit');
      await assert.rejects(e.execute('apply', { session: done.session }), /changed/);
      writeFileSync(note, 'inventory 12');
      await e.execute('apply', { session: done.session });
      assert.match(readFileSync(join(e.vault.root, 'group.ts'), 'utf8'), /new Map/);
      await e.execute('undo', { session: done.session });
      assert.equal(readFileSync(join(e.vault.root, 'group.ts'), 'utf8'), original);
      assert.equal(git(e.vault.root, ['status', '--porcelain']), '');
    }
  },
);
test(
  'tsx CommonJS captures internal calls and replays only conventional boolean build flags',
  { timeout: 140000 },
  async () => {
    const e = fixture('mixed-modules', {
      'package.json': '{"type":"commonjs","private":true}',
      'core.ts': `declare const __DEV__:boolean;
const prefix=__DEV__ ? 'test' : 'active';
export function select(items:readonly number[], allowed:readonly number[]) {
  return items.filter(item=>allowed.includes(item))
}
export function batch(items:number[], mask:number[]) {
  return prefix+':'+select(items,mask).length;
}
`,
      'report.mjs': `globalThis.__DEV__=false;
globalThis.__TEST__='ignore-string-flag';
Object.defineProperty(globalThis,'__DEBUG__',{get(){throw Error('must not inspect getters')}});
globalThis.__UNRELATED__=true;
const {batch} = await import('./core.ts');
// The profiler samples every 2 ms, and a fast arm64 runner searches these arrays about four times
// quicker than an x64 desktop. Keep the loop above 100 ms there, or a scan can see no sample of
// select at all and then has nothing to focus on.
const values=Array.from({length:4000},(_,i)=>(i*31)%4500);
let sum=0;
for(let i=0;i<80;i++)sum+=batch(values,values.slice(i%7)).length;
console.log(sum);
`,
      'fast.toml': `[[workload]]
name = "batch"
run = ["node","--import","tsx","report.mjs"]
[proof]
runs = 3
fuzz = 4
planted_bugs = 1
[capture]
limit = 10
`,
    });
    mkdirSync(join(e.vault.root, 'node_modules'));
    symlinkSync(resolve('node_modules/tsx'), join(e.vault.root, 'node_modules/tsx'), 'junction');
    // This exercises call replay and build flags. Fix the sample count so a
    // noisy timing result cannot extend three rounds to 21 inside this test.
    const v = await e.execute('go', { focus: 'core.ts::select', mode: 'native', limit: 1, runs: 3 });
    const result = v.attempts[0].result;
    assert.ok(result.timing, result.reason);
    assert.equal(result.timing.samples.base.length, 3);
    assert.equal(result.timing.samples.trial.length, 3);
    assert.ok(result.replay.recorded > 0);
    assert.deepEqual(result.replay.buildFlags, ['__DEV__']);
    const context = await e.execute('context', { session: v.session, attempt: v.attempts[0].id });
    assert.ok(context.context.constraints.some((text) => text.includes('__DEV__')));
    assert.ok(!JSON.stringify(result).includes('ignore-string-flag'));
  },
);
