import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, realpathSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { parseLimit, resourceLimits, trialLimits, enforceLimits, limitText } from '../dist/limits.js';
import { objective, choose } from '../dist/optimizer.js';
import { safeContinuations, studyFile } from '../dist/console.js';
import { action } from '../dist/commands.js';
import { guide } from '../dist/guidance.js';
import { compact } from '../dist/compact.js';
import { rateWarning, countWarning } from '../dist/size/menu.js';
import { helpData } from '../dist/help.js';

const cli = resolve('dist/cli.js');
function project(t, example) {
  const box = mkdtempSync(join(tmpdir(), 'fa caps ')),
    root = join(box, 'sample app');
  t.after(() => rmSync(box, { force: true, recursive: true, maxRetries: 5 }));
  if (example) cpSync('examples/' + example, root, { recursive: true });
  else mkdirSync(root);
  function run(expected, ...args) {
    const res = spawnSync(process.execPath, [cli, '--cwd', root, '--json', ...args], {
      env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') },
      encoding: 'utf8',
      windowsHide: true,
      timeout: 140000,
    });
    assert.ifError(res.error);
    assert.equal(res.status, expected, res.stderr + ' ' + res.stdout.slice(0, 1200));
    return JSON.parse(res.stdout);
  }
  return { root, run };
}

test('explicit decimal and binary units preserve exact thresholds, even at equality', () => {
  for (const [key, value, limit] of [
    ['maxMemory', '1.25MiB', 1310720],
    ['maxMemory', '1.25MB', 1250000],
    ['maxTime', '120.1ms', 0.1201],
    ['maxCpu', '3s', 3],
    ['maxGpu', '0.001s', 1],
    ['maxVram', '2GiB', 2147483648],
    ['maxRead', '9007199254740991B', Number.MAX_SAFE_INTEGER],
    ['maxWrite', '0.001KiB', 1],
  ])
    assert.equal(parseLimit(key, value).limit, limit, value);
  for (const [key, value] of [
    ['maxGpu', '2MB'],
    ['maxCpu', '1'],
    ['maxVram', '1s'],
    ['maxRead', '2kb'],
    ['maxTime', '1e3ms'],
    ['maxWrite', '9007199254740992B'],
    ['maxMemory', '4GB/s'],
    ['maxTime', '-1s'],
    ['maxCpu', 'INF'],
    ['maxMemory', 'constructor'],
    ['maxGpu', '1.2.3s'],
  ])
    assert.throws(() => parseLimit(key, value), /units/);
});

test('one outlier blocks acceptance even when both medians are excellent', () => {
  const spec = { maxTime: '1s', maxMemory: '100B', maxCpu: '120.1ms', maxVram: '1GiB' };
  const r = {
    runs: 3,
    samples: [0.5, 0.5, 1.05],
    metrics: {
      memory: { unit: 'bytes', samples: [100, 100, 101] },
      cpu: { unit: 'seconds', samples: [0.11, 0.11, 0.1201] },
    },
    directGpu: { vram: { unit: 'bytes', samples: [1, 2, 3] } },
  };
  r.limits = resourceLimits(spec, r);
  assert.equal(r.limits.status, 'exceeded');
  assert.deepEqual(
    r.limits.checks.map((c) => c.above),
    [1, 1, 0, null],
  );
  assert.match(limitText(r.limits.checks[0]), /1 of 3 runs above limit/);
  const v = guide({ action: 'resources', resources: r });
  assert.equal(v.outcome, 'rejected');
  assert.deepEqual(compact(v).resources.limits, r.limits);
  assert.equal(resourceLimits({ maxVram: '1GiB' }, r).status, 'inconclusive');
  for (const values of [
    [1, 2],
    [1, 2, null],
    [1, 2, Infinity],
    [1, 2, NaN],
    [1, 2, -1],
    [1, , 2],
  ]) {
    const read = { unit: 'bytes', samples: values };
    assert.equal(resourceLimits({ maxRead: '10B' }, { ...r, metrics: { read } }).status, 'inconclusive');
  }
  assert.equal(resourceLimits({ maxTime: '1.05s', maxMemory: '101B' }, r).status, 'pass');
});

