import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { readFileSync, writeFileSync, mkdtempSync, mkdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Engine } from '../dist/engine.js';
import { choose, rankedTradeoffs } from '../dist/optimizer.js';
import { recheckTime } from '../dist/calibration.js';
import { confirmSelection } from '../dist/engine/confirmation.js';
import { evidenceDigest, startConfirmation, stopConfirmation } from '../dist/confirmation.js';
import { guide } from '../dist/guidance.js';

const patch = '7'.repeat(64);
function run(seed) {
  const t = {
    goal: 'speed',
    minGain: 0.03,
    noise: 0.01,
    before: 1,
    after: 0.5,
    speedup: 2,
    low: 2,
    high: 2,
    memoryRatio: 1,
    paired: {
      rounds: 5,
      wins: 5,
      chance: 1 / 243,
      level: 0.0005,
      proves: false,
      low: 2,
      high: 2,
      order: 'drawn',
      orderSeed: seed,
    },
    samples: { base: Array(5).fill(1), control: Array(5).fill(1), trial: Array(5).fill(0.5) },
  };
  t.recheck = recheckTime(t);
  const counts = { recorded: 3, generated: 2, heldOut: 1, skipped: 0 };
  return {
    status: 'keep',
    level: 'replay',
    replay: {
      ...counts,
      targets: [{ source: 'lib.js::f', runtime: 'lib.js::f', counts: { ...counts } }],
    },
    timing: t,
  };
}

function confirmed() {
  const a = {
    id: 'a1',
    patch,
    objective: { goal: 'speed' },
    choice: { kind: 'local' },
    focus: { file: 'lib.js', name: 'f', line: 1 },
    result: run('1'.repeat(16)),
    previous: [{ patch, result: run('2'.repeat(16)) }],
  };
  const b = { ...structuredClone(a), id: 'a2' };
  return {
    attempts: [a, b],
    request: { confirm: true },
    comparison: ['a1'],
    search: { goal: 'speed', confirm: true },
    confirmation: { status: 'passed', runs: 5, attempt: 'a1', patch, evidence: evidenceDigest(a) },
  };
}

test('only the frozen patch with two complete, separately drawn results is eligible', () => {
  const ok = confirmed();
  assert.equal(choose(ok)?.id, 'a1');
  for (const damage of [
    (s) => delete s.confirmation,
    (s) => (s.confirmation.status = 'pending'),
    (s) => (s.confirmation.status = 'inconclusive'),
    (s) => (s.confirmation.attempt = 'a2'),
    (s) => (s.confirmation.runs = 4),
    (s) => (s.confirmation.patch = 'wrong'),
    (s) => (s.attempts[1].id = 'a1'),
    (s) => (s.attempts[0].previous = {}),
    (s) => (s.attempts[0].previous = []),
    (s) => delete s.attempts[0].previous[0].result,
    (s) => delete s.attempts[0].previous[0].result.timing.recheck,
    (s) => (s.attempts[0].previous[0].result.level = 'workload'),
    (s) => (s.attempts[0].previous[0].patch = 'other'),
    (s) => (s.attempts[0].previous[0].result.status = 'rejected'),
    (s) => (s.attempts[0].previous[0].result.timing.minGain = 0.25),
    (s) => (s.attempts[0].previous[0].result.timing.samples.base[0] = 0.1),
    (s) => (s.attempts[0].previous[0].result.timing.paired.order = 'fixed'),
    (s) => (s.attempts[0].result.timing.paired.orderSeed = '2'.repeat(16)),
    (s) => (s.attempts[0].result.timing.extendedFrom = 3),
    (s) => (s.attempts[0].result.timing.settled = { after: 5, planned: 10 }),
  ]) {
    const s = confirmed();
    damage(s);
    if (s.confirmation) s.confirmation.evidence = evidenceDigest(s.attempts[0]);
    assert.equal(choose(s), undefined, String(damage));
    s.objectives = ['speed', 'memory'];
    assert.equal(rankedTradeoffs(s)?.preferred, undefined, String(damage));
  }
  const rejected = confirmed();
  rejected.comparison = ['a1', 'a2'];
  rejected.attempts[0].result.status = 'inconclusive';
  assert.equal(choose(rejected), undefined, 'no promotion of the runner-up');
});

