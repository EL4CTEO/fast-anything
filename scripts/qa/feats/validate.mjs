// Independent checks on the public data. No production imports, file I/O or use
// of the application RNG. Study summaries use the original worker intervals.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

export const median = (values) => {
  assert.ok(values.length);
  const a = values.toSorted((x, y) => x - y);
  return (a[(a.length - 1) >> 1] + a[a.length >> 1]) / 2;
};
const hash = (x) => assert.match(x, /^[\da-f]{64}$/);
const commit = (x) => assert.match(x, /^[\da-f]{40}$/);
const equal = (a, b) =>
  assert.ok(Number.isFinite(a) && Number.isFinite(b) && Math.abs(a - b) < 1e-8, 'Recount differs');
const mean = (values) => values.reduce((s, n) => s + n, 0) / values.length;

// For odd n, the bootstrapped median is one of the recorded values. Its CDF
// at rank k is P(Binomial(n, k/n) >= (n+1)/2). Use integer counts for all
// n^n ordered resamples and cross the two masses to obtain ratio percentiles.
// Equal readings can occupy multiple ranks. Their probabilities add up.
function masses(sample) {
  const n = sample.length;
  assert.ok(n >= 1 && n <= 31 && n % 2 === 1 && sample.every((x) => Number.isFinite(x) && x > 0));
  let previous = 0n;
  return sample
    .toSorted((a, b) => a - b)
    .map((value, index) => {
      const k = BigInt(index + 1);
      let cumulative = 0n,
        choose = 1n;
      for (let i = 0; i <= n; i++) {
        if (i > n / 2) cumulative += choose * k ** BigInt(i) * (BigInt(n) - k) ** BigInt(n - i);
        choose = (choose * BigInt(n - i)) / BigInt(i + 1);
      }
      const weight = cumulative - previous;
      previous = cumulative;
      return { value, weight };
    });
}
export function exactBootstrap(base, trial) {
  const a = masses(base),
    b = masses(trial);
  const distribution = a
    .flatMap((x) => b.map((y) => ({ value: x.value / y.value, weight: x.weight * y.weight })))
    .sort((x, y) => x.value - y.value);
  const total = BigInt(a.length) ** BigInt(a.length) * BigInt(b.length) ** BigInt(b.length);
  assert.equal(
    distribution.reduce((s, x) => s + x.weight, 0n),
    total,
  );
  const quantile = (q) => {
    let acc = 0n;
    for (const entry of distribution) {
      acc += entry.weight;
      if (acc * 40n >= q * total) return entry.value;
    }
    throw Error('Incomplete probability mass');
  };
  return { low: quantile(1n), high: quantile(39n), resamples: total.toString() };
}

function series(s, bytes = false) {
  assert.deepEqual(Object.keys(s).sort(), ['base', 'control', 'trial']);
  for (const a of Object.values(s)) {
    assert.equal(a.length, 11);
    assert.ok(a.every((x) => Number.isFinite(x) && x > 0 && (!bytes || Number.isSafeInteger(x))));
  }
}
function timing(t) {
  assert.equal(t.status, 'keep');
  assert.equal(t.stdout, 'exact');
  assert.equal(t.minGain, 0.03);
  assert.ok(Number.isFinite(Date.parse(t.verifiedAt)));
  for (const h of [t.sourceSha256, t.candidateSha256, t.patchSha256]) hash(h);
  assert.notEqual(t.sourceSha256, t.candidateSha256);
  for (const row of [t, t.cpu, t.memory]) {
    series(row.samples, row === t.memory);
    assert.equal(row.before, median(row.samples.base));
    assert.equal(row.after, median(row.samples.trial));
    assert.ok(0 < row.low && row.low <= row.before / row.after && row.before / row.after <= row.high);
    assert.ok(row.noise >= 0.005 && Number.isFinite(row.noise));
    // The control comparison must be plausible even without the worker RNG.
    // Its reported noise covers the observed ratio of control medians.
    const observed = Math.abs(1 - row.before / median(row.samples.control));
    assert.ok(observed <= row.noise + 1e-10, 'Control readings disagree with the reported noise.');
  }
  assert.equal(t.memory.unit, 'bytes');
  assert.equal(t.cpu.unit, 'seconds');
  for (const k of ['read', 'write']) series(t.io[k], true);
  assert.equal(t.speedup, t.before / t.after);
  assert.ok(t.low > Math.max(1 + t.noise, 1 / (1 - t.minGain)));
  const ratio = exactBootstrap(t.samples.base, t.samples.trial);
  const control = exactBootstrap(t.samples.base, t.samples.control);
  const noise = Math.max(0.005, Math.abs(1 - control.low), Math.abs(1 - control.high));
  assert.ok(ratio.low > Math.max(1 + noise, 1 / (1 - t.minGain)), 'Exact ratio check failed');
  assert.ok(t.memory.after / t.memory.before <= 1.1);
  return { ...ratio, noise };
}

