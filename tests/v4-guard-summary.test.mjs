import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { compact } from '../dist/compact.js';
import { judge, judgePair } from '../dist/regression/index.js';

const secret = 'private-token\n::error::[untrusted](https://invalid.example/file.txt)';
const baseline = 'a'.repeat(64);
const tip = 'b'.repeat(64);
const mid = 'c'.repeat(64);
const units = { memory: 'bytes', cpu: 'seconds', gpu: 'milliseconds', vram: 'bytes' };

function reading(before, after, unit) {
  const ratio = after / before;
  const triple = (v) => [v, v, v];
  return {
    unit,
    before,
    after,
    ratio,
    saving: 1 - ratio,
    low: 1 / (ratio + 0.02),
    high: 1 / (ratio - 0.02),
    noise: 0.01,
    samples: { base: triple(before), trial: triple(after), control: triple(before) },
  };
}

function compare(goal, before, after, seconds = 1, metric) {
  const timing = {
    ...reading(1, seconds, 'seconds'),
    goal,
    resources: before === undefined ? {} : { [goal]: reading(before, after, units[goal]) },
  };
  const pair = judgePair(timing, 0.08, goal, 0.05, metric);
  pair.reason = pair.resource.reason = secret;
  return { candidate: 'WORKTREE', ...pair };
}

function report(goal, first, ...others) {
  const { status, candidate } = first;
  const metric =
    status === 'regression' ? (first.resource?.status === 'regression' ? goal : 'speed') : undefined;
  return {
    schema: 1,
    action: others.length ? 'investigate' : 'guard',
    regression: {
      baseline,
      candidate,
      status,
      goal,
      growth: 0.05,
      slowdown: 0.08,
      metric,
      comparisons: [first, ...others],
      range: others.length ? { good: baseline, bad: candidate, commits: 2 } : undefined,
      workload: secret,
      summary: secret,
      files: [secret],
      subject: secret,
    },
  };
}

function render(view, expected = 0) {
  const result = spawnSync(process.execPath, ['scripts/qa/guard-summary.mjs'], {
    input: JSON.stringify(view),
    encoding: 'utf8',
    windowsHide: true,
    timeout: 10000,
  });
  assert.equal(result.status, expected, result.stderr);
  assert.doesNotMatch(
    result.stdout + result.stderr,
    /private-token|::error::|untrusted|invalid\.example|file\.txt/,
  );
  if (expected) assert.equal(result.stdout, '');
  return result.stdout;
}

test('guard Markdown renders the two limits and both verdicts from full and compact JSON', () => {
  for (const [goal, label, base, expected] of [
    ['memory', 'Peak memory', 64 * 2 ** 20, '64.0 MiB → 80.0 MiB'],
    ['cpu', 'CPU time', 0.8, '800.0 ms → 1.000 s'],
    ['gpu', 'GPU engine time', 8, '8.00 ms → 10.00 ms'],
    ['vram', 'Video memory', 2 ** 30, '1.00 GiB → 1.25 GiB'],
  ]) {
    const view = report(goal, compare(goal, base, base * 1.25, 0.9));
    const text = render(view);
    assert.equal(render(compact(view)), text);
    assert.ok(text.includes('maximum slowdown 8% · ' + label + ' maximum growth 5%'));
    assert.ok(
      text.includes(
        '| WORKTREE | regression | Elapsed time | pass | 1000.00 ms → 900.00 ms | -10% | -12% to -8% | 1% | 3 |',
      ),
    );
    assert.ok(
      text.includes(
        '| WORKTREE | regression | ' +
          label +
          ' | regression | ' +
          expected +
          ' | +25% | +23% to +27% | 1% | 3 |',
      ),
    );
  }
});

test('a passing resource check keeps both rows while speed alone keeps the original table', () => {
  const view = report('memory', compare('memory', 512, 512));
  assert.match(render(view), /WORKTREE \| pass \| Peak memory \| pass \| 512 B → 512 B/);
  const legacy = report(undefined, { candidate: 'WORKTREE', ...judge(reading(1, 1), 0.08) });
  delete legacy.regression.growth;
  const text = render(legacy);
  assert.equal(render(compact(legacy)), text);
  assert.match(text, /Candidate \| Verdict \| Median ms \| Change/);
  assert.ok(text.includes('| WORKTREE | pass | 1000.00 → 1000.00 | 0% | -2% to +2% | 1% | 3 |'));
  assert.doesNotMatch(text, /growth|Metric|Status/);
});

