import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';
import { choose, splitTrial, flexible } from '../dist/optimizer.js';
import { pinReview, assertReview } from '../dist/checks/plan.js';
import { hash } from '../dist/system.js';

function setup(t, steps) {
  const box = mkdtempSync(join(tmpdir(), 'fast reviewed tests '));
  const root = join(box, 'example');
  const prev = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'home');
  t.after(() => {
    if (prev === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = prev;
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  mkdirSync(root);
  const write = (file, body) => writeFileSync(join(root, file), body);
  const checks = 'suite.json',
    plan = JSON.stringify({ schema: 1, checks: steps });
  write(checks, plan);
  const pin = { checks, planHash: hash(Buffer.from(plan)) };
  const progress = [];
  return { engine: new Engine(root, (text) => progress.push(text)), root, write, plan, pin, progress };
}

const size = { id: 'file', kind: 'size', artifact: 'app.mjs', maxBytes: 20000 };
const workload = {
  argv: ['node', 'main.mjs'],
  mode: 'native',
  focus: 'app.mjs',
  whole: true,
  runs: 3,
  limit: 1,
  budget: 90,
};
const guard = { id: 'other', kind: 'guard', argv: ['node', 'alt.mjs'], runs: 3, slowdown: 0.5 };

test('a pinned search refuses omitted, mixed or stale review arguments before running a program', async (t) => {
  const { pin, engine, progress } = setup(t, [size]);
  for (const opts of [
    { checks: pin.checks },
    { planHash: pin.planHash },
    { ...pin, only: 'file' },
    { ...pin, dryRun: true },
    { ...pin, planHash: 'b'.repeat(64) },
    { objectives: ['speed', 'memory'], goal: 'cpu' },
    { objectives: ['cpu', 'cpu'] },
    { objectives: ['speed'] },
    { objectives: ['memory', 'cost'] },
  ])
    await assert.rejects(
      engine.execute('optimize', { ...workload, ...opts }),
      /plan|check|objectives|entries|distinct|goal|expected/i,
    );
  await assert.rejects(engine.execute('verify', { autonomous: true }), /optimize/);
  await assert.rejects(engine.execute('go', { objectives: ['speed', 'memory'] }), /optimize/);
  await assert.rejects(engine.execute('optimize', { goal: 'size', artifact: 'a', ...pin }), /artifact/i);
  assert.deepEqual(progress, []);
  assert.deepEqual(engine.vault.list(), []);
});

for (const refs of [{ base: 'HEAD' }, { head: 'HEAD' }, { base: 'release', head: 'main' }]) {
  test('a pinned guard cannot compare unrelated commits ' + JSON.stringify(refs), async (t) => {
    const { engine, pin, progress } = setup(t, [{ ...guard, ...refs }]);
    const preview = await engine.execute('check', { ...pin, dryRun: true });
    assert.equal(preview.check.status, 'preview');
    await assert.rejects(engine.execute('optimize', { ...workload, ...pin }), /omit base and head/i);
    assert.deepEqual(progress, []);
  });
}

test('the plan and its explicit inputs are frozen across replay and delivery', (t) => {
  const { write, pin, root } = setup(t, [
    { id: 'growth', kind: 'leaks', focus: 'app.mjs::run', inputs: 'cases.json' },
    guard,
  ]);
  write('cases.json', '[[3]]');
  write('package.json', '{}');
  const bound = pinReview(root, pin);
  assert.deepEqual(
    bound.steps.map((s) => s.id),
    ['growth', 'other'],
  );
  assertReview(root, bound);
  write('cases.json', '[[9]]');
  assert.throws(() => assertReview(root, bound), /changed/);
  write('cases.json', '[[3]]');
  write('package.json', '{"scripts":{}}');
  assert.throws(() => assertReview(root, bound), /changed/);
});

test('selection excludes stale, partial, missing and preview evidence even with a passing timing', (t) => {
  const { root, pin } = setup(t, [size, guard]);
  const reviewPlan = pinReview(root, pin);
  const suite = {
    status: 'pass',
    exitCode: 0,
    path: pin.checks,
    planHash: pin.planHash,
    results: reviewPlan.steps.map((s) => ({ ...s, status: 'pass' })),
  };
  const a = {
    id: 'a1',
    reviewPlan,
    choice: { kind: 'local' },
    result: { status: 'keep', timing: { low: 2, high: 3 }, suite },
  };
  const session = { reviewPlan, attempts: [a] };
  assert.equal(choose(session)?.id, 'a1');
  for (const damage of [
    (x) => delete x.reviewPlan,
    (x) => delete x.result.suite,
    (x) => x.result.suite.results.pop(),
    (x) => x.result.suite.results.reverse(),
    (x) => (x.result.suite.results[0].status = 'fail'),
    (x) => (x.result.suite.only = 'file'),
    (x) => (x.result.suite.planHash = 'a'.repeat(64)),
    (x) => (x.result.suite.status = 'preview'),
    (x) => (x.result.suite.exitCode = 3),
    (x) => x.reviewPlan.inputs.push({ path: 'x', digest: 'x' }),
  ]) {
    const bad = structuredClone(a);
    damage(bad);
    assert.equal(choose({ ...session, attempts: [bad] }), undefined, String(damage));
  }
  assert.equal(choose({ attempts: [a] }), undefined);
});

test('a failed automatic bundle can be partitioned without changing scope, repeats or trial counts', () => {
  const units = Array.from({ length: 5 }, (_, i) => ({
    focus: { file: 'f' + i + '.js', name: 'f', line: 3 },
    runtime: { file: 'out/f' + i + '.js', name: 'f', line: 8 },
    rewrite: { id: 'lookup', line: 4, strategy: 'algorithm' },
  }));
  const singles = units.map(({ focus, rewrite }) => ({
    plan: { focus, mode: 'native' },
    choice: { available: true, kind: 'local', rewrite },
  }));
  const whole = { ...singles[0], plan: { ...singles[0].plan, additional: units.slice(1) } };
  const snapshot = structuredClone(singles);
  const halves = splitTrial(whole, singles, [whole]);
  assert.deepEqual(
    halves.map((x) => x.plan.focus),
    [units[0].focus, units[3].focus],
  );
  assert.deepEqual(
    halves.map((x) => x.plan.additional),
    [units.slice(1, 3), units.slice(4)],
  );
  assert.deepEqual(singles, snapshot);
  assert.deepEqual(splitTrial(whole, singles, halves), []);
  assert.deepEqual(splitTrial(whole, singles.slice(1), []), []);
  assert.equal(splitTrial(halves[0], singles, halves).length, 1);
  assert.equal(flexible({}, whole.plan), true);
  for (const o of [
    { focus: 'f' },
    { also: ['g'] },
    { bundle: true },
    { agent: 'editor' },
    { calls: true },
    { strategy: 'algorithm' },
    { target: 'c' },
  ])
    assert.equal(flexible(o, whole.plan), false);
  assert.equal(flexible({}, { ...whole.plan, mode: 'port' }), false);
});

// These tests require a real timing win before they can exercise the
// review and delivery checks. A short busy loop competes with the child
// processes and its cost can disappear in Node startup noise on busy CI.
const original =
  'export function answer(other){Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,650);return other?7:42;}';
const correct = 'export function answer(other){return other?7:42;}';
function app(write) {
  write('app.mjs', original);
  for (const entry of ['main', 'alt'])
    write(
      entry + '.mjs',
      "import {answer} from './app.mjs'; console.log(answer(" + (entry === 'alt') + '));',
    );
}

test(
  'a fast but wrong second workload fails, reverify uses the pinned plan, and undo remains available',
  { timeout: 140000 },
  async (t) => {
    const resources = { id: 'other-output', kind: 'resources', argv: guard.argv, maxTime: '5s', runs: 3 };
    const { engine, root, write, pin, plan } = setup(t, [size, resources, guard]);
    app(write);
    const start = await engine.execute('optimize', { ...workload, ...pin, autonomous: true });
    assert.equal(start.outcome, 'needs-edit', JSON.stringify(start.attempts));
    assert.equal(start.search.stop, 'needs-edit');
    assert.equal(start.search.autonomous, true);
    assert.equal(start.attempts.length, 1);
    assert.ok(existsSync(join(start.workspace, 'app.mjs')));
    assert.match(start.brief, /3 checks/);
    const request = { session: start.session, attempt: start.attempt.id };
    const edit = join(start.workspace, 'app.mjs');
    writeFileSync(edit, 'export function answer(other){return 42;}');
    const wrong = await engine.execute('verify', request);
    assert.equal(wrong.winner, undefined);
    assert.equal(wrong.attempt.result.status, 'rejected', wrong.attempt.result.reason);
    assert.deepEqual(
      wrong.attempt.result.suite?.results.map((r) => r.status),
      ['pass', 'fail', 'fail'],
      JSON.stringify(wrong.attempt.result.suite),
    );
    await assert.rejects(
      engine.execute('apply', request),
      /No verified change to apply|is not the verified change/,
    );
    assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
    writeFileSync(edit, correct);
    const ok = await engine.execute('verify', request);
    const suite = ok.attempt.result.suite;
    assert.equal(ok.winner, request.attempt, JSON.stringify(ok.attempt.result));
    assert.equal(suite.status, 'pass');
    assert.equal(suite.planHash, pin.planHash);
    assert.equal(suite.results[2].guard.baseline, engine.vault.load(request.session).commit);
    assert.notEqual(suite.results[2].guard.baseline, suite.results[2].guard.candidate);
    assert.equal(ok.attempt.previous.at(-1).result.suite.status, 'fail');
    write(pin.checks, plan + ' ');
    await assert.rejects(engine.execute('apply', request), /changed/);
    await assert.rejects(engine.execute('verify', request), /changed/);
    assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
    write(pin.checks, plan);
    await engine.execute('apply', request);
    assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), correct);
    write(pin.checks, plan + ' ');
    await engine.execute('undo', { session: start.session });
    assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
  },
);
test('reviewing a workspace script pins the resolved manifest, including scoped npm names and root scripts', (t) => {
  const steps = [
    { id: 'root', kind: 'resources', script: 'start', workspace: '.', maxTime: '1s' },
    { id: 'worker', kind: 'guard', script: 'bench', workspace: '@demo/worker' },
    { id: 'by-path', kind: 'guard', script: 'bench', workspace: './packages/jobs' },
    { id: 'implicit', kind: 'guard', script: 'bench' },
  ];
  const { root, write, pin } = setup(t, steps);
  write(
    'package.json',
    JSON.stringify({ name: 'demo', workspaces: ['packages/*'], scripts: { start: 'node app.mjs' } }),
  );
  mkdirSync(join(root, 'packages/jobs'), { recursive: true });
  const pkg = (run) =>
    write('packages/jobs/package.json', JSON.stringify({ name: '@demo/worker', scripts: { bench: run } }));
  pkg('node bench.mjs');
  const bound = pinReview(root, pin);
  assert.deepEqual(
    bound.inputs.map((i) => i.path),
    ['package.json', 'packages/jobs/package.json'],
  );
  assertReview(root, bound);
  pkg('node altered.mjs');
  assert.throws(() => assertReview(root, bound), /changed/);
});

