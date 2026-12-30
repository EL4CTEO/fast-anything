import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';

// Synthetic data. SECRET marks every private string including the folder and file name.
const script = fileURLToPath(new URL('../scripts/qa/recount.mjs', import.meta.url));
function run(t, content) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-recount-SECRET-'));
  t.after(() => rmSync(dir, { force: true, recursive: true }));
  const file = join(dir, 'SECRET.json');
  writeFileSync(
    file,
    typeof content === 'string' || Buffer.isBuffer(content) ? content : JSON.stringify(content),
  );
  const r = spawnSync(process.execPath, [script, file], { encoding: 'utf8', windowsHide: true });
  assert.doesNotMatch(r.stdout + r.stderr, /SECRET/);
  return r;
}

const three = (n) => [n, n, n];
const sides = (base, trial) => ({ base: three(base), trial: three(trial), control: three(base) });
const MiB = 1048576;
function view() {
  const objective = { goal: 'memory', slowdown: 0.05 };
  return {
    schema: 1,
    action: 'go',
    winner: 'a1',
    objective,
    summary: 'SECRET',
    attempts: [
      {
        id: 'a1',
        objective,
        focus: { file: 'SECRET.js', name: 'SECRET', line: 1 },
        result: {
          status: 'keep',
          reason: 'SECRET',
          timing: {
            goal: 'memory',
            maxSlowdown: 0.05,
            minGain: 0.03,
            before: 2,
            after: 2,
            speedup: 1,
            low: 0.99,
            high: 1.01,
            noise: 0.005,
            memoryRatio: 0.5,
            samples: sides(2, 2),
            resources: {
              memory: {
                unit: 'bytes',
                before: 100 * MiB,
                after: 50 * MiB,
                ratio: 0.5,
                saving: 0.5,
                low: 1.9,
                high: 2.1,
                noise: 0.005,
                samples: sides(100 * MiB, 50 * MiB),
              },
              read: {
                unit: 'bytes',
                before: 0,
                after: 10,
                ratio: null,
                saving: null,
                low: null,
                high: null,
                noise: null,
                samples: sides(0, 10),
              },
              cpu: null,
              gpu: null,
              vram: null,
              write: null,
            },
          },
        },
      },
      { id: 'a2', result: { status: 'rejected', reason: 'SECRET' } },
    ],
  };
}
function report() {
  return {
    schema: 1,
    action: 'resources',
    resources: {
      runs: 4,
      seconds: 2.5,
      samples: [4, 1, 3, 2],
      outputChecked: true,
      scope: { cpu: 'SECRET', memory: 'SECRET', gpu: 'SECRET' },
      metrics: {
        memory: { unit: 'bytes', median: 25, samples: [40, 10, 30, 20] },
        read: { unit: 'bytes', median: 0, samples: [0, 0, 0, 0] },
        gpu: null,
        vram: null,
      },
    },
  };
}

test('a resource report is recounted, with even medians and missing GPU readings', (t) => {
  const r = run(t, report());
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /4 runs · elapsed median 2\.500 seconds/);
  assert.match(r.stdout, /memory 25 bytes/);
  assert.match(r.stdout, /gpu unavailable/);
});

test('direct working set samples must be complete and cannot substitute for job memory', (t) => {
  const measured = report();
  measured.resources.metrics.resident = { unit: 'bytes', median: 15, samples: [10, 20, 20, 10] };
  const r = run(t, measured);
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /resident 15 bytes \(direct process only\)/);
  measured.resources.metrics.resident.samples.pop();
  assert.notEqual(run(t, measured).status, 0);
  const trial = view();
  const timing = trial.attempts[0].result.timing;
  timing.resources.resident = structuredClone(timing.resources.memory);
  assert.equal(run(t, trial).status, 0);
  delete timing.resources.memory;
  timing.memoryRatio = null;
  assert.notEqual(run(t, trial).status, 0);
});

test('direct GPU reporting needs full raw samples and a multi-process warning', (t) => {
  const v = report();
  const d = (v.resources.directGpu = {
    scope: 'direct-process-only',
    processCounts: [1, 8, null, 1],
    gpu: { unit: 'milliseconds', median: 1.5, samples: [1, 1, 2, 2] },
    vram: null,
  });
  const r = run(t, v);
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /direct gpu 1\.500 milliseconds \(children excluded\)/);
  for (const [key, value] of [
    ['scope', 'SECRET'],
    ['processCounts', [1, 1, 1, 1]],
    ['processCounts', [1, 2, 3]],
    ['processCounts', [0, 2, 1, 3]],
    ['gpu', null],
    ['gpu', { ...d.gpu, median: 80 }],
    ['gpu', { ...d.gpu, samples: [0, 1, 2, 3] }],
    ['vram', { ...d.gpu, unit: 'bytes', samples: [1, 1.5, 1.5, 2] }],
  ]) {
    const bad = structuredClone(v);
    bad.resources.directGpu[key] = value;
    assert.equal(run(t, bad).status, 1, key);
  }
  v.resources.metrics.gpu = d.gpu;
  assert.match(run(t, v).stderr, /conflicting tree measurements/);
});