function memorySeries(row, bytes) {
  series(row.samples, bytes);
  const { base, trial, control } = row.samples;
  assert.equal(row.before, median(base));
  assert.equal(row.after, median(trial));
  assert.ok(row.low > 0 && row.low <= row.before / row.after && row.before / row.after <= row.high);
  assert.ok(Number.isFinite(row.noise) && row.noise >= 0.005);
  assert.ok(Math.abs(1 - row.before / median(control)) <= row.noise + 1e-10);
  if (bytes) {
    assert.equal(row.unit, 'bytes');
    equal(row.saving, 1 - row.after / row.before);
  } else equal(row.speedup, row.before / row.after);
  const ratio = exactBootstrap(base, trial),
    repeat = exactBootstrap(base, control);
  const noise = Math.max(0.005, Math.abs(1 - repeat.low), Math.abs(1 - repeat.high));
  return { ...ratio, noise };
}

// Independently check the memory verdict, the elapsed-time guard and the
// optional working-set diagnostic. Only job commitment selects a Windows winner.
export function validateMemoryRun(record) {
  assert.doesNotMatch(
    JSON.stringify(record),
    /\b[a-z]:[\\/]|\/Users\/|\/home\/|AppData|file:|localhost|127\.0\.0\.1|api[_-]?key|password|sessionId|stdoutText|workspace|<script/i,
  );
  const run = record.measured ?? record;
  const time = run.elapsed ?? run;
  assert.equal(run.status, 'keep');
  assert.equal(run.goal, 'memory');
  assert.equal(run.minGain, 0.03);
  assert.equal(run.maxSlowdown, 0.05);
  assert.ok(Number.isFinite(Date.parse(run.verifiedAt)));
  commit(record.commit);
  for (const digest of [record.workerSha256, run.candidateSha256, run.patchSha256]) hash(digest);
  const elapsed = memorySeries(time, false);
  const memory = memorySeries(run.memory, true);
  for (const row of [time, elapsed]) {
    assert.ok(1 / row.low <= 1 + run.maxSlowdown);
    assert.ok(row.noise <= run.maxSlowdown || row.low > 1 + row.noise);
  }
  for (const row of [run.memory, memory])
    assert.ok(row.low > Math.max(1 + row.noise, 1 / (1 - run.minGain)));
  if (run.resident) {
    assert.equal(run.resident.scope, 'direct-process-peak-working-set');
    const resident = memorySeries(run.resident, true);
    assert.ok(resident.low > 1 + resident.noise, 'Insufficient evidence for a peak RAM reduction.');
  }
  if (record.measured) {
    assert.equal(run.edit, 'custom');
    assert.equal(run.stdout, 'exact');
    assert.equal(run.filesCompared, 1);
    assert.equal(record.inputs[0].bytes, 9039738);
    assert.equal(record.inputs[0].edges, 198110);
    assert.equal(
      record.inputs[0].sha256,
      '8237c3d536667975fde848b112a94bfabeaae0d038466813e0869b08e4259f35',
    );
    assert.equal(record.differential.documents, 3110);
    assert.deepEqual(
      record.tests.map((t) => [t.passed, t.skipped]),
      [
        [64, 1],
        [64, 1],
      ],
    );
    for (const group of [record.peaks.normal, record.peaks.withoutSite]) {
      const read = (key) => {
        const samples = group[key].map((p) => p.peakWorkingSet);
        assert.equal(samples.length, 3);
        assert.ok(samples.every((n) => Number.isSafeInteger(n) && n > 0));
        return median(samples);
      };
      assert.ok(read('base') > read('trial'));
    }
  } else {
    assert.equal(run.edit, 'builtin');
    assert.equal(run.rule, 'split-count');
    assert.equal(run.checks.stdout, 'exact');
    assert.equal(run.checks.projectTest, true);
    assert.equal(run.checks.exactMemoryRecheckAgrees, true);
    const replay = run.checks.replay;
    assert.deepEqual(
      [replay.recorded, replay.generated, replay.skipped, replay.caught, replay.mutants],
      [22, 64, 0, 3, 3],
    );
    assert.equal(
      run.concatenatedSha256,
      '8d325a0e653d8b67fcdc1e2e96adeb976c6fc6568cb4646a76434db6bde9c806',
    );
    assert.equal(
      run.inputs.reduce((n, x) => n + x.lines, 0),
      300254,
    );
  }
  return { elapsed, memory };
}