function resource(n) {
  const s = confirmed();
  s.confirmation.runs = n;
  const goal = { goal: 'memory', slowdown: 0.05 };
  s.objective = goal;
  s.search.goal = goal.goal;
  const a = s.attempts[0];
  a.objective = goal;
  for (const t of [a.result.timing, a.previous[0].result.timing]) {
    const values = (x) => Array(n).fill(x);
    Object.assign(t, {
      goal: 'memory',
      maxSlowdown: 0.05,
      noise: 0.005,
      after: 1,
      speedup: 1,
      low: 1,
      high: 1,
      schedule: { order: t.paired.order, orderSeed: t.paired.orderSeed },
      samples: { base: values(1), trial: values(1), control: values(1) },
      resources: {
        memory: {
          unit: 'bytes',
          before: 1000,
          after: 500,
          ratio: 0.5,
          saving: 0.5,
          low: 2,
          high: 2,
          noise: 0.005,
          samples: { base: values(1000), trial: values(500), control: values(1000) },
        },
      },
    });
    delete t.paired;
    delete t.recheck;
    t.recheck = recheckTime(t);
  }
  s.confirmation.evidence = evidenceDigest(a);
  return s;
}

test('ordinary resource selection checks worker summaries and caps against the measurements', () => {
  const session = (n) => {
    const {
      attempts: [a],
      objective,
    } = resource(n);
    return { attempts: [a], objective };
  };
  for (const n of [5, 23]) {
    const s = session(n);
    assert.equal(choose(s)?.id, 'a1');
    for (const damage of [
      (t) => (t.speedup = 4),
      (t) => (t.noise = 0.1),
      (t) => (t.resources.memory.after = 2000),
      (t) => (t.resources.memory.unit = 'seconds'),
      (t) => (t.resources.memory.ratio = 0.1),
      (t) => (t.resources.memory.saving = 0.9),
      (t) => (t.resources.memory.low = 3),
      (t) => (t.recheck.method = 'unknown'),
      (t) => delete t.recheck.method,
    ]) {
      const bad = structuredClone(s);
      damage(bad.attempts[0].result.timing);
      assert.equal(choose(bad), undefined, n + ' ' + damage);
    }
    // Older long trials had no exact interval. The raw summaries still matter.
    const t = s.attempts[0].result.timing;
    delete t.recheck;
    assert.equal(choose(s)?.id, n > 21 ? 'a1' : undefined);
    t.resources.memory.after = 2000;
    assert.equal(choose(s), undefined);
  }
});

test('exact elapsed control noise must fit a resource cap unless the candidate clearly saves time', () => {
  const t = resource(5).attempts[0].result.timing;
  t.samples.control[0] = 0.5;
  const drift = recheckTime(t);
  assert.equal(drift.noise, 1);
  assert.equal(drift.passesTimeThreshold, false);
  assert.equal(drift.agrees, false);
  t.samples.trial.fill(0.25);
  t.low = 4;
  const faster = recheckTime(t);
  assert.ok(faster.agrees && faster.passesTimeThreshold);
});

