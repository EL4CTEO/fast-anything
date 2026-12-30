import assert from 'node:assert/strict';
import { test } from 'node:test';
import { scaleReport, scaleSummary } from '../dist/scale.js';

const sizes = [2000, 4000, 8000, 16000];
const argv = ['node', 'bench.js', '{n}'];

test('a function with no self samples has its share of the profiled run', () => {
  const runs = sizes.map((n) => {
    const charged = 2e-9 * n * n;
    const seconds = 0.0001 * n;
    return {
      seconds,
      profileSeconds: 2 * seconds,
      interval: 0.0005,
      hot: [{ symbol: { file: 'bench.js', name: 'pairs', line: 1 }, self: 0, share: 0, charged }],
    };
  });
  const result = scaleReport(sizes, argv, runs);
  const [pairs] = result.functions;
  assert.equal(pairs.headline, 'faster');
  assert.deepEqual(pairs.seconds, [0.008, 0.032, 0.128, 0.512]);
  assert.deepEqual(pairs.share, [0.02, 0.04, 0.08, 0.16]);
  assert.ok(pairs.projected.low > 0.16);
  assert.doesNotMatch(result.warnings.join('\n'), /every size less than 10%/);
});

function scans() {
  return sizes.map((n) => {
    const self = 2e-9 * n * n;
    const seconds = 0.0001 * n;
    return {
      seconds,
      interval: 0.0005,
      hot: [{ symbol: { file: 'bench.js', name: 'pairs', line: 1 }, self, share: self / seconds }],
    };
  });
}

test('a different result under profiling leaves only the clean scale measurement', () => {
  const runs = scans();
  const clean = scaleReport(sizes, argv, runs);
  assert.equal(clean.functions[0].headline, 'faster');
  runs[1].stdoutChecks = { profile: false };
  runs[3].stdoutChecks = { profile: false };
  const report = scaleReport(sizes, argv, runs);
  assert.deepEqual(report.program, clean.program);
  assert.deepEqual(report.functions, []);
  assert.deepEqual(report.unfitted, []);
  assert.match(report.warnings.join('\n'), /output changed during profiling at n = 4000 and 16000/i);
  assert.doesNotMatch(report.warnings.join('\n'), /profiler.*missing/);
});

test('a changing baseline blocks attribution even when a profile matched one run', () => {
  const runs = scans();
  runs[2].stdoutChecks = { baseline: false, profile: true };
  runs[1].stdoutChecks = { profile: false };
  const both = scaleReport(sizes, argv, runs);
  assert.deepEqual(both.functions, []);
  assert.match(both.warnings.join('\n'), /between baseline runs at n = 8000/);
  assert.match(both.warnings.join('\n'), /during profiling at n = 4000/);
  runs[1].stdoutChecks = { profile: true };
  const baseline = scaleReport(sizes, argv, runs);
  assert.deepEqual(baseline.functions, []);
  assert.equal(baseline.program.label, 'unclear');
  assert.deepEqual(baseline.program.seconds, [0.2, 0.4, 0.8, 1.6]);
  assert.match(baseline.warnings.join('\n'), /between baseline runs at n = 8000/);
  // The separate call count is not used by the growth fit.
  runs[2].stdoutChecks = { baseline: true, profile: true, census: false };
  assert.equal(scaleReport(sizes, argv, runs).functions[0].headline, 'faster');
});

test('an unstable repeat is excluded from the pooled profile, including when it wins on time', () => {
  const runs = scans().map((s) => ({ ...s, profileSeconds: s.seconds }));
  const changed = { ...runs[0], seconds: 0.21, hot: [], stdoutChecks: { baseline: false } };
  const reference = scaleReport(sizes, argv, runs);
  const fit = () => scaleReport(sizes, argv, runs, [{ size: sizes[0], scan: changed }]);
  assert.deepEqual(fit().functions, reference.functions);
  changed.seconds = 0.19;
  assert.deepEqual(fit().functions, []);
  assert.match(fit().warnings.join('\n'), /between baseline runs at n = 2000/);
});

test('scale checks the selected repeat and keeps output warnings when the clean run is flat', () => {
  const runs = scans();
  const changed = { ...runs[0], seconds: 0.19, stdoutChecks: { profile: false } };
  const selected = scaleReport(sizes, argv, runs, [{ size: sizes[0], scan: changed }]);
  assert.deepEqual(selected.functions, []);
  assert.equal(selected.program.seconds[0], 0.19);
  assert.match(selected.warnings.join('\n'), /output changed during profiling at n = 2000/i);
  changed.seconds = 0.21;
  const skipped = scaleReport(sizes, argv, runs, [{ size: sizes[0], scan: changed }]);
  assert.equal(skipped.functions[0].headline, 'faster');
  const flat = scaleReport(
    sizes,
    argv,
    [changed, ...runs.slice(1)].map((s) => ({ ...s, seconds: 0.2 })),
  );
  assert.equal(flat.program.rises, false);
  assert.match(flat.warnings.join('\n'), /output changed during profiling at n = 2000/i);
  assert.match(flat.warnings.join('\n'), /within the variation/);
});

const scan = (n, time, ratio = 2) => {
  const seconds = 0.0001 * n;
  const profileSeconds = ratio * seconds;
  const item = (name, self) => ({
    symbol: { file: 'bench.js', name, line: 1 },
    self,
    share: self / profileSeconds,
  });
  return {
    seconds,
    profileSeconds,
    stdoutChecks: { profile: true },
    interval: 0.0006,
    hot: [item('linear', n * 0.00008), item('pairs', time * 0.75), item('pairs', time * 0.25)],
  };
};
const measured = (small, large) => [
  scan(2000, small),
  scan(4000, 0.02),
  scan(8000, 0.08),
  scan(16000, large),
];
const repeated = (small, large) => [
  { size: 2000, scan: scan(2000, small, 3) },
  { size: 16000, scan: scan(16000, large, 3) },
];
const pairs = (runs, again) =>
  scaleReport(sizes, argv, runs, again).functions.find((f) => f.id === 'bench.js::pairs');

