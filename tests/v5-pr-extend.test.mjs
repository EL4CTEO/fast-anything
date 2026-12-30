import assert from 'node:assert/strict';
import { test } from 'node:test';
import { evidence, needsMore } from '../dist/pr/measure.js';
import { mostRuns, readPolicy, reviewInputs } from '../dist/pr/policy.js';
import { renderReview, unsettled } from '../dist/pr/report.js';
import { hash } from '../dist/system.js';

// A first reading whose rows settle nothing is taken again once, with the most runs a policy may ask for.
// The limits stay the same and only the second measurement is judged. A change to a text file used to
// read "More evidence needed" on Windows, where one tick of the CPU clock is 6% of a quarter second.

const w = {
  id: 'billing',
  run: ['node', 'runner.mjs'],
  maxIncreasePercent: { time: 10, memory: 5, cpu: 15 },
};
const config = { schema: 1, runs: 3, test: ['node', '--test', 'test.mjs'], workloads: [w] };
const policy = readPolicy(JSON.stringify(config));
const plan = { policy, inputs: reviewInputs(policy, '') };
const comparison = {
  status: 'pass',
  observed: { stdout: 'exact', files: 0, state: 0 },
  checks: ['test'],
  testCounts: { runner: 'node:test', before: 3, after: 3 },
};
const group = (x, runs) => Array.from({ length: runs }, () => x);
function reading(before, after, unit, runs = 3, noise = 0.01) {
  return {
    unit,
    before,
    after,
    ratio: after / before,
    saving: 1 - after / before,
    low: before / after,
    high: before / after,
    noise,
    samples: { base: group(before, runs), trial: group(after, runs), control: group(before, runs) },
  };
}
function measured({ runs = 3, cpuNoise = 0.01, memoryAfter = 1e6 } = {}) {
  return {
    ...reading(1, 1, 'seconds', runs),
    speedup: 1,
    minGain: 0,
    resources: {
      memory: reading(1e6, memoryAfter, 'bytes', runs),
      cpu: reading(1, 1, 'seconds', runs, cpuNoise),
    },
  };
}

test('only a measured reading that settles nothing is taken again, and only below the most runs', () => {
  const steady = evidence(w, plan, comparison, measured());
  assert.equal(steady.status, 'pass');
  assert.equal(needsMore(steady, 3), false);

  // The two CPU groups of the same code differ by more than the limit: nothing can be said from this few.
  const noisy = evidence(w, plan, comparison, measured({ cpuNoise: 0.3 }));
  assert.equal(noisy.status, 'inconclusive');
  assert.deepEqual(
    noisy.rows.map((row) => [row.metric, row.status]),
    [
      ['time', 'pass'],
      ['memory', 'pass'],
      ['cpu', 'inconclusive'],
    ],
  );
  assert.equal(needsMore(noisy, 3), true);
  assert.equal(needsMore(noisy, 7), true);
  // a reading that already used the most runs stands
  assert.equal(needsMore(noisy, mostRuns), false);

  // A regression and a change in behaviour are verdicts, not a lack of evidence.
  const heavier = evidence(w, plan, comparison, measured({ memoryAfter: 2e6 }));
  assert.equal(heavier.status, 'regression');
  assert.equal(needsMore(heavier, 3), false);
  const changed = evidence(w, plan, { ...comparison, status: 'mismatch' }, measured());
  assert.equal(changed.status, 'mismatch');
  assert.equal(needsMore(changed, 3), false);

  // A check that could not be measured names its reason; more runs of the same would not help.
  for (const issue of ['baseline', 'dependencies', 'unchanged']) {
    const blocked = evidence(w, plan, { ...comparison, issue }, measured());
    assert.equal(blocked.status, 'inconclusive', issue);
    assert.ok(blocked.reason, issue);
    assert.equal(needsMore(blocked, 3), false, issue);
  }
  const untested = evidence(w, plan, { ...comparison, checks: [] }, measured());
  assert.equal(untested.reason, 'tests');
  assert.equal(needsMore(untested, 3), false);
});