test('ordinary selection requires an observable workload or valid replay of the edited target', () => {
  const a = confirmed().attempts[0];
  a.verifiedAt = '2026-01-01T00:00:00Z';
  const winner = (change) => {
    const trial = structuredClone(a);
    const result = trial.result;
    result.observed = { stdout: 'empty', files: 0, state: 0 };
    change(result);
    return choose({ attempts: [trial] })?.id;
  };
  const whole = (r) => {
    r.level = 'workload';
    r.replay = null;
  };
  assert.equal(
    winner(() => {}),
    a.id,
  );
  assert.equal(winner(whole), undefined);
  for (const stdout of ['ignored', 'empty', 'filtered', 'exact']) {
    for (const [files, state] of [
      [0, 0],
      [1, 0],
      [0, 1],
    ]) {
      const observed = { stdout, files, state };
      const expected = files || state || ['exact', 'filtered'].includes(stdout);
      assert.equal(
        winner((r) => {
          whole(r);
          r.observed = observed;
        }),
        expected ? a.id : undefined,
      );
    }
  }
  for (const damage of [
    (r) => (r.observed.files = -1),
    (r) => (r.observed.state = '1'),
    (r) => (r.observed.stdout = 'unknown'),
    (r) => (r.observed = null),
    (r) => delete r.observed,
    (r) => (r.replay.capture = { tests: 'failed' }),
    (r) => delete r.replay,
    (r) => (r.replay.targets[0].source = 'lib.js::other'),
    (r) => (r.replay.targets[0].counts.recorded = 0),
    (r) => (r.level = 'workload'),
  ])
    assert.equal(winner(damage), undefined, String(damage));
});

test('a provisional keep outside the current policy is never presented as success', () => {
  for (const action of ['go', 'optimize', 'verify', 'status', 'report']) {
    const s = confirmed();
    const a = s.attempts[0];
    const view = { action, session: 's1', attempts: [a], currentAttempt: a.id };
    for (const confirmation of [undefined, { status: 'no-winner', runs: 5 }]) {
      const result = guide({ ...view, confirmation });
      assert.equal(result.outcome, 'inconclusive', action);
      assert.match(result.summary, confirmation ? /qualified for confirmation/ : /does not qualify/);
      assert.ok(!result.actions.some((a) => a.command === 'apply'));
    }
  }
});

test('a change to the tails after verification invalidates even a 22-run verdict with the same median', () => {
  const s = resource(22);
  assert.equal(choose(s)?.id, 'a1');
  s.attempts[0].result.timing.resources.memory.samples.trial.fill(4000, 0, 10);
  assert.equal(choose(s), undefined);
  // Even if only the saved digest is recomputed, the samples now
  // contradict the old exact bound. This must fail independently.
  s.confirmation.evidence = evidenceDigest(s.attempts[0]);
  assert.equal(choose(s), undefined);
  assert.equal(recheckTime(s.attempts[0].result.timing).resource.low, 0.25);
  const missing = confirmed();
  delete missing.confirmation.evidence;
  assert.equal(choose(missing), undefined);
});

test('resource proof checks raw medians, control drift, goals and both schedules even beyond 21 runs', () => {
  for (const n of [5, 22, 100]) {
    assert.equal(choose(resource(n))?.id, 'a1');
    for (const damage of [
      (t) => delete t.schedule,
      (t) => (t.schedule.order = 'fixed'),
      (t) => (t.noise = 0.38),
      (t) => t.samples.trial.fill(42),
      (t) => t.samples.control.fill(42),
      (t) => delete t.resources.memory.samples,
      (t) => t.resources.memory.samples.trial.fill(2000),
      (t) => t.resources.memory.samples.control.fill(42),
      (t) => (t.resources.memory.noise = 1.1),
      (t) => (t.resources.memory.unit = 'seconds'),
      (t) => (t.resources.memory.low = 1),
      (t) => (t.maxSlowdown = 0.1),
    ]) {
      const s = resource(n);
      damage(s.attempts[0].previous[0].result.timing);
      s.confirmation.evidence = evidenceDigest(s.attempts[0]);
      assert.equal(choose(s), undefined, n + ' ' + damage);
    }
    const s = resource(n);
    s.objectives = ['memory', 'cpu'];
    const cpu = { ...s.attempts[0].result.timing.resources.memory, unit: 'seconds' };
    s.attempts[0].result.timing.resources.cpu = cpu;
    s.confirmation.evidence = evidenceDigest(s.attempts[0]);
    assert.equal(choose(s), undefined, 'first reading lacks requested axis');
    s.attempts[0].previous[0].result.timing.resources.cpu = cpu;
    s.confirmation.evidence = evidenceDigest(s.attempts[0]);
    assert.equal(choose(s)?.id, 'a1');
  }
});