export function validateMemoryStudies() {
  const read = (path) => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'));
  const network = read('./ram/evidence.json');
  const graphRepeat = read('./ram/replication.json');
  const pilot = read('./count-lines/result.json');
  const repeat = read('./count-lines/replication.json');
  const auto = read('./count-lines/automatic.json');
  for (const data of [network, graphRepeat, pilot, repeat, auto]) validateMemoryRun(data);
  assert.equal(network.workerSha256, repeat.workerSha256);
  assert.equal(graphRepeat.workerSha256, auto.workerSha256);
  assert.equal(graphRepeat.commit, network.commit);
  assert.equal(graphRepeat.workloadSha256, network.workloadSha256);
  assert.deepEqual(graphRepeat.inputs, network.inputs);
  assert.deepEqual(graphRepeat.differential, network.differential);
  for (const field of ['sourceSha256', 'candidateSha256', 'patchSha256'])
    assert.equal(graphRepeat.measured[field], network.measured[field]);
  const direct = graphRepeat.measured.resident;
  assert.ok(direct);
  const peaks = graphRepeat.peaks.normal;
  for (const [phase, reported] of [
    ['base', direct.before],
    ['trial', direct.after],
  ]) {
    const observed = median(peaks[phase].map((row) => row.peakWorkingSet));
    assert.ok(Math.abs(1 - observed / reported) < 0.01, 'Independent RAM readings disagree.');
  }
  for (const study of [pilot, repeat]) {
    assert.equal(study.patchSha256, auto.patchSha256);
    assert.equal(study.candidateSha256, auto.candidateSha256);
    assert.equal(study.commit, auto.commit);
  }
  assert.deepEqual(auto.args, [
    'go',
    '--native',
    '--goal',
    'memory',
    '--limit',
    '1',
    '--runs',
    '11',
    '--json',
  ]);
  assert.ok(auto.resident);
}