test('winners must carry the right limits and pass them again from their measured trial samples', () => {
  const spec = objective({ goal: 'speed', maxMemory: '100B' });
  const data = { base: [400, 401, 402], control: [400, 401, 402], trial: [100, 99, 100] };
  const result = {
    status: 'keep',
    reason: 'OK',
    timing: {
      goal: 'speed',
      samples: { base: [2, 2, 2], control: [2, 2, 2], trial: [1, 1, 1] },
      resources: { memory: { unit: 'bytes', samples: data } },
      low: 1.9,
      high: 2.1,
    },
  };
  const trial = { choice: { kind: 'local' }, id: 'a1', objective: spec, result };
  const session = { objective: spec, attempts: [trial] };
  assert.equal(choose(session), undefined);
  enforceLimits(spec, result);
  assert.equal(result.status, 'keep');
  assert.equal(choose(session).id, 'a1');
  assert.equal(choose({ ...session, objective: { goal: 'speed', maxMemory: '200B' } }), undefined);
  data.trial[1] = 101;
  assert.equal(choose(session), undefined);
  enforceLimits(spec, result);
  assert.equal(result.status, 'rejected');
  assert.equal(trialLimits({ maxGpu: '5s' }, result.timing).status, 'inconclusive');
  const missing = { ...result, status: 'keep' };
  enforceLimits({ maxGpu: '5s' }, missing);
  assert.equal(missing.status, 'inconclusive');
  const prior = { ...result, status: 'rejected', reason: 'unrelated check failed' };
  enforceLimits({ maxGpu: '5s' }, prior);
  assert.equal(prior.reason, 'unrelated check failed');
});

test('the CLI rejects unbound flags, empty commands and ambiguous totals without running anything', (t) => {
  const { run } = project(t);
  for (const args of [
    ['--artifact', 'dist'],
    ['--goal', 'memory'],
    ['--workload', 'bench'],
    ['--session', 'a1'],
    ['scan', '--'],
    ['size', '--downloads', '50.000'],
    ['size', '--months', '1e2'],
    ['size', '--max-bytes', '3.0'],
    ['size', '--max-memory', '2GB'],
    ['scan', '--max-time', '1s'],
    ['resources', '--max-cpu', '2GB'],
    ['mcp', '--script', 'bench'],
  ]) {
    assert.ok(run(1, ...args).error.message);
  }
  for (const value of ['50.000', '50 000', '0x10', '1e5', '50000.0', '0'])
    assert.ok(countWarning(value, 1e12));
  assert.equal(countWarning('50000', 1e12), undefined);
  for (const value of ['0,05', '0.05', '.05', '0']) assert.equal(rateWarning(value), undefined);
  for (const value of ['€', '1,000.00', '-1', '1e3', '1.2.3']) assert.ok(rateWarning(value));
  assert.equal(studyFile(), realpathSync('docs/benchmarks/v4-real.html'));
  const actions = ['apply', 'undo', 'init', 'studio', 'diff', 'verify'].map((c) => action(c, c));
  assert.deepEqual(
    safeContinuations({ actions }).map((a) => a.command),
    ['studio', 'diff', 'verify'],
  );
  assert.ok(helpData('resources').options);
  assert.deepEqual(action('resources', 'Check', { maxMemory: '1GiB', maxCpu: '2s' }).argv.slice(2), [
    '--max-memory',
    '1GiB',
    '--max-cpu',
    '2s',
  ]);
});

test('real resource runs fail CI on a breached cap, keep compact evidence and populate Studio', (t) => {
  const { root, run } = project(t);
  writeFileSync(join(root, 'bench.cjs'), 'console.log(42)');
  const cmd = ['--runs', '3', '--', process.execPath, 'bench.cjs'];
  const v = run(3, 'resources', '--max-memory', '1B', '--max-time', '30s', '--compact', ...cmd);
  assert.equal(v.resources.samples, undefined);
  assert.equal(v.outcome, 'rejected');
  assert.deepEqual(
    v.resources.limits.checks.map((c) => c.above),
    [0, 3],
  );
  const ok = run(0, 'resources', '--max-memory', '8GiB', '--max-time', '30s', ...cmd);
  assert.equal(ok.outcome, 'ok');
  assert.match(readFileSync(run(0, 'studio').studio.path, 'utf8'), /3 of 3 runs above limit/);
});

test('a fast but over-budget patch cannot be applied, including after reload and plain verify', (t) => {
  const { run } = project(t, 'v4-memory');
  const v = run(
    3,
    'optimize',
    '--max-memory',
    '1B',
    '--goal',
    'memory',
    '--runs',
    '3',
    '--limit',
    '1',
    '--native',
  );
  assert.ok(v.session);
  const trial = v.attempts[0];
  assert.equal(trial.result.timing.limits.status, 'exceeded');
  assert.equal(trial.result.status, 'rejected');
  assert.equal(v.winner, undefined);
  const args = ['--session', v.session, '--attempt', trial.id];
  assert.match(
    run(1, 'apply', ...args).error.message,
    /No verified change to apply|is not the verified change/,
  );
  const again = run(3, 'verify', ...args, '--runs', '3');
  assert.equal(again.attempt.result.timing.limits.status, 'exceeded');
  assert.equal(again.outcome, 'rejected');
  const report = run(0, 'report', '--session', v.session);
  assert.match(readFileSync(report.report, 'utf8'), /runs above limit/);
  assert.equal(run(0, 'status', '--session', v.session).winner, undefined);
});