test('confirmation cannot quietly lose tests, observed outputs or replay cases', () => {
  const s = confirmed();
  const a = s.attempts[0];
  const counts = { recorded: 20, generated: 180, heldOut: 5, skipped: 0, mutants: 3, caught: 2 };
  for (const r of [a.result, a.previous[0].result]) {
    r.checks = ['build', 'test'];
    r.observed = { stdout: 'exact', files: 1, state: 0 };
    r.testCounts = { runner: 'node', before: 100, after: 100 };
    r.replay = {
      ...counts,
      targets: [{ source: 'lib.js::f', runtime: 'lib.js::f', counts: { ...counts } }],
    };
  }
  s.confirmation.evidence = evidenceDigest(a);
  assert.equal(choose(s)?.id, 'a1');
  for (const damage of [
    (r) => r.checks.shift(),
    (r) => delete r.checks,
    (r) => (r.replay.targets[0].counts.caught = r.replay.caught = 1),
    (r) => (r.replay.mutants = 6),
    (r) => (r.testCounts = { runner: 'node', before: 2, after: 2 }),
    (r) => (r.observed.stdout = 'ignored'),
    (r) => (r.replay.generated = 0),
    (r) => (r.replay.targets[0].counts.skipped = 180),
    (r) => delete r.replay.targets,
    (r) => delete r.replay,
  ]) {
    const copy = structuredClone(s);
    damage(copy.attempts[0].result);
    copy.confirmation.evidence = evidenceDigest(copy.attempts[0]);
    assert.equal(choose(copy), undefined, String(damage));
  }
});

test('a pinned guard must retain its test coverage between confirmations', () => {
  const s = confirmed();
  const a = s.attempts[0];
  const plan = {
    checks: 'checks.json',
    planHash: 'a'.repeat(64),
    inputs: [],
    steps: [{ id: 'check', kind: 'guard' }],
  };
  s.reviewPlan = s.search.reviewPlan = a.reviewPlan = plan;
  for (const result of [a.result, a.previous[0].result]) {
    result.suite = {
      status: 'pass',
      exitCode: 0,
      path: plan.checks,
      planHash: plan.planHash,
      results: [
        { ...plan.steps[0], status: 'pass', testCounts: { runner: 'node', before: 100, after: 100 } },
      ],
    };
  }
  const winner = () => {
    s.confirmation.evidence = evidenceDigest(a);
    return choose(s)?.id;
  };
  assert.equal(winner(), 'a1');
  const guard = a.result.suite.results[0];
  guard.testCounts = { runner: 'node', before: 1, after: 1 };
  assert.equal(winner(), undefined);
  guard.testCounts = { runner: 'other', before: 100, after: 100 };
  assert.equal(winner(), undefined);
  delete guard.testCounts;
  assert.equal(winner(), undefined);
  delete a.previous[0].result.suite.results[0].testCounts;
  assert.equal(winner(), 'a1');
});

test('matching but incomplete records cannot stand in for replay of the selected functions', () => {
  const runWith = (change) => {
    const s = confirmed();
    const a = s.attempts[0];
    for (const r of [a.result, a.previous[0].result]) change(r);
    s.confirmation.evidence = evidenceDigest(a);
    return choose(s)?.id;
  };
  for (const change of [
    (r) => (r.checks = 'test'),
    (r) => (r.replay.mutants = r.replay.caught = 1),
    (r) => {
      for (const counts of [r.replay, r.replay.targets[0].counts]) {
        counts.mutants = 3;
        counts.caught = 0;
      }
    },
    (r) => {
      for (const counts of [r.replay, r.replay.targets[0].counts]) {
        counts.mutants = 1;
        counts.caught = 2;
      }
    },
    (r) => delete r.replay,
    (r) => (r.replay = null),
    (r) => (r.replay.targets = []),
    (r) => delete r.replay.targets,
    (r) => (r.replay.targets[0].runtime = 'other.js::f'),
    (r) => (r.replay.targets[0].source = 'lib.js::g'),
    (r) => (r.replay.targets[0].counts.recorded = 1),
    (r) => (r.replay.targets[0].counts.skipped = r.replay.skipped = -1),
    (r) => (r.replay.targets[0].counts.heldOut = r.replay.heldOut = 4),
    (r) => (r.replay = { ...r.replay, recorded: 0, heldOut: 0, adapter: 'rust', targets: undefined }),
    (r) => (r.level = 'workload'),
  ])
    assert.equal(runWith(change), undefined, String(change));
  for (const change of [
    (r) => {
      r.level = 'workload';
      r.replay = null;
    },
    (r) => {
      r.level = 'workload';
      delete r.replay;
    },
    (r) =>
      (r.replay = {
        ...r.replay,
        recorded: 0,
        heldOut: 0,
        provided: 3,
        adapter: 'command',
        targets: undefined,
      }),
  ])
    assert.equal(runWith(change), 'a1', String(change));
});

