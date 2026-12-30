import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { recheckTime, recheckLabel } from '../dist/calibration.js';
import { exactBootstrap, validate, median } from '../scripts/qa/feats/validate.mjs';
import { renderPage } from '../scripts/qa/feats/render.mjs';

const study = JSON.parse(readFileSync(new URL('../docs/benchmarks/v4-real.json', import.meta.url)));
const normalized = (text) => text.replaceAll('\r\n', '\n');
const samples = (base, trial, control = base) => ({
  samples: { base, control, trial },
  minGain: 0.03,
  goal: 'speed',
  noise: 0.005,
  low: 1.55,
});
function direct(a, b) {
  // Enumerate the resampled sequences themselves for small tests. No rank formula.
  const draws = (seq) => {
    let rows = [[]];
    for (let i = 0; i < seq.length; i++) rows = rows.flatMap((row) => seq.map((x) => [...row, x]));
    return rows.map(median);
  };
  const ys = draws(b);
  const ratios = draws(a)
    .flatMap((x) => ys.map((y) => x / y))
    .sort((x, y) => x - y);
  return {
    low: ratios[Math.ceil(ratios.length / 40) - 1],
    high: ratios[Math.ceil((ratios.length * 39) / 40) - 1],
  };
}

test('analytical recount matches exhaustive resampling of odd and even groups including ties', () => {
  for (const [a, b, c] of [
    [
      [1, 1, 7],
      [0.5, 2, 3],
      [2, 2, 9],
    ],
    [
      [2, 9, 10, 12],
      [4, 6, 6, 11],
      [10, 2, 4, 8],
    ],
    [
      [3, 3, 3, 3],
      [1, 1, 1, 1],
      [3, 3, 3, 3],
    ],
  ]) {
    const checked = recheckTime(samples(a, b, c));
    const { low, high } = direct(a, b);
    assert.deepEqual([checked.low, checked.high], [low, high]);
    const control = direct(a, c);
    assert.equal(checked.noise, Math.max(0.005, Math.abs(1 - control.low), Math.abs(1 - control.high)));
    if (a.length % 2) assert.equal(exactBootstrap(a, b).low, low);
  }
});

test('resource checks independently recount time, savings, control noise and the slowdown boundary', () => {
  const four = (n) => Array(4).fill(n);
  for (const goal of ['cpu', 'memory', 'vram']) {
    const reading = samples(four(30), four(22));
    const t = {
      ...samples(four(100), four(105)),
      low: 100 / 105,
      goal,
      maxSlowdown: 0.05,
      resources: { [goal]: reading },
    };
    const before = structuredClone(t);
    const r = recheckTime(t);
    assert.ok(r.agrees && r.passesTimeThreshold && r.resource.passesThreshold);
    assert.equal(r.resource.low, 30 / 22);
    assert.equal(r.resource.metric, goal);
    assert.match(recheckLabel(r), /time and resource checks agree/);
    assert.deepEqual(t, before);
    const slower = recheckTime({ ...t, samples: samples(four(100), four(106)).samples });
    assert.ok(!slower.agrees && !slower.passesTimeThreshold && slower.resource.agrees);
    reading.samples.control = four(15);
    const noisy = recheckTime(t);
    assert.equal(noisy.resource.noise, 1);
    assert.ok(!noisy.agrees && !noisy.resource.passesThreshold && noisy.passesTimeThreshold);
    assert.match(recheckLabel(noisy), /disagree/);
    reading.samples.control.pop();
    assert.equal(recheckTime(t), undefined);
  }
});

test('GPU intervals include both sampling windows and require the original sensor metadata', () => {
  const t = samples([100, 100, 100], [100, 100, 100]);
  const gpu = samples([100, 100, 100], [80, 80, 80]);
  Object.assign(t, { low: 1, goal: 'gpu', maxSlowdown: 0, resources: { gpu } });
  for (const windowMs of [undefined, 0, -1, NaN, Infinity]) {
    gpu.windowMs = windowMs;
    assert.equal(recheckTime(t), undefined);
  }
  gpu.windowMs = 15;
  gpu.low = 1.25 / (1 + 30 / 80);
  const r = recheckTime(t);
  assert.equal(r.resource.low, gpu.low);
  assert.equal(r.resource.high, 1.25 * (1 + 30 / 100));
  assert.ok(r.agrees && !r.resource.passesThreshold);
  assert.match(recheckLabel(r), /GPU engine time/);
});