test('unusable elapsed readings preserve a measured resource regression', () => {
  const timing = { ...reading(1, 1), noise: null, resources: { cpu: reading(1, 1.5, 'seconds') } };
  const view = report('cpu', { candidate: 'WORKTREE', ...judgePair(timing, 0.08, 'cpu', 0.05) });
  const text = render(view);
  assert.equal(render(compact(view)), text);
  assert.match(text, /Elapsed time \| inconclusive \| Unavailable/);
  assert.match(text, /CPU time \| regression \| 1\.000 s → 1\.500 s \| \+50%/);
});

test('missing resource readings keep the elapsed verdict and never print a reason as a value', () => {
  for (const [seconds, overall, elapsed] of [
    [1, 'inconclusive', 'pass'],
    [2, 'regression', 'regression'],
  ]) {
    const view = report('gpu', compare('gpu', undefined, undefined, seconds));
    const text = render(view);
    assert.equal(render(compact(view)), text);
    assert.ok(text.includes('| WORKTREE | ' + overall + ' | Elapsed time | ' + elapsed + ' | 1000.00 ms'));
    assert.ok(text.includes('| GPU engine time | inconclusive | Unavailable | — | — | — | — |'));
  }
  const short = report('cpu', compare('cpu', 0.01, 0.02));
  assert.match(render(short), /CPU time \| inconclusive \| Unavailable/);
  const uncertain = report('memory', compare('memory', 100, 105));
  assert.match(render(uncertain), /Peak memory \| inconclusive \| 100 B → 105 B \| \+5% \| \+3% to \+7%/);
});

test('mismatches and skipped comparisons have no invented metric verdicts or values', () => {
  for (const [status, issue] of [
    ['mismatch'],
    ['inconclusive', 'dependencies'],
    ['inconclusive', 'baseline'],
  ]) {
    const view = report('vram', { candidate: 'WORKTREE', status, issue, reason: secret });
    const text = render(view);
    assert.equal(render(compact(view)), text);
    assert.match(text, /Video memory maximum growth 5%/);
    assert.ok(text.includes('| WORKTREE | ' + status + ' | — | — | — | — | — | — | — |'));
    assert.doesNotMatch(text, /→|Unavailable/);
    if (issue === 'dependencies') assert.match(text, /Timing skipped/);
    if (issue === 'baseline') assert.match(text, /baseline varied/);
  }
});

test('investigate Markdown distinguishes the followed metric from an unrelated midpoint regression', () => {
  for (const [metric, label] of [
    ['speed', 'elapsed time'],
    ['memory', 'Peak memory'],
  ]) {
    const byTime = metric === 'speed';
    const first = { ...compare('memory', 4096, byTime ? 4096 : 8192, 2), candidate: tip };
    const middle = {
      ...compare('memory', 4096, byTime ? 8192 : 4096, byTime ? 1 : 2, metric),
      candidate: mid,
    };
    const view = report('memory', first, middle);
    const text = render(view);
    assert.equal(render(compact(view)), text);
    assert.ok(text.includes('Tracking ' + label + ' across commits.'));
    assert.match(text, /Search incomplete/);
    assert.match(text, /cccccccccccc. \| pass \| (?:Peak memory|Elapsed time) \| regression/);
    assert.match(text, /4\.0 KiB/);
  }
});

test('guard Markdown rejects forged resource data without echoing any fields', () => {
  const base = compact(report('memory', compare('memory', 1024, 2048)));
  for (const patch of [
    { goal: secret },
    { goal: '__proto__' },
    { goal: ['memory'] },
    { goal: 'balanced' },
    { growth: secret },
    { growth: -1 },
    { growth: null },
    { growth: undefined },
    { metric: secret },
    { metric: 'cpu' },
    { metric: 'speed' },
  ]) {
    const view = structuredClone(base);
    Object.assign(view.regression, patch);
    render(view, 1);
  }
  for (const patch of [
    { goal: 'vram' },
    { unit: secret },
    { unit: 'seconds' },
    { status: secret },
    { status: 'mismatch' },
    { before: secret },
    { after: 0 },
    { noise: null },
    { change: secret },
    { low: 3, high: 2 },
    { runs: 4 },
    { runs: secret },
    { runs: undefined },
  ]) {
    const view = structuredClone(base);
    Object.assign(view.regression.comparisons[0].resource, patch);
    render(view, 1);
  }
  const forged = structuredClone(base);
  forged.regression.comparisons[0].elapsedStatus = secret;
  render(forged, 1);
  const contradictory = report('memory', compare('memory', 512, 512));
  contradictory.regression.comparisons[0].resource.status = 'inconclusive';
  render(contradictory, 1);
  const swapped = report('memory', compare('memory', 512, 1024, 2));
  swapped.regression.metric = 'speed';
  render(swapped, 1);
});