test('a session cannot lose the required plan while keeping its original request or active search', (t) => {
  const { root, pin } = setup(t, [size]);
  const reviewPlan = pinReview(root, pin);
  const a = {
    id: 'a1',
    choice: { kind: 'local' },
    result: { status: 'keep', timing: { low: 2, high: 3 } },
  };
  assert.equal(choose({ attempts: [a], request: pin }), undefined);
  assert.equal(choose({ attempts: [a], search: { goal: 'speed', reviewPlan } }), undefined);
  assert.equal(choose({ attempts: [a], request: {} })?.id, 'a1');
});

async function verifiedWinner(engine, write) {
  app(write);
  const start = await engine.execute('optimize', { ...workload, autonomous: true });
  const request = { session: start.session, attempt: start.attempt.id };
  writeFileSync(join(start.workspace, 'app.mjs'), correct);
  const ok = await engine.execute('verify', request);
  assert.equal(ok.winner, request.attempt, JSON.stringify(ok.attempt.result));
  return request;
}

test('a pinned optimization refuses a linked Python checkout before certifying an edit', async (t) => {
  const { engine, root, write, pin } = setup(t, [guard]);
  app(write);
  const site = join(
    root,
    '.venv',
    ...(process.platform === 'win32' ? ['Lib'] : ['lib', 'python3.13']),
    'site-packages',
  );
  mkdirSync(site, { recursive: true });
  writeFileSync(join(site, '__editable__.example.pth'), 'import __editable___example_finder');
  const start = await engine.execute('optimize', { ...workload, ...pin, autonomous: true });
  assert.equal(start.outcome, 'needs-edit');
  writeFileSync(join(start.workspace, 'app.mjs'), correct);
  const request = { session: start.session, attempt: start.attempt.id };
  const verified = await engine.execute('verify', request);
  assert.equal(verified.attempt.result.status, 'inconclusive');
  assert.match(verified.attempt.result.reason, /editable/);
  assert.equal(verified.attempt.result.timing, undefined);
  assert.equal(verified.winner, undefined);
  await assert.rejects(
    engine.execute('apply', request),
    /No verified change to apply|is not the verified change/,
  );
  assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
});