test('the additional time check warns on disagreement, stays descriptive and skips unsupported inputs', () => {
  const t = samples([1, 1, 9], [1, 1, 5]);
  const before = structuredClone(t);
  const r = recheckTime(t);
  assert.equal(r.agrees, false);
  assert.equal(r.passesTimeThreshold, false);
  assert.match(recheckLabel(r), /disagree/);
  assert.deepEqual(t, before);
  for (const n of [3, 4, 6, 10, 11, 20, 21, 22, 50, 99, 100]) {
    const a = Array.from({ length: n }, (_, i) => 200 + i);
    const out = recheckTime(
      samples(
        a,
        a.map((x) => x / 2),
      ),
    );
    assert.ok(out.agrees && out.passesTimeThreshold);
  }
  for (const value of [
    samples([1, 2], [1, 2]),
    samples([0, 2, 3], [2, 3, 4]),
    samples([2, 3, 3], [3, 3]),
    samples(Array(101).fill(2), Array(101).fill(1)),
    { ...t, goal: 'memory' },
  ])
    assert.equal(recheckTime(value), undefined);
});

test('independent evidence recount agrees on the three presented commands and the initial built-in edit', () => {
  const exact = validate(study);
  for (const [key, t] of Object.entries({
    vscode: study.vscode.measured,
    networkx: study.networkx.measured,
    pygments: study.pygments.measured,
    zod: study.zod.measured,
    automatic: study.vscode.automatic,
  })) {
    const r = recheckTime(t);
    assert.equal(r.method, 'exact-median-bootstrap');
    assert.ok(r.agrees && r.passesTimeThreshold);
    for (const k of ['low', 'high', 'noise']) assert.equal(exact[key][k], r[k]);
  }
});

test('the independent gate rejects inconsistent claims and local data', () => {
  const mutations = [
    (d) => d.networkx.measured.samples.base.pop(),
    (d) => d.vscode.measured.samples.trial.fill(999),
    (d) => (d.vscode.measured.low = 1),
    (d) => d.vscode.measured.samples.control.fill(10),
    (d) => d.vscode.calls--,
    (d) => d.pygments.cases.pop(),
    (d) => d.zod.tests.passed--,
    (d) => d.zod.differential.parses--,
    (d) => (d.zod.measured.edit = 'custom'),
    (d) => d.zod.replay.caught--,
    (d) => d.vscode.differential.misses++,
    (d) => d.debug.results[0].meanGrowthBytes--,
    (d) => d.networkx.tests[1]--,
    (d) => d.monaco.gzip.transferBytes--,
    (d) => d.monaco.mixed.storedBytes--,
    (d) => d.scanner.projects[4].quick['v4-cold'].pop(),
    (d) => d.scanner.projects[9].full.v3.fill(1),
    (d) => (d.blender.directGpu.scope = 'complete'),
    (d) => (d.environment.other = 'file:///Users/example/project'),
    (d) => (d.environment.cpu = '<script>untrusted</script>'),
  ];
  for (const mutate of mutations) {
    const data = structuredClone(study);
    mutate(data);
    assert.throws(() => validate(data));
  }
});

test('the offline scanner explorer includes all 216 raw durations in the archived order', () => {
  const raw = JSON.parse(readFileSync(new URL('../docs/benchmarks/v4-windows-x64.json', import.meta.url)));
  assert.deepEqual(study.scanner.builds, raw.meta.builds);
  let total = 0;
  for (const r of raw.results) {
    const entry = study.scanner.projects.find((p) => p.id === r.id);
    assert.equal(entry.commit, r.hash);
    for (const sample of r.samples) {
      assert.equal(entry[sample.version][sample.kind][sample.round - 1], sample.ms);
      total++;
    }
  }
  assert.equal(total, 216);
});

test('the offline page exactly matches the data and its script is covered by its CSP', () => {
  const html = normalized(
    readFileSync(new URL('../docs/benchmarks/v4-real.html', import.meta.url), 'utf8'),
  );
  assert.ok(html === renderPage(study), 'Rebuild the page with node scripts/qa/feats/render.mjs');
  const js = html.match(/<script>([\s\S]+?)<\/script>/)[1];
  const hash = createHash('sha256').update(js).digest('base64');
  assert.ok(html.includes("script-src 'sha256-" + hash + "'"));
  assert.ok(html.includes("connect-src 'none'"));
  assert.doesNotMatch(html, /<script[^>]+src=|\b(fetch|sendBeacon|XMLHttpRequest)\s*\(/i);
  assert.deepEqual(JSON.parse(html.match(/id="evidence">(.+?)<\/script>/)[1]).data, study);
});