test('a last-minute edit is stopped before execution and a runner-up cannot replace it', async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa freeze '));
  t.after(() => rmSync(box, { recursive: true, force: true }));
  mkdirSync(join(box, 'base'));
  const s = confirmed();
  s.scan = { level: 'replay' };
  const progress = [],
    saved = [];
  const host = {
    progress: (line) => progress.push(line),
    vault: {
      save: (state) => saved.push(structuredClone(state)),
      dir: () => box,
      patch: () => ({ paths: ['lib.js'], patch: 'modified after selection' }),
    },
  };
  startConfirmation(s, {});
  await confirmSelection(host, s, s.attempts, {});
  assert.equal(s.confirmation.status, 'inconclusive');
  assert.match(s.confirmation.reason, /changed before confirmation/);
  assert.ok(!progress.some((line) => line.startsWith('Creating the verification')));
  assert.equal(s.attempts[1].result.status, 'keep');
  assert.equal(choose(s), undefined);
  assert.ok(saved.length > 0 && saved.every((copy) => choose(copy) === undefined));
  const view = guide({
    action: 'status',
    session: 'example',
    confirmation: s.confirmation,
    attempts: s.attempts,
  });
  assert.equal(view.outcome, 'inconclusive');
  assert.match(view.summary, /changed before confirmation/);
  assert.ok(!view.actions.some((a) => a.command === 'apply'));
});

test('fixed orders and interruption before the fresh run leave the session locked', async () => {
  const fixed = confirmed();
  fixed.attempts[0].result.timing.paired.order = 'fixed';
  const t = fixed.attempts[0].result.timing;
  t.recheck = recheckTime(t);
  startConfirmation(fixed, {});
  await confirmSelection({}, fixed, [fixed.attempts[0]], {});
  assert.equal(fixed.confirmation.status, 'inconclusive');
  assert.match(fixed.confirmation.reason, /seed/);
  const s = confirmed();
  startConfirmation(s, { runs: 11 });
  let saved;
  const host = { vault: { save: (v) => (saved = structuredClone(v)) } };
  const timer = new AbortController();
  await assert.rejects(
    confirmSelection(
      host,
      s,
      s.attempts,
      {},
      { start: performance.now() - 10000, timer, search: { budget: 1 } },
    ),
    { name: 'AbortError' },
  );
  assert.equal(saved.confirmation.status, 'pending');
  assert.equal(saved.confirmation.attempt, 'a1');
  assert.equal(choose(saved), undefined);
  stopConfirmation(s);
  assert.equal(s.confirmation.status, 'inconclusive');
  startConfirmation(s, {});
  assert.equal(s.confirmation.runs, 11);
  assert.equal(choose(s), undefined);
});

test('confirmation requires an explicit trial or search and leaves older sessions readable', async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa only optimize '));
  t.after(() => rmSync(box, { recursive: true, force: true }));
  const e = new Engine(box);
  await assert.rejects(e.execute('verify', { confirm: true }), /optimize/);
  await assert.rejects(e.execute('verify', { session: 's1', confirm: true }), /explicit attempt/);
  await assert.rejects(
    e.execute('verify', { session: 's1', attempt: 'a1', confirm: true, autonomous: true }),
    /optimize/,
  );
  await assert.rejects(e.execute('scan', { confirm: true }), /optimize or verify/);
  const old = confirmed();
  delete old.confirmation;
  delete old.search.confirm;
  delete old.request.confirm;
  delete old.attempts[0].previous;
  assert.equal(choose(old)?.id, 'a1');
});

