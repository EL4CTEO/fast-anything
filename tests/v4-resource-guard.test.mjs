import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { compact } from '../dist/compact.js';
import { judge, judgePair, renderRegression, runRegression } from '../dist/regression/index.js';
import { judgeResource } from '../dist/regression/resources.js';

const units = { memory: 'bytes', cpu: 'seconds', gpu: 'milliseconds', vram: 'bytes' };
const triple = (value) => [value, value, value];
function reading(before, after, overrides = {}) {
  const ratio = after / before;
  return {
    before,
    after,
    ratio,
    saving: 1 - ratio,
    low: 1 / ratio,
    high: 1 / ratio,
    noise: 0.01,
    samples: { base: triple(before), trial: triple(after), control: triple(before) },
    ...overrides,
  };
}
function timing(goal = 'memory', extra = {}, elapsed = 1) {
  return {
    ...reading(1, elapsed),
    goal,
    resources: { [goal]: reading(100, 105, { unit: units[goal], ...extra }) },
  };
}

test('resource limits use the whole reversed reciprocal interval and independent noise', () => {
  for (const goal of Object.keys(units)) {
    const verdict = (extra, limit = 0.05) => judgeResource(timing(goal, extra), goal, limit);
    const boundary = verdict({});
    assert.equal(boundary.status, 'pass');
    assert.equal(boundary.runs, 3);
    assert.equal(boundary.unit, units[goal]);
    assert.ok(!('samples' in boundary));
    assert.equal(verdict({}, 0.0499).status, 'regression');
    assert.equal(verdict({ noise: 0.07 }, 0.04).status, 'inconclusive');
    assert.equal(verdict({ high: 1 / 1.04 }, 0.045).status, 'inconclusive');
    const growth = verdict(reading(100, 150, { low: 0.5, high: 0.8 }));
    assert.equal(growth.status, 'regression');
    assert.deepEqual([growth.change, growth.low, growth.high], [0.5, 0.25, 1]);
    assert.equal(verdict(reading(100, 90), 0).status, 'pass');
    assert.equal(verdict(reading(100, 100), 0).status, 'inconclusive');
  }
});

test('missing, coarse, malformed or partial readings cannot certify resource use', () => {
  const base = timing();
  const data = base.resources.memory;
  for (const extra of [
    { unit: 'seconds' },
    { ratio: null },
    { saving: null },
    { low: null },
    { high: null },
    { noise: null },
    { low: 0 },
    { noise: 0 },
    { high: Infinity },
    { low: 2, high: 1 },
    { before: NaN },
    { after: 0 },
    { before: 110 },
    { ratio: 0.7 },
    { samples: null },
    { samples: { ...data.samples, control: [100, 100] } },
    { samples: { ...data.samples, base: [101, 101, 101] } },
    { samples: { ...data.samples, trial: [105, 105, 0] } },
  ]) {
    assert.equal(judgeResource(timing('memory', extra), 'memory', 0.2).status, 'inconclusive');
  }
  for (const [goal, minimum] of [
    ['cpu', 0.05],
    ['gpu', 5],
  ]) {
    for (const pair of [
      [minimum / 2, minimum],
      [minimum, minimum / 2],
    ]) {
      assert.equal(judgeResource(timing(goal, reading(...pair)), goal, 1).status, 'inconclusive');
    }
    const coarse = reading(minimum, minimum);
    coarse.samples.control = triple(minimum / 2);
    assert.equal(judgeResource(timing(goal, coarse), goal, 1).status, 'inconclusive');
    assert.equal(judgeResource(timing(goal, reading(minimum, minimum)), goal, 1).status, 'pass');
  }
  for (const resources of [undefined, {}, { gpu: null }]) {
    const pair = judgePair({ ...timing('gpu'), resources }, 0.05, 'gpu', 0.05);
    assert.equal(pair.elapsedStatus, 'pass');
    assert.equal(pair.status, 'inconclusive');
    assert.match(pair.reason, /GPU/);
    assert.equal(pair.resource.before, undefined);
  }
  assert.equal(judgeResource({ ...base, goal: 'cpu' }, 'memory', 0.05).status, 'inconclusive');
});

test('midpoints follow the original failing metric even if a different limit already failed', () => {
  const slower = timing('memory', reading(100, 100), 2);
  const larger = timing('memory', reading(100, 200));
  const both = timing('memory', reading(100, 200), 2);
  const compare = (evidence, metric) => judgePair(evidence, 0.05, 'memory', 0.05, metric);
  assert.equal(compare(slower).status, 'regression');
  assert.equal(compare(larger).status, 'regression');
  assert.equal(compare(slower, 'memory').status, 'pass');
  assert.equal(compare(larger, 'speed').status, 'pass');
  assert.equal(compare(both, 'memory').status, 'regression');
  assert.equal(compare(both, 'speed').status, 'regression');
  const unknown = { ...slower, resources: {} };
  assert.equal(compare(unknown).status, 'regression');
  assert.equal(compare(unknown, 'memory').status, 'inconclusive');
  assert.equal(compare({ ...larger, noise: 0.1 }, 'speed').status, 'inconclusive');
  assert.equal(compare({ ...larger, noise: 0.1 }).status, 'regression');
  const plain = judge(larger, 0.05);
  assert.equal(plain.status, 'pass');
  assert.ok(!('resource' in plain) && !('elapsedStatus' in plain));
});

