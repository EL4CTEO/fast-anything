import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { parse } from 'yaml';
import { recheckTime } from '../dist/calibration.js';
import { githubRange, exitFor } from '../dist/pr/command.js';
import { changedLines, primaryFault } from '../dist/pr/diagnosis.js';
import { combined, completeOutput, completeTests, evidence } from '../dist/pr/measure.js';
import { readPolicy, reviewInputs } from '../dist/pr/policy.js';
import { proofOf, identifiedPatch } from '../dist/pr/proof.js';
import { renderReview } from '../dist/pr/report.js';
import { hash } from '../dist/system.js';

const w = {
  id: 'billing',
  run: ['node', 'runner.mjs'],
  maxIncreasePercent: { time: 10, memory: 5, cpu: 15 },
};
const config = { schema: 1, runs: 3, test: ['node', '--test', 'test.mjs'], workloads: [w] };
const policy = readPolicy(JSON.stringify(config));
const plan = { policy, inputs: reviewInputs(policy, '') };
const observed = { stdout: 'exact', files: 0, state: 0 };
const comparison = {
  status: 'pass',
  observed,
  checks: ['test'],
  testCounts: { runner: 'node:test', before: 3, after: 3 },
};
const triple = (x) => [x, x, x];
function reading(before, after, unit) {
  return {
    unit,
    before,
    after,
    ratio: after / before,
    saving: 1 - after / before,
    low: before / after,
    high: before / after,
    noise: 0.01,
    samples: { base: triple(before), trial: triple(after), control: triple(before) },
  };
}
function measured() {
  return {
    ...reading(1, 1, 'seconds'),
    speedup: 1,
    minGain: 0,
    resources: {
      memory: reading(1e6, 2e6, 'bytes'),
      cpu: reading(1, 1, 'seconds'),
      gpu: reading(50, 90, 'milliseconds'),
      vram: reading(100, 300, 'bytes'),
    },
  };
}
test('pull request policy is bounded, explicit and relative to the project', () => {
  const read = (x) => readPolicy(JSON.stringify({ ...config, ...x }));
  assert.deepEqual(read({}).suggest, []);
  for (const entry of [
    { schema: 2 },
    { runs: 2 },
    { runs: 22 },
    { timeout: 0 },
    { project: '../elsewhere' },
    { project: '.git/hooks' },
    { suggest: ['C:/src'] },
    { protect: ['.env'] },
    { build: [''] },
    { test: ['node', 'foo\nbar'] },
    { workloads: [] },
    { workloads: [w, { ...w, id: 'BILLING' }] },
    { workloads: [{ ...w, workload: 'monthly' }] },
    { workloads: [{ ...w, run: undefined }] },
    { workloads: [{ ...w, run: 'node app' }] },
    { workloads: [{ ...w, id: 'x|markdown' }] },
    { workloads: [{ ...w, maxIncreasePercent: { time: -1 } }] },
    { workloads: [{ ...w, maxIncreasePercent: { memory: 5 } }] },
    { typo: true },
  ])
    assert.throws(() => read(entry));
  assert.throws(() => readPolicy(' '.repeat(65537)), /64 KiB/);
  assert.throws(() => readPolicy('{'), /Invalid JSON/);
});
test('common launchers, selector arguments and files named in fast.toml are protected', () => {
  for (const [run, file] of [
    [['npm', 'run', 'bench'], 'package.json'],
    [['node', 'bench/run'], 'bench/run.js'],
    [['python', '-m', 'bench.run'], 'bench/run.py'],
    [['pytest', 'spec/test_x.py::test_y'], 'spec/test_x.py'],
    [['node', 'app.mjs', '--fixture=./fixed/input.json'], 'fixed/input.json'],
  ]) {
    assert.ok(reviewInputs({ ...policy, workloads: [{ ...w, run }] }, '').paths.includes(file), file);
  }
  const named = { ...policy, workloads: [{ id: 'one', workload: 'from-toml' }] };
  const toml =
    '[[workload]]\nname="from-toml"\nrun=["node","write.cjs"]\noutputs=["result.txt"]\nstate=[["node","after.cjs"]]\n';
  assert.throws(() => reviewInputs(policy, toml), /named workload/);
  assert.throws(() => reviewInputs(named, ''), /unique/);
  assert.throws(() => reviewInputs(named, toml + 'ignore_lines=[".*"]'), /unfiltered/);
  const x = reviewInputs(named, toml);
  assert.ok(x.paths.includes('write.cjs') && x.paths.includes('after.cjs'));
  assert.deepEqual(x.observations.get('one'), { files: true, state: true });
});
test('simultaneous time, CPU, peak memory, GPU and VRAM gates use the same three groups', () => {
  const workload = { ...w, maxIncreasePercent: { ...w.maxIncreasePercent, gpu: 10, vram: 10 } };
  const data = measured();
  data.goal = 'gpu';
  data.samples.privateText = 'never export process data';
  const c = evidence(workload, plan, comparison, data);
  for (const row of c.rows) {
    const src = row.metric === 'time' ? data.samples : data.resources[row.metric].samples;
    assert.deepEqual(Object.keys(row.samples).sort(), ['base', 'control', 'trial']);
    for (const key of ['base', 'control', 'trial']) assert.deepEqual(row.samples[key], src[key]);
  }
  assert.equal(c.status, 'regression');
  assert.deepEqual(
    c.rows.map((r) => [r.metric, r.status]),
    [
      ['time', 'pass'],
      ['memory', 'regression'],
      ['cpu', 'pass'],
      ['gpu', 'regression'],
      ['vram', 'regression'],
    ],
  );
  assert.equal(primaryFault(plan, [c]).metric, 'vram');
  delete data.resources.gpu;
  delete data.resources.vram;
  delete data.resources.cpu;
  data.resources.memory = reading(100, 100, 'bytes');
  assert.equal(evidence(workload, plan, comparison, data).status, 'inconclusive');
  const informational = evidence({ ...w, maxIncreasePercent: { time: 10 } }, plan, comparison, data);
  assert.equal(informational.status, 'pass');
  assert.deepEqual(
    informational.rows.map((r) => r.status),
    ['pass', 'measured', 'unavailable'],
  );
});
test('a short CPU measurement cannot pass when exact resampling crosses the limit', () => {
  // Nine observed Windows samples from the node-semver field review, in 1/64 s ticks.
  const ticks = (values) => values.map((n) => n / 64);
  const nine = (x) => Array(9).fill(x);
  const data = measured();
  data.samples = { base: nine(1), trial: nine(1), control: nine(1) };
  data.resources.cpu = {
    ...reading(7 / 64, 7 / 64, 'seconds'),
    low: 6 / 7,
    high: 7 / 5,
    noise: 1 / 6,
    samples: {
      base: ticks([7, 7, 9, 7, 7, 8, 7, 6, 7]),
      trial: ticks([9, 5, 6, 7, 8, 9, 6, 5, 7]),
      control: ticks([7, 6, 6, 10, 6, 6, 8, 8, 7]),
    },
  };
  const reviewed = evidence(
    { ...w, maxIncreasePercent: { time: 15, cpu: 25 } },
    { ...plan, policy: { ...policy, runs: 9 } },
    comparison,
    data,
  );
  const cpu = reviewed.rows.find((row) => row.metric === 'cpu');
  assert.equal(cpu.status, 'inconclusive');
  assert.equal(reviewed.status, 'inconclusive');
  assert.ok(Math.abs(cpu.high - (9 / 7 - 1)) < 1e-12);
  assert.equal(data.resources.cpu.low, 6 / 7);
});
test('a sampled regression needs support from both the full interval and the control', () => {
  const data = measured();
  data.resources.memory = reading(100, 100, 'bytes');
  Object.assign(data, reading(1, 1.5, 'seconds'), { speedup: 1 / 1.5 });
  const slower = { ...comparison, status: 'regression' };
  const run = () => evidence(w, plan, slower, data);
  assert.equal(run().status, 'regression');
  data.samples.trial = [1, 1.5, 1.5];
  assert.equal(run().rows[0].low, 0);
  assert.equal(run().status, 'inconclusive');
  data.samples.trial = triple(1.5);
  data.samples.control = [0.5, 1, 1];
  assert.equal(run().rows[0].noise, 1);
  assert.equal(run().status, 'inconclusive');
  data.resources.memory = reading(100, 300, 'bytes');
  assert.equal(run().status, 'regression');
});
test('a recount cannot narrow the worker interval or erase the GPU polling margin', () => {
  const data = measured();
  data.resources.memory = reading(100, 100, 'bytes');
  data.low = 0.8;
  const gpu = { ...w, maxIncreasePercent: { time: 10, gpu: 10 } };
  data.resources.gpu = { ...reading(100, 100, 'milliseconds'), windowMs: 10 };
  const c = evidence(gpu, plan, comparison, data);
  assert.equal(c.rows[0].status, 'inconclusive');
  assert.equal(c.rows[0].high, 0.25);
  const row = c.rows.find((r) => r.metric === 'gpu');
  assert.ok(Math.abs(row.high - 0.2) < 1e-12);
  assert.equal(row.status, 'inconclusive');
  assert.equal(c.status, 'inconclusive');
});
test('missing samples, wrong units, shifted medians and noise never prove savings', () => {
  for (const corrupt of [
    (t) => t.samples.base.pop(),
    (t) => delete t.samples.trial[0],
    (t) => (t.samples.control[2] = 0),
    (t) => (t.after = 2),
    (t) => (t.high = NaN),
    (t) => (t.low = 2),
    (t) => (t.resources.memory.unit = 'seconds'),
    (t) => delete t.resources.memory.samples.control[1],
    (t) => (t.resources.memory.noise = 1),
    (t) => (t.resources.memory.after = 5),
    (t) => (t.resources.memory.samples.trial = []),
  ]) {
    const t = measured();
    corrupt(t);
    assert.equal(evidence(w, plan, comparison, t).status, 'inconclusive');
  }
  assert.equal(combined([]), 'inconclusive');
  assert.equal(combined([{ status: 'regression' }, { status: 'mismatch' }]), 'mismatch');
  assert.equal(combined([{ status: 'regression' }, { status: 'inconclusive' }]), 'regression');
  for (const status of ['pass', 'skipped', 'preview']) assert.equal(exitFor(status), 0);
  for (const status of ['mismatch', 'regression', 'inconclusive']) assert.equal(exitFor(status), 3);
});
test('a neutral result requires observable output and undiminished test coverage', () => {
  for (const stdout of ['filtered', 'empty', 'ignored'])
    assert.ok(!completeOutput({ ...observed, stdout }));
  assert.ok(completeOutput({ ...observed, stdout: 'empty', files: 1 }));
  assert.ok(completeOutput({ ...observed, stdout: 'empty', state: 2 }));
  assert.ok(!completeOutput({ ...observed, stdout: 'ignored', files: 1 }));
  assert.ok(!completeTests({ before: 0, after: 0 }));
  const run = (extra) => evidence(w, plan, { ...comparison, ...extra }, measured());
  assert.equal(run({ status: 'mismatch' }).status, 'mismatch');
  assert.equal(run({ checks: [] }).reason, 'tests');
  assert.equal(run({ testCounts: { before: 3, after: 1 } }).status, 'mismatch');
  assert.equal(run({ testCounts: { before: 3, after: null } }).status, 'inconclusive');
  assert.equal(run({ observed: { ...observed, stdout: 'empty' } }).reason, 'output');
  assert.equal(
    evidence(
      w,
      { ...plan, inputs: { ...plan.inputs, observations: new Map([[w.id, { files: true }]]) } },
      comparison,
      measured(),
    ).reason,
    'output',
  );
});
test('hunk ranges include additions and exclude deletion-only boundaries', () => {
  assert.deepEqual(changedLines('@@ -1 +1 @@\n+x\n@@ -5,4 +5,0 @@\n@@ -11,2 +9,3 @@ function x()'), [
    [1, 1],
    [9, 11],
  ]);
});