test(
  'a confirmed local edit is measured again, survives status and cannot be applied with damaged evidence',
  { timeout: 240000 },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa confirm '));
    const root = join(box, 'app');
    mkdirSync(root);
    const old = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(box, 'home');
    t.after(() => {
      if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = old;
      rmSync(box, { recursive: true, force: true, maxRetries: 4 });
    });
    const original =
      'export function match(values, allowed) { return values.filter(x => allowed.includes(x)); }\n';
    const file = join(root, 'lib.mjs');
    writeFileSync(file, original);
    writeFileSync(
      join(root, 'bench.mjs'),
      "import {match} from './lib.mjs';\nconst values=Array.from({length:30000},(_,i)=>i), allowed=values.filter(x=>x%2===0);\nconsole.log(match(values,allowed).length);\n",
    );
    const progress = [];
    const e = new Engine(root, (message) => progress.push(message));
    const view = await e.execute('optimize', {
      mode: 'native',
      focus: 'lib.mjs',
      argv: [process.execPath, 'bench.mjs'],
      whole: true,
      limit: 1,
      budget: 200,
      runs: 3,
      gain: 1.1 / 100,
      confirm: true,
    });
    assert.equal(view.search.tried, 1);
    assert.equal(view.attempts[0].result.timing.minGain, 1.1 / 100);
    assert.equal(view.search.confirm, true);
    assert.equal(readFileSync(file, 'utf8'), original);
    const { session } = view;
    const status = await e.execute('status', { session });
    assert.deepEqual(status.confirmation, view.confirmation);
    assert.equal(status.winner, view.winner);
    const exported = JSON.parse(readFileSync(join(e.vault.dir(session), 'report.json'), 'utf8'));
    assert.deepEqual(exported.confirmation, status.confirmation);
    assert.deepEqual(exported.objective, status.objective);
    if (!view.winner) {
      assert.ok(
        ['no-winner', 'inconclusive', 'rejected'].includes(view.confirmation.status),
        JSON.stringify(view.confirmation),
      );
      await assert.rejects(e.execute('apply', { session }), /No verified change/);
      return;
    }
    const a = view.attempts[0];
    assert.equal(view.winner, a.id);
    assert.equal(view.confirmation.status, 'passed');
    assert.equal(view.confirmation.patch, a.patch);
    assert.equal(a.previous.length, 1);
    assert.equal(a.previous[0].patch, a.patch);
    assert.notEqual(a.result.timing.paired.orderSeed, a.previous[0].result.timing.paired.orderSeed);
    assert.equal(a.result.timing.samples.trial.length, 3);
    assert.match(status.summary, /Confirmed a1 with 3 fresh runs per side/);
    assert.match(readFileSync(join(e.vault.dir(session), 'PROOF.md'), 'utf8'), /Confirmed a1/);
    assert.equal(progress.filter((line) => line === 'Checking patch scope').length, 2);
    const broken = e.vault.load(session);
    broken.attempts[0].files = {};
    assert.throws(() => e.vault.deliver(broken, broken.attempts[0], false), /saved file list/);
    await e.execute('apply', { session });
    assert.notEqual(readFileSync(file, 'utf8'), original);
    await e.execute('undo', { session });
    assert.equal(readFileSync(file, 'utf8'), original);
    const saved = e.vault.load(session);
    saved.attempts[0].previous[0].patch = '9'.repeat(64);
    e.vault.save(saved);
    assert.throws(() => e.vault.deliver(saved, saved.attempts[0], false), /confirmed winner/);
    assert.equal((await e.execute('status', { session })).winner, undefined);
    await assert.rejects(e.execute('apply', { session }), /No verified change/);
  },
);