export function validate(data) {
  const text = JSON.stringify(data);
  assert.doesNotMatch(
    text,
    /\\{2}|[a-z]:[\\/]|\/Users\/|\/home\/|AppData|OneDrive|file:|localhost|127\.0\.0\.1|api[_-]?key|password|sessionId|stdoutText|workspace|<script/i,
  );
  assert.equal(data.schema, 1);
  assert.equal(data.version, '4.0.0-alpha.1');
  const { vscode: v, networkx: n, pygments: p, monaco: m, debug: d, blender: b } = data;
  const { projects, scans, named, planned, builds } = data.scanner;
  assert.deepEqual([scans, named, planned], [216, 216, 216]);
  assert.deepEqual(
    projects.map((p) => p.id),
    [
      'zod',
      'date-fns',
      'immer',
      'marked',
      'vue',
      'tailwind',
      'lodash',
      'moment',
      'networkx',
      'pygments',
      'click',
      'vscode',
    ],
  );
  for (const key of ['v3', 'v4']) {
    hash(builds[key].coordinator);
    hash(builds[key].worker);
  }
  for (const [mode, kind, target] of [
    ['full', 'v4-cold', 12.0],
    ['full', 'v4-warm', 13.2],
    ['quick', 'v4-cold', 13.8],
    ['quick', 'v4-warm', 13.1],
  ]) {
    const saved = projects.map((p) => {
      commit(p.commit);
      for (const row of [p[mode].v3, p[mode][kind]]) {
        assert.equal(row.length, 3);
        assert.ok(row.every((n) => Number.isSafeInteger(n) && n > 0));
      }
      return 100 * (1 - median(p[mode][kind]) / median(p[mode].v3));
    });
    assert.ok(saved.every((n) => n > 0));
    assert.equal(Number(median(saved).toFixed(1)), target);
  }
  for (const study of [v, n, p]) {
    commit(study.commit);
    assert.equal(study.measured.edit, 'custom');
    assert.equal(study.measured.scope, 'workload');
  }
  const exact = {
    vscode: timing(v.measured),
    networkx: timing(n.measured),
    pygments: timing(p.measured),
    zod: timing(data.zod.measured),
    automatic: timing(v.automatic),
  };
  const z = data.zod;
  assert.equal(z.commit, '3b946107b6c94b2ac8ff9fb451160c34dc4dd794');
  assert.equal(z.commit, projects.find((row) => row.id === 'zod').commit);
  assert.equal(z.measured.edit, 'builtin');
  assert.equal(z.measured.scope, 'replay');
  assert.equal(z.measured.sourceFile, 'packages/zod/src/v4/core/util.ts');
  assert.equal(z.driverSha256, '7e55fcaab221f424b6e41b66f2bfc5c9eac8fd2cc769116991054e3602606762');
  assert.equal(z.sha256, '8a9c022baad3d099fec91b093f2dde3b95c32ad84e7696254333faa0fdb9ae05');
  assert.deepEqual(z.replay, { recorded: 28, generated: 8, caught: 3, mutants: 3 });
  assert.equal(z.tests.files, 67);
  assert.equal(z.tests.tests, 766);
  assert.equal(z.tests.passed, z.tests.tests);
  assert.equal(z.tests.skipped, 0);
  assert.equal(z.tests.failed, 0);
  hash(z.tests.testNamesSha256);
  assert.equal(z.types.files, 11);
  hash(z.types.sha256);
  assert.equal(z.differential.cases, 4100);
  assert.equal(z.differential.parses, 49184);
  assert.equal(z.differential.sha256, '5d468f87720d119f9a27ea33835abe26c2bcc11518c91bd924fbf73c48578f50');
  assert.equal(v.automatic.edit, 'builtin');
  assert.equal(v.automatic.sourceSha256, v.measured.sourceSha256);
  assert.equal(v.calls, v.paths * v.queries);
  assert.equal(v.calls, 1536052);
  assert.equal(v.matches, 390421);
  assert.equal(v.sha256, '72232b4616d55fa07bda385258b122c2ea66b5ab19a97adb689094a96c44d522');
  assert.deepEqual(v.tests, { pass: 41, fail: 0, skipped: 1 });
  assert.equal(v.differential.calls, v.differential.misses + v.differential.hits);
  assert.equal(v.differential.calls, 271335);
  assert.deepEqual(v.differential.sourceSha256, [v.measured.sourceSha256, v.measured.candidateSha256]);
  hash(v.differential.sha256);
  hash(v.inputsSha256);
  assert.equal(n.graphs, 33986);
  assert.deepEqual(n.tests, [63, 63]);
  assert.equal(n.measured.filesCompared, 1);
  assert.deepEqual(
    n.cases.map((c) => [c.nodes, c.links]),
    [
      [18772, 198110],
      [5242, 14496],
    ],
  );
  assert.equal(n.cases[0].sha256, 'eacf82f0a01c4503921c71cc615b3808f3820c2fbf02318653b21f77645f3112');
  assert.deepEqual(p.tests, [237, 237]);
  assert.equal(p.cases.length, 11);
  assert.equal(p.cases[0].sha256, '90d8d51b5df6c2789d5bc16083e9a34011ded560f09d96d9ef24eafd9fafcd79');
  assert.equal(
    p.cases.reduce((s, c) => s + c.outputBytes, 0),
    17296245,
  );
  for (const c of [...p.cases, ...n.cases]) {
    hash(c.inputSha256);
    hash(c.sha256);
  }
  assert.equal(m.files, 141);
  assert.equal(m.originalBytes, 17859445);
  for (const codec of ['gzip', 'brotli']) {
    const method = m[codec];
    assert.equal(method.codec, codec);
    assert.equal(method.verified + method.unchanged, m.files);
    assert.equal(method.verified, 128);
    hash(method.manifestSha256);
    assert.ok(
      method.storedBytes > m.originalBytes && method.storedBytes <= m.originalBytes + method.transferBytes,
    );
  }
  assert.equal(m.gzip.transferBytes, 4085738);
  assert.equal(m.brotli.transferBytes, 3611174);
  assert.equal(m.mixed.transferBytes, 3603075);
  assert.equal(m.mixed.storedBytes, 21417752);
  assert.equal(m.mixed.verified, 127);
  assert.equal(m.mixed.unchanged + m.mixed.verified, m.files);
  assert.equal(m.mixed.codec, 'brotli');
  hash(m.mixed.manifestSha256);
  assert.equal(d.callsPerBatch * d.measuredBatches, 5000);
  assert.deepEqual(
    d.results.map((r) => [r.mode, r.variant]),
    [
      ['function', '4.2.0'],
      ['function', '4.3.0'],
      ['function', 'parent'],
      ['function', 'fix'],
      ['service', '4.2.0'],
      ['service', '4.3.0'],
    ],
  );
  for (const r of d.results) {
    commit(r.commit);
    assert.equal(r.upstreamTestsPassed, 14);
    assert.equal(r.samples.length, 4);
    assert.equal(r.verdict, ['parent', '4.2.0'].includes(r.variant) ? 'growth' : 'stable');
    assert.equal(r.aliveOf500, r.verdict === 'growth' ? 500 : 0);
    for (const s of r.samples) {
      assert.equal(s.status, r.verdict);
      const points = s.changeSinceWarmupBytes;
      assert.equal(points.length, d.measuredBatches + 1);
      assert.equal(points[0], 0);
      assert.ok(points.every((v) => Number.isSafeInteger(v)));
    }
    equal(mean(r.samples.map((s) => s.changeSinceWarmupBytes.at(-1))), r.meanGrowthBytes);
    equal(mean(r.samples.map((s) => s.trendBytesPerCall)), r.meanTrendBytesPerCall);
  }
  assert.equal(b.directGpu.scope, 'direct-process-only');
  assert.equal(b.samples.length, 3);
  assert.ok(b.directGpu.processCounts.some((n) => n > 1));
  for (const a of [b.directGpu.processCounts, b.directGpu.gpuMs, b.directGpu.vramBytes]) {
    assert.equal(a.length, 3);
    assert.ok(a.every((x) => Number.isFinite(x) && x > 0));
  }
  assert.equal(b.frame2.differences, 1);
  assert.notEqual(b.frame2.before, b.frame2.after);
  assert.notEqual(...b.frame2.rgbaSha256);
  for (const s of [b.archiveSha256, b.stillSha256, ...b.frame2.rgbaSha256]) hash(s);
  assert.deepEqual(
    data.history.map((h) => h.status),
    ['rejected', 'keep', 'inconclusive', 'inconclusive'],
  );
  assert.ok(data.history[0].memoryRatio > 1.1);
  return exact;
}

if (import.meta.main) {
  const data = JSON.parse(
    readFileSync(new URL('../../../docs/benchmarks/v4-real.json', import.meta.url), 'utf8'),
  );
  validate(data);
  validateMemoryStudies();
  console.log('Verified the bundled V4 studies and recalculated the timing and memory intervals.');
}