function winner() {
  const symbol = { file: 'energy.mjs', name: 'cost', line: 9 };
  const rule = { id: 'stream-sum', line: 12, strategy: 'algorithm' };
  const hot = { symbol, rewrites: [rule] };
  const timing = { ...reading(2, 1, 'seconds'), goal: 'speed', minGain: 0.03, speedup: 2 };
  timing.recheck = recheckTime(timing);
  const counters = { recorded: 7, heldOut: 2, generated: 4, caught: 1, mutants: 1, skipped: 0 };
  const replay = {
    ...counters,
    capture: {
      tests: 'passed',
      targets: [
        { target: 'energy.mjs::cost', visible: 5, heldOut: 2, callsSeen: 25, fromTests: 1, unusable: 0 },
      ],
    },
    targets: [
      {
        source: 'energy.mjs::cost',
        runtime: 'energy.mjs::cost',
        counts: { ...counters, mutations: [{ status: 'caught' }] },
      },
    ],
  };
  const attempt = {
    id: 'a1',
    implementation: 'builtin',
    choice: { kind: 'local', rewrite: { ...rule } },
    focus: { ...symbol },
    paths: ['energy.mjs'],
    files: { 'energy.mjs': ['before', 'after'] },
    verifiedAt: 'today',
    patch: hash('original'),
    objective: { goal: 'speed' },
    result: { ...comparison, status: 'keep', level: 'replay', timing, replay },
  };
  return {
    view: { attempts: [attempt], winner: 'a1' },
    hot,
    fault: { metric: 'time', workload: w },
    attempt,
  };
}
test('only the single verified, fully replayed built-in winner can produce a patch', () => {
  const { view, hot, fault } = winner();
  const proof = proofOf(view, hot, fault);
  assert.equal(proof.proof.recorded, 7);
  assert.throws(
    () => identifiedPatch({}, 'energy.mjs', { attempt: { id: 'a1' }, diff: 'original!' }, proof),
    /identity/,
  );
  assert.throws(
    () =>
      identifiedPatch(
        {},
        'energy.mjs',
        { attempt: { id: 'a1' }, diff: 'original', draftChanged: true },
        proof,
      ),
    /identity/,
  );
  for (const mutate of [
    (a, v) => (v.winner = 'a2'),
    (a, v) => v.attempts.push(a),
    (a) => (a.choice.kind = 'port'),
    (a) => (a.implementation = 'editor'),
    (a) => (a.additional = [{}]),
    (a) => (a.choice.rewrite.id = 'another-rule'),
    (a) => (a.objective.goal = 'memory'),
    (a) => a.focus.line++,
    (a) => a.paths.push('extra'),
    (a) => (a.files.extra = ['old', 'new']),
    (a) => (a.result.level = 'workload'),
    (a) => (a.result.status = 'inconclusive'),
    (a) => (a.result.observed = { ...observed, stdout: 'filtered' }),
    (a) => (a.result.checks = []),
    (a) => (a.result.timing.recheck.agrees = false),
    (a) => (a.result.timing.samples.trial = [4, 4, 4]),
    (a) => delete a.result.replay.capture,
    (a) => (a.result.replay.capture.tests = 'failed'),
    (a) => (a.result.replay.capture.tests = 'omitted'),
    (a) => a.result.replay.capture.targets[0].visible++,
    (a) => a.result.replay.capture.targets[0].unusable++,
    (a) => (a.result.replay.capture.targets[0].target = 'other.mjs::cost'),
    (a) => a.result.replay.skipped++,
    (a) => (a.result.replay.recorded = 0),
    (a) => (a.result.replay.heldOut = 0),
    (a) => (a.result.replay.caught = 0),
    (a) => (a.result.replay.targets[0].counts.mutations[0].status = 'survived'),
  ]) {
    const x = winner();
    mutate(x.attempt, x.view);
    assert.equal(proofOf(x.view, x.hot, x.fault), undefined, String(mutate));
  }
});
test('GitHub event rejects forks, non-owners, public repositories, reruns by another actor and symbolic revisions', () => {
  const owner = { id: 1, login: 'alice' },
    repo = { id: 7, owner, private: true, full_name: 'alice/private' };
  const event = {
    sender: owner,
    action: 'opened',
    repository: repo,
    pull_request: {
      user: owner,
      base: { repo: { id: 7 }, sha: 'a'.repeat(40) },
      head: { repo: { id: 7 }, sha: 'b'.repeat(40) },
    },
  };
  const env = {
    GITHUB_EVENT_NAME: 'pull_request',
    GITHUB_REPOSITORY_ID: '7',
    GITHUB_REPOSITORY: repo.full_name,
    GITHUB_ACTOR: 'alice',
    GITHUB_TRIGGERING_ACTOR: 'alice',
  };
  assert.deepEqual(githubRange(event, env), { base: 'a'.repeat(40), head: 'b'.repeat(40) });
  for (const change of [
    (e) => (e.repository.private = false),
    (e) => (e.sender = { id: 3, login: 'alice' }),
    (e) => (e.action = 'closed'),
    (e) => (e.pull_request.user = { ...owner, id: 2 }),
    (e) => (e.pull_request.head.repo.id = 9),
    (e) => (e.pull_request.base.repo.id = 9),
    (e) => (e.pull_request.head.sha = 'HEAD'),
    (_, x) => (x.GITHUB_EVENT_NAME = 'pull_request_target'),
    (_, x) => (x.GITHUB_TRIGGERING_ACTOR = 'eve'),
    (_, x) => (x.GITHUB_ACTOR = 'eve'),
    (_, x) => (x.GITHUB_REPOSITORY_ID = '1'),
    (_, x) => (x.GITHUB_REPOSITORY = 'alice/other'),
  ]) {
    const e = structuredClone(event),
      x = { ...env };
    change(e, x);
    assert.throws(() => githubRange(e, x), /owner-triggered/);
  }
});
test('the review workflow checks out the pinned base, denies writes and uploads only a verified patch', () => {
  const text = readFileSync('.github/workflows/fast-anything-pr.yml', 'utf8');
  const workflow = parse(text);
  assert.deepEqual(Object.keys(workflow.on), ['pull_request']);
  assert.deepEqual(workflow.permissions, { contents: 'read' });
  const job = workflow.jobs.performance;
  assert.equal(job['runs-on'], 'ubuntu-24.04');
  assert.ok(job['timeout-minutes'] <= 12);
  for (const term of [
    'repository.private',
    'pull_request.head.repo.id',
    'github.repository_owner',
    'github.triggering_actor',
  ])
    assert.ok(job.if.includes(term));
  const actions = job.steps.filter((s) => s.uses);
  for (const s of actions) assert.match(s.uses, /^actions\/[a-z-]+@[0-9a-f]{40}$/);
  assert.equal(actions[0].with['persist-credentials'], false);
  assert.equal(actions[0].with['fetch-depth'], 0);
  assert.match(actions[0].with.ref, /pull_request\.base\.sha/);
  assert.match(actions.at(-1).if, /!cancelled\(\).*outputs\.verified/);
  assert.match(actions.at(-1).with.path, /runner\.temp.*\/fast-anything\.patch$/);
  assert.doesNotMatch(text, /secrets\.|pull_request_target|write-all|github\.token/);
});
test('GitHub summary distinguishes the failing head from a verified fix and omits project logs', () => {
  const c = evidence(w, plan, comparison, measured());
  const s = {
    schema: 1,
    action: 'pr',
    platform: 'win32',
    status: 'regression',
    runs: 3,
    project: 'app',
    base: 'f'.repeat(40),
    head: 'b'.repeat(40),
    baseline: 'a'.repeat(40),
    policyHash: hash('go'),
    changedFiles: 1,
    checks: [{ ...c, log: 'PRIVATE_MARKER' }],
    diagnosis: {
      id: w.id,
      metric: 'memory',
      hotspot: { name: 'billing', file: 'x.mjs', share: 0.5, line: 3 },
    },
    suggestion: {
      status: 'verified',
      checks: [{ ...c, status: 'pass' }],
      saved: true,
      sha256: hash('diff'),
      line: 4,
      rule: 'stream-sum',
      proof: { recorded: 2, heldOut: 1, generated: 2, caught: 1, mutants: 1 },
    },
  };
  const md = renderReview(s, true);
  for (const pattern of [
    /Performance regression/,
    /With patch/,
    /still fails/,
    /app\/x.mjs#L4/,
    /planted errors caught/,
    /committed memory/,
    /git apply --check/,
    /95%/,
  ])
    assert.match(md, pattern);
  assert.doesNotMatch(md, /PRIVATE_MARKER|\x1b|diff --git/);
  assert.doesNotMatch(
    renderReview({ ...s, suggestion: { status: 'withheld', reason: 'recheck' } }, true),
    /Verified patch ready/,
  );
});