test('the second measurement is checked against its own number of runs and judged by the same limits', () => {
  assert.equal(mostRuns, 21);
  assert.equal(readPolicy(JSON.stringify({ ...config, runs: mostRuns })).runs, mostRuns);
  assert.throws(() => readPolicy(JSON.stringify({ ...config, runs: mostRuns + 1 })));

  const larger = measured({ runs: mostRuns });
  // 21 readings per group are not evidence for a policy of 3 unless the caller says 21 were taken
  assert.equal(evidence(w, plan, comparison, larger).reason, 'evidence');
  const again = evidence(w, plan, comparison, larger, mostRuns);
  assert.equal(again.status, 'pass');
  assert.equal(again.runs, mostRuns);
  // the limits do not move with the number of runs
  const stillHeavier = evidence(
    w,
    plan,
    comparison,
    measured({ runs: mostRuns, memoryAfter: 2e6 }),
    mostRuns,
  );
  assert.equal(stillHeavier.status, 'regression');
  const stillNoisy = evidence(w, plan, comparison, measured({ runs: mostRuns, cpuNoise: 0.3 }), mostRuns);
  assert.equal(stillNoisy.status, 'inconclusive');
  assert.equal(needsMore(stillNoisy, mostRuns), false);
});

test('the report says when a workload was measured again, and with how many runs', () => {
  const check = {
    ...evidence(w, plan, comparison, measured({ runs: mostRuns }), mostRuns),
    extendedFrom: 3,
  };
  const review = {
    schema: 1,
    action: 'pr',
    platform: 'linux',
    status: 'pass',
    runs: 3,
    project: 'app',
    base: 'f'.repeat(40),
    head: 'b'.repeat(40),
    baseline: 'a'.repeat(40),
    policyHash: hash('go'),
    changedFiles: 1,
    checks: [check],
  };
  for (const markdown of [true, false]) {
    const text = renderReview(review, markdown).replace(/\s+/g, ' ');
    assert.match(text, /The first 3 runs per group settled nothing/, text);
    assert.match(
      text,
      /measured again with 21\. Only the second measurement is judged, by the same limits\./,
    );
    assert.match(text, /Medians of 3 runs per group \(more where a workload was measured again\)/);
  }
  const plain = renderReview({ ...review, checks: [{ ...check, extendedFrom: undefined }] }, true);
  assert.ok(!/measured again/.test(plain), plain);
});

test('an unsettled row says which measurement it is and shows the numbers that left it open', () => {
  const noisy = evidence(w, plan, comparison, measured({ cpuNoise: 0.3 }));
  const cpu = noisy.rows.find((row) => row.metric === 'cpu');
  assert.equal(
    unsettled(cpu),
    'CPU time: the base measured against itself varied by 30.0%, more than the 15.0% limit, so a change that small cannot be told from chance.',
  );
  // quiet groups whose interval lies on both sides of the limit
  assert.equal(
    unsettled({
      metric: 'time',
      unit: 'seconds',
      status: 'inconclusive',
      limit: 0.1,
      before: 1,
      after: 1.08,
      low: 0.04,
      high: 0.13,
      noise: 0.02,
    }),
    'Elapsed time: the change lies between +4.0% and +13.0%, on both sides of the 10.0% limit.',
  );
  assert.equal(
    unsettled({ metric: 'memory', unit: 'bytes', status: 'inconclusive', limit: 0.05 }),
    'Peak memory has no usable reading.',
  );
  // a bound of exactly zero is a reading
  assert.match(
    unsettled({
      metric: 'time',
      unit: 'seconds',
      status: 'inconclusive',
      limit: 0.1,
      before: 1,
      after: 1,
      low: 0,
      high: 0.2,
      noise: 0.02,
    }),
    /between 0\.0% and \+20\.0%/,
  );

  const review = (check) => ({
    status: 'inconclusive',
    baseline: 'a'.repeat(40),
    head: 'b'.repeat(40),
    project: '.',
    changedFiles: 1,
    runs: 3,
    workloads: [w],
    checks: [check],
  });
  const first = renderReview(review({ ...noisy, runs: 3 }), true);
  assert.match(first, /CPU time: the base measured against itself varied by 30\.0%/);
  assert.match(first, /Give each run more work or collect more runs\./);
  // after the most runs, asking for more runs would be advice nobody can follow
  const last = renderReview(review({ ...noisy, runs: mostRuns, extendedFrom: 3 }), true);
  assert.match(last, /Give each run more work, or measure on a quieter machine\./);
  assert.ok(!/collect more runs/.test(last), last);
});