test('function estimates use both endpoint profiles regardless of the faster clean run', () => {
  const runs = measured(0.003, 0.255);
  const again = repeated(0.007, 0.385);
  const combined = pairs(runs, again);
  assert.deepEqual(combined.seconds, [0.005, 0.02, 0.08, 0.32]);
  assert.deepEqual(combined.share, [0.01, 0.025, 0.05, 0.08]);
  assert.equal(combined.exponent, 2);
  assert.equal(combined.label, 'quadratic');
  assert.equal(combined.headline, 'faster');
  for (const { scan } of again) scan.seconds *= 0.99;
  const flipped = scaleReport(sizes, argv, runs, again);
  assert.equal(flipped.program.seconds[0], 0.198);
  const other = pairs(runs, again);
  assert.deepEqual(other.seconds, combined.seconds);
  assert.deepEqual(other.share, combined.share);
  assert.equal(other.low, combined.low);
  assert.equal(other.high, combined.high);
});

test('repeats keep single-profile precision and disagreement widens the range', () => {
  const runs = measured(0.005, 0.32);
  const single = pairs(runs);
  const steady = pairs(runs, repeated(0.005, 0.32));
  const split = pairs(measured(0.001, 0.08), repeated(0.009, 0.56));
  assert.deepEqual(split.seconds, steady.seconds);
  assert.equal(steady.high, single.high);
  assert.equal(steady.low, single.low);
  assert.ok(split.high > single.high && split.low < single.low);
  assert.equal(split.label, 'unclear');
  assert.equal(split.headline, undefined);
  const coarse = repeated(0.005, 0.32);
  for (const { scan } of coarse) scan.interval *= 2;
  assert.ok(pairs(runs, coarse).high > single.high);
});

test('a function missing from one substantial repeat has no label or projection', () => {
  const runs = measured(0.005, 0.32);
  const again = repeated(0.005, 0.32);
  again[1].scan.hot = again[1].scan.hot.slice(0, 1);
  const absent = pairs(runs, again);
  assert.equal(absent.label, 'unclear');
  assert.equal(absent.headline, undefined);
  assert.equal(absent.projected, undefined);
  assert.match(scaleReport(sizes, argv, runs, again).warnings.join('\n'), /in one run at n = 16000/);
  // Even a measured repeat with no project frames is evidence against the old leader.
  again[1].scan.hot = [];
  assert.equal(pairs(runs, again).headline, undefined);
  assert.ok(scaleReport(sizes, argv, runs, again).functions.every((f) => !f.headline));
});

test('a missing repeat uses the observed profile spacing to count the other run’s samples', () => {
  // At n = 2000, 10 ms in one profile is 20 samples. The other profile
  // sampled more slowly and missed the function entirely.
  const runs = measured(0.01, 0.32);
  runs[0].interval = 0.0005;
  const again = repeated(0, 0.32);
  again[0].scan.interval = 0.002;
  again[0].scan.hot = again[0].scan.hot.slice(0, 1);
  for (const seconds of [0.19, 0.21]) {
    again[0].scan.seconds = seconds;
    const result = pairs(runs, again);
    assert.deepEqual(result.seconds, [0.005, 0.02, 0.08, 0.32]);
    assert.equal(result.label, 'unclear');
    assert.equal(result.headline, undefined);
    assert.equal(result.projected, undefined);
    const warnings = scaleReport(sizes, argv, runs, again).warnings.join('\n');
    assert.match(warnings, /in one run at n = 2000/);
    assert.doesNotMatch(warnings, /too few profiler samples/);
  }
});

test('a missing, inconsistent or uncalibrated profile adds no precision', () => {
  const runs = measured(0.005, 0.32);
  const single = pairs(runs);
  for (const unusable of [
    { stdoutChecks: { profile: false } },
    { interval: 0 },
    { profileSeconds: 0 },
    { hot: [], interval: 0 },
  ]) {
    const again = repeated(0.009, 0.56);
    for (const { scan } of again) Object.assign(scan, unusable);
    assert.deepEqual(pairs(runs, again), single);
  }
});

test('overlapping growth ranges cannot justify a projection through rounding', () => {
  // The actual function low is 1.75864 and the whole run high is 1.75884.
  // Both print as 1.759. Rounding just the function used to reverse their order.
  const runs = scans().map((s, i) => {
    const seconds = 0.2 * 2 ** (i * 1.6298);
    const self = 0.005 * 4 ** i;
    return { ...s, seconds, hot: [{ ...s.hot[0], self, share: self / seconds }] };
  });
  const result = scaleReport(sizes, argv, runs);
  const [pairs] = result.functions;
  assert.equal(pairs.low, 1.759);
  assert.equal(result.program.high, pairs.low);
  assert.equal(pairs.headline, 'carries');
  assert.equal(pairs.projected, undefined);
});

test('a whole-run-only summary gives the measured range with or without a reliable label', () => {
  const summary = (label, exponent, low, high) =>
    scaleSummary({ sizes, functions: [], program: { rises: true, exponent, low, high, label } });
  assert.equal(
    summary('linear', 1, 0.87, 1.13),
    'The whole run is linear, about n^1.00 (0.87–1.13). No function could be fitted.',
  );
  // A real shell scan rose with size but its times varied too much for a label.
  assert.equal(
    summary('unclear', 0.44, -0.2, 1.07),
    'The whole run is estimated to grow about n^0.44 (-0.20–1.07), with too much uncertainty for a label. No function could be fitted.',
  );
});