test('rechecking an earlier winner keeps a limit added to the session', { timeout: 140000 }, async (t) => {
  const { engine, root, write } = setup(t, [size]);
  const first = await verifiedWinner(engine, write);
  const capped = await engine.execute('prepare', { session: first.session, maxTime: '1ms' });
  assert.equal(capped.winner, undefined);
  assert.equal(capped.objective.maxTime, '1ms');
  const again = await engine.execute('verify', first);
  assert.equal(again.objective.maxTime, '1ms');
  assert.equal(again.attempt.objective.maxTime, '1ms');
  assert.equal(again.attempt.result.timing.limits.status, 'exceeded');
  assert.equal(again.attempt.result.status, 'rejected');
  assert.equal(again.winner, undefined);
  await assert.rejects(
    engine.execute('apply', first),
    /No verified change to apply|is not the verified change/,
  );
  assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
});

test(
  'a session whose first run stopped before any trial keeps its goal and limits',
  { timeout: 90000 },
  async (t) => {
    const { engine, write } = setup(t, [size]);
    app(write);
    const { budget: _budget, ...first } = workload;
    // The scan is saved first. The unknown strategy is refused afterwards.
    await assert.rejects(
      engine.execute('go', {
        ...first,
        goal: 'cpu',
        slowdown: 0.02,
        maxCpu: '2s',
        strategy: 'not-a-strategy',
      }),
    );
    const [key] = engine.vault.list();
    assert.ok(key, 'the scan must be saved');
    const session = engine.vault.load(key).id;
    const preview = await engine.execute('plan', { session, focus: 'app.mjs' });
    assert.equal(preview.actions.find((x) => x.command === 'prepare').args.maxCpu, '2s');
    const next = await engine.execute('prepare', { session, focus: 'app.mjs' });
    assert.deepEqual(next.objective, { goal: 'cpu', slowdown: 0.02, maxCpu: '2s' });
    assert.deepEqual(next.attempt.objective, next.objective);
  },
);

test(
  'a resumed search that stops before its first trial keeps the verified winner',
  { timeout: 140000 },
  async (t) => {
    const { engine, root, write } = setup(t, [size]);
    const first = await verifiedWinner(engine, write);
    const stop = new AbortController();
    // Cancel right before the first checkout of the resumed run.
    const resumed = new Engine(
      root,
      (text) => {
        if (text.startsWith('Preparing ')) stop.abort();
      },
      stop.signal,
    );
    await assert.rejects(resumed.execute('optimize', { session: first.session, budget: 60 }));
    const status = await engine.execute('status', { session: first.session });
    assert.equal(status.attempts.length, 1, 'precondition · no trial was created');
    assert.equal(status.winner, first.attempt);
    assert.equal(status.outcome, 'verified');
    assert.equal(status.search.stop, 'needs-edit');
    await engine.execute('apply', first);
    assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), correct);
  },
);