test('per-run caps recount outliers, equal ceilings and missing counters independently', (t) => {
  const v = report();
  const limits = (v.resources.limits = {
    rule: 'every-run',
    status: 'exceeded',
    checks: [
      {
        metric: 'memory',
        unit: 'bytes',
        requested: '0.03KiB',
        limit: 30,
        observedMax: 40,
        runs: 4,
        above: 1,
        status: 'exceeded',
      },
      {
        metric: 'elapsed',
        unit: 'seconds',
        requested: '4000ms',
        limit: 4,
        observedMax: 4,
        runs: 4,
        above: 0,
        status: 'pass',
      },
      {
        metric: 'gpu',
        unit: 'milliseconds',
        requested: '0.2345s',
        limit: 234.5,
        observedMax: null,
        runs: 4,
        above: null,
        status: 'unavailable',
      },
    ],
  });
  const ok = run(t, v);
  assert.equal(ok.status, 0, ok.stderr);
  assert.match(ok.stdout, /every-run limits 3 · exceeded/);
  for (const [key, value] of [
    ['above', 0],
    ['status', 'pass'],
    ['observedMax', 25],
    ['unit', 'seconds'],
    ['runs', 3],
    ['limit', 31],
    ['metric', 'SECRET'],
    ['requested', 'SECRET'],
    ['requested', '31B'],
    ['requested', '0.03ms'],
    ['requested', '1e3B'],
    ['requested', '9999999999999999TB'],
  ]) {
    const bad = structuredClone(v);
    bad.resources.limits.checks[0][key] = value;
    assert.equal(run(t, bad).status, 1, key);
  }
  limits.checks.shift();
  assert.equal(run(t, v).status, 1);
  limits.status = 'inconclusive';
  assert.equal(run(t, v).status, 0);
  limits.checks.push({ ...limits.checks[0] });
  assert.match(run(t, v).stderr, /duplicate/);
});

test('a direct-process GPU diagnostic never certifies a whole-workload limit', (t) => {
  const v = report();
  v.resources.directGpu = {
    scope: 'direct-process-only',
    processCounts: [2, 2, 2, 2],
    gpu: { unit: 'milliseconds', median: 1.5, samples: [1, 1, 2, 2] },
    vram: null,
  };
  v.resources.limits = {
    rule: 'every-run',
    status: 'pass',
    checks: [
      {
        metric: 'gpu',
        unit: 'milliseconds',
        requested: '2ms',
        limit: 2,
        observedMax: 2,
        runs: 4,
        above: 0,
        status: 'pass',
      },
    ],
  };
  assert.match(run(t, v).stderr, /per-run result/);
});

test('winner evidence requires matching declarations and a passing limit on candidate samples', (t) => {
  const v = view();
  const a = v.attempts[0];
  a.objective.maxMemory = '50MiB';
  v.search = { ...v.objective };
  assert.match(run(t, v).stderr, /declared objective/);
  const limits = (a.result.timing.limits = {
    rule: 'every-run',
    status: 'pass',
    checks: [
      {
        metric: 'memory',
        unit: 'bytes',
        requested: '50MiB',
        limit: 50 * MiB,
        observedMax: 50 * MiB,
        runs: 3,
        above: 0,
        status: 'pass',
      },
    ],
  });
  const good = run(t, v);
  assert.equal(good.status, 0, good.stderr);
  assert.match(good.stdout, /every-run limits 1 · pass/);
  v.search.maxMemory = '51MiB';
  assert.match(run(t, v).stderr, /declared objective/);
  v.search.maxMemory = a.objective.maxMemory = '49MiB';
  Object.assign(limits.checks[0], { requested: '49MiB', limit: 49 * MiB, status: 'exceeded', above: 3 });
  limits.status = 'exceeded';
  assert.match(run(t, v).stderr, /kept attempt/);
  delete v.winner;
  a.result.status = 'rejected';
  assert.equal(run(t, v).status, 0);
});

test('a kept resource winner is recounted from raw readings', (t) => {
  const r = run(t, view());
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /1 measured · 1 without measurements/);
  assert.match(
    r.stdout,
    /a1 · keep · goal memory · 3 runs per side · speedup 1\.000x · memory 50\.0% less/,
  );
  assert.match(r.stdout, /read no ratio .* winner gates passed/);
});