test('Git comparisons reject balanced, unrelated goals and unscoped growth limits before checkout', async () => {
  for (const options of [
    { goal: 'balanced' },
    { goal: 'read' },
    { goal: 'speed', growth: 0 },
    { growth: 0.1 },
    { goal: 'cpu', growth: -1 },
    { goal: 'memory', growth: Infinity },
  ]) {
    await assert.rejects(runRegression('', 'guard', options), /max-growth|Choose speed/);
  }
});

function repository(t) {
  const base = fileURLToPath(new URL('../target/resource-guard/', import.meta.url));
  mkdirSync(base, { recursive: true });
  const dir = mkdtempSync(join(base, 'history-'));
  const root = join(dir, 'project');
  mkdirSync(root);
  const previous = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'sessions');
  t.after(() => {
    if (previous === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = previous;
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^git_/i.test(key)));
  const off = process.platform === 'win32' ? 'NUL' : '/dev/null';
  const git = (...args) =>
    execFileSync(
      'git',
      [
        '-c',
        'user.name=Fast',
        '-c',
        'user.email=test@fast.invalid',
        '-c',
        'core.hooksPath=' + off,
        '-c',
        'commit.gpgsign=false',
        '-c',
        'core.autocrlf=false',
        ...args,
      ],
      {
        cwd: root,
        env: { ...env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: off },
        encoding: 'utf8',
        windowsHide: true,
      },
    ).trim();
  git('init', '-q', '--template=', '-b', 'main');
  const put = (name, text) => writeFileSync(join(root, name), text);
  const commit = (message) => {
    git('add', '.');
    git('commit', '-qm', message);
    return git('rev-parse', 'HEAD');
  };
  put(
    'fast.toml',
    `[[workload]]
name = "report"
run = ["node", "report.mjs"]
[[budget]]
workload = "report"
max_regression = "40%"
`,
  );
  return { root, put, commit, git };
}

test('Git investigate attributes a memory increase to its own commit after an unrelated delay', async (t) => {
  const { root, put, commit, git } = repository(t);
  const job = (mb, delay) =>
    put(
      'report.mjs',
      `const data=Buffer.alloc(${mb}*1024*1024,7);
setTimeout(()=>console.log(data.at(-1)),${delay});
`,
    );
  job(4, 5);
  const base = commit('baseline');
  job(4, 260);
  const earlier = commit('slower response');
  job(52, 5);
  const memory = commit('larger buffer');
  const result = await runRegression(root, 'investigate', {
    base,
    workload: 'report',
    goal: 'memory',
    growth: 0.3,
    runs: 3,
  });
  assert.equal(result.status, 'regression', result.summary);
  assert.equal(result.slowdown, 0.4);
  assert.equal(result.growth, 0.3);
  assert.equal(result.goal, 'memory');
  assert.equal(result.metric, 'memory');
  assert.equal(result.culprit, memory, result.summary);
  assert.deepEqual(result.range, { good: earlier, bad: memory, commits: 1 });
  assert.deepEqual(
    result.comparisons.map((row) => row.resource.status),
    ['regression', 'pass'],
  );
  assert.ok(result.comparisons[0].resource.after > result.comparisons[0].resource.before);
  assert.equal(result.comparisons[0].observed.stdout, 'exact');
  const report = renderRegression(result, true);
  assert.match(report, /Peak memory growth limit 30%/);
  assert.match(report, /Tracking Peak memory/);
  assert.match(report, /95% interval/);
  const compacted = compact({ action: 'investigate', regression: result }).regression;
  assert.equal(compacted.comparisons[0].resource.runs, 3);
  assert.ok(!JSON.stringify(compacted).includes('"samples"'));
  assert.equal(git('rev-parse', 'HEAD'), memory);
  assert.equal(git('status', '--porcelain'), '');
});

test('output mismatch, dependency drift and default elapsed-only reports retain their original semantics', async (t) => {
  const { root, put, commit } = repository(t);
  put('report.mjs', 'console.log(1)');
  const base = commit('baseline');
  put('report.mjs', 'console.log(2)');
  const head = commit('changed answer');
  const options = { base, head, workload: 'report', runs: 3 };
  const plain = await runRegression(root, 'guard', options);
  assert.equal(plain.status, 'mismatch');
  for (const key of ['metric', 'goal', 'growth']) assert.ok(!(key in plain));
  assert.ok(!('resource' in plain.comparisons[0]));
  const changed = await runRegression(root, 'guard', { ...options, goal: 'cpu' });
  assert.equal(changed.status, 'mismatch');
  assert.equal(changed.growth, 0.05);
  assert.equal(changed.metric, undefined);
  assert.equal(changed.comparisons[0].resource, undefined);
  put('requirements.txt', 'example==1');
  const drift = await runRegression(root, 'guard', {
    ...options,
    head: commit('dependency change'),
    goal: 'memory',
  });
  assert.equal(drift.status, 'inconclusive');
  assert.equal(drift.comparisons[0].issue, 'dependencies');
  assert.equal(drift.slowdown, 0.4);
  assert.equal(drift.growth, 0.05);
});