test('a resource winner needs reliable elapsed timing independently of resource noise', (t) => {
  const v = view();
  const timing = v.attempts[0].result.timing;
  timing.low = 1 / 1.05;
  timing.noise = 0.05;
  assert.equal(run(t, v).status, 0);
  timing.noise = 0.07;
  assert.match(run(t, v).stderr, /elapsed control noise/);
  Object.assign(timing, { low: 1.07, high: 2, after: 1, speedup: 2, samples: sides(2, 1) });
  assert.match(run(t, v).stderr, /elapsed control noise/);
  timing.low = 1.071;
  assert.equal(run(t, v).status, 0);
});

test('CPU and GPU winners need a long enough median in all three groups', (t) => {
  for (const [goal, unit, floor] of [
    ['cpu', 'seconds', 0.05],
    ['gpu', 'milliseconds', 5],
  ]) {
    const v = view();
    const timing = v.attempts[0].result.timing;
    timing.goal = v.objective.goal = goal;
    const resource = (timing.resources[goal] = {
      ...timing.resources.memory,
      unit,
      before: 2 * floor,
      after: floor,
      samples: sides(2 * floor, floor),
    });
    assert.equal(run(t, v).status, 0);
    resource.samples.control = three(floor / 2);
    assert.match(run(t, v).stderr, /too brief/);
    Object.assign(resource, { after: floor / 2, high: 4, ratio: 0.25, saving: 0.75 });
    resource.samples = sides(2 * floor, floor / 2);
    assert.match(run(t, v).stderr, /too brief/);
  }
});

test('UTF-16 output from Windows PowerShell is accepted', (t) => {
  assert.equal(run(t, Buffer.from('﻿' + JSON.stringify(report()), 'utf16le')).status, 0);
});

test('inconsistent, compact and unproven results are rejected without echoing them', async (t) => {
  const timing = (v) => v.attempts[0].result.timing;
  const memory = (v) => timing(v).resources.memory;
  const cases = [
    [
      'median',
      (v) => {
        memory(v).before += 1;
      },
      /memory: reported median differs/,
    ],
    [
      'group',
      (v) => {
        memory(v).samples.control.pop();
      },
      /sample count differs/,
    ],
    [
      'unit',
      (v) => {
        memory(v).unit = 'SECRET';
      },
      /unexpected unit/,
    ],
    [
      'saving',
      (v) => {
        memory(v).saving = 0.6;
      },
      /ratio or saving differs/,
    ],
    [
      'speedup',
      (v) => {
        timing(v).speedup = 1.2;
      },
      /ratio of medians/,
    ],
    [
      'memory ratio',
      (v) => {
        timing(v).memoryRatio = 0.6;
      },
      /memoryRatio differs/,
    ],
    [
      'zero GPU',
      (v) => {
        timing(v).resources.gpu = { unit: 'milliseconds', samples: sides(0, 0) };
      },
      /gpu base: invalid reading/,
    ],
    [
      'unknown metric',
      (v) => {
        timing(v).resources.SECRET = null;
      },
      /unknown metric/,
    ],
    [
      'no timing samples',
      (v) => {
        delete timing(v).samples;
      },
      /compact or incomplete/,
    ],
    [
      'no metric samples',
      (v) => {
        delete memory(v).samples;
      },
      /compact or incomplete/,
    ],
    [
      'compact list',
      (v) => {
        v.attempts = [{ id: 'a1', status: 'keep', timing: { runs: 3 } }];
      },
      /compact result/,
    ],
    [
      'goal',
      (v) => {
        v.objective = { goal: 'cpu', slowdown: 0.05 };
      },
      /goal does not match/,
    ],
    [
      'limit',
      (v) => {
        v.objective = { goal: 'memory', slowdown: 0.01 };
      },
      /slowdown limit missing or different/,
    ],
    [
      'gain',
      (v) => {
        memory(v).low = 1.02;
      },
      /noise and minimum gain/,
    ],
    [
      'noise',
      (v) => {
        memory(v).noise = 1;
      },
      /noise and minimum gain/,
    ],
    [
      'slow',
      (v) => {
        timing(v).low = 0.9;
      },
      /crosses the slowdown limit/,
    ],
    [
      'absent winner',
      (v) => {
        v.winner = 'SECRET';
      },
      /not among the attempts.*fast status --session <id> --json/,
    ],
    [
      'rejected winner',
      (v) => {
        v.winner = 'a2';
      },
      /not a kept, measured attempt/,
    ],
  ];
  for (const [name, corrupt, reason] of cases)
    await t.test(name, (t) => {
      const v = view();
      corrupt(v);
      const r = run(t, v);
      assert.equal(r.status, 1);
      assert.match(r.stderr, reason);
      assert.equal(r.stdout, '');
    });
  await t.test('compact resources', (t) => {
    const v = report();
    delete v.resources.samples;
    assert.match(run(t, v).stderr, /compact or incomplete/);
  });
  await t.test('broken JSON', (t) => {
    const r = run(t, '{"SECRET": ');
    assert.equal(r.status, 1);
    assert.match(r.stderr, /not valid JSON/);
  });
});
