import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('../scripts/qa/recount.mjs', import.meta.url));

// Recompute the digest even for invalid measurements. This makes sure the
// independent checks catch contradictions beyond a stale digest.
function bindEvidence(v) {
  if (v.confirmation?.status !== 'passed') return;
  const { id, patch, paths, files, previous, result } = v.attempt ?? v.attempts[0];
  const saved = [id, patch, paths, files, previous?.at(-1)?.result, result];
  v.confirmation.evidence = createHash('sha256').update(JSON.stringify(saved)).digest('hex');
}

// Batch the exports so every mutation is tested by the actual command line
// without starting a separate Node process for each file.
function check(t, valid, invalid, { refresh = true } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-recount-SECRET-'));
  t.after(() => rmSync(dir, { force: true, recursive: true }));
  const files = [...valid, ...invalid].map((v, i) => {
    const file = join(dir, i + '.json');
    if (refresh) bindEvidence(v);
    writeFileSync(file, JSON.stringify(v));
    return file;
  });
  const r = spawnSync(process.execPath, [script, ...files], { encoding: 'utf8', windowsHide: true });
  assert.doesNotMatch(r.stdout + r.stderr, /SECRET|unexpected data shape/);
  assert.equal(r.status, invalid.length ? 1 : 0, r.stderr);
  const results = (text) => [...text.matchAll(/^result (\d+):/gm)].map((m) => Number(m[1]));
  assert.deepEqual(
    results(r.stdout),
    valid.map((_, i) => i + 1),
    r.stderr,
  );
  assert.deepEqual(
    results(r.stderr),
    invalid.map((_, i) => valid.length + i + 1),
    r.stdout,
  );
  return r.stdout;
}

function edited(view, ...edits) {
  return edits.map((edit) => {
    const v = structuredClone(view);
    const a = v.attempt ?? v.attempts[0];
    edit(a.result.timing, v, a, a.previous?.at(-1)?.result.timing);
    return v;
  });
}

const draw = { order: 'drawn', orderSeed: '0123456789abcdef' };
const samples = (n, b, t) => ({
  base: Array(n).fill(b),
  trial: Array(n).fill(t),
  control: Array(n).fill(b),
});

function exported(goal = 'speed', n = 7) {
  const bounds = { low: 2, high: 2, noise: 0.005 };
  const timing = {
    goal,
    before: 2,
    after: 1,
    speedup: 2,
    minGain: 0.03,
    ...bounds,
    memoryRatio: null,
    resources: {},
    samples: samples(n, 2, 1),
  };
  const objective = { goal };
  const exact = { method: 'exact-median-bootstrap', ...bounds, agrees: true, passesTimeThreshold: true };
  if (goal === 'memory') {
    objective.slowdown = timing.maxSlowdown = 0.05;
    timing.schedule = { ...draw };
    timing.memoryRatio = 0.5;
    timing.resources.memory = {
      unit: 'bytes',
      before: 200,
      after: 100,
      ratio: 0.5,
      saving: 0.5,
      ...bounds,
      samples: samples(n, 200, 100),
    };
    exact.resource = { metric: goal, ...bounds, passesThreshold: true, agrees: true };
  } else {
    const counted = { rounds: n, wins: n, chance: 1 / 3 ** n };
    timing.paired = { ...draw, ...counted, low: 2, high: 2, level: 0.0005, proves: false };
    exact.paired = { ...counted, proves: n >= 7, matches: true, decided: false };
  }
  timing.recheck = exact;
  const result = { status: 'keep', reason: 'SECRET', level: 'workload', timing };
  return {
    schema: 1,
    action: 'optimize',
    objective,
    search: { ...objective },
    winner: 'a1',
    attempts: [{ id: 'a1', result, objective: { ...objective } }],
  };
}

test('speed, balanced, legacy and standalone keeps obey the strict gain and noise gates', (t) => {
  const speed = exported();
  const [legacy, standalone, zero] = edited(
    speed,
    (x, v, a) => {
      delete x.paired;
      delete x.recheck;
      delete v.search;
      delete v.objective;
      delete a.objective;
    },
    (_, v, a) => {
      v.action = 'verify';
      v.attempt = a;
      delete v.attempts;
      delete v.winner;
    },
    (x, v) => {
      x.minGain = v.objective.gain = 0;
    },
  );
  const invalid = [
    ...edited(
      legacy,
      (x) => (x.noise = 1),
      (x) => (x.minGain = 0.5),
      (x) => (x.low = 1 / (1 - x.minGain)),
    ),
    ...edited(
      speed,
      (x) => (x.noise = 0.001),
      (x) => (x.goal = 'balanced'),
      (_, v) => (v.objective.gain = 0),
      (_, v) => (v.search.gain = 0.04),
      (_, v, a) => (a.objective.gain = null),
      (x) => (x.recheck.agrees = false),
      (x) => (x.recheck.low = 1.99),
      (x) => (x.recheck.noise = 0.01),
      (x) => (x.recheck.paired.decided = true),
      (x) => delete x.recheck,
    ),
    ...edited(
      standalone,
      (_, v) => (v.objective.gain = 0.04),
      (x) => (x.low = 1),
    ),
    ...edited(
      exported('memory'),
      (_, v) => (v.search.gain = 0),
      (x) => (x.recheck.resource.high = 3),
    ),
  ];
  check(t, [speed, exported('balanced'), legacy, standalone, zero], invalid);
});

test('an interval win still needs consistent paired evidence, including beyond 21 runs', (t) => {
  const v = exported('speed', 100);
  const [fixed, older] = edited(
    v,
    (x) => {
      x.paired.order = 'fixed';
      x.recheck.paired.proves = false;
    },
    (x) => {
      delete x.paired.low;
      delete x.paired.high;
      delete x.recheck;
    },
  );
  check(
    t,
    [v, fixed, older, exported('speed', 21)],
    edited(
      v,
      (x) => (x.paired.proves = true),
      (x) => (x.paired.level = 0.05),
      (x) => x.paired.rounds--,
      (x) => x.paired.wins--,
      (x) => (x.paired.chance *= 2),
      (x) => (x.paired.low = 1.9),
      (x) => delete x.paired.orderSeed,
      (x) => (x.paired.orderSeed = 'SECRET'),
      (x) => (x.noise = 1),
      (x) => x.samples.control.fill(3),
    ),
  );
});

test('a gain proven only by load-adjusted rounds requires the raw runs and an independent count', (t) => {
  const v = exported('speed', 9);
  const x = v.attempts[0].result.timing;
  // The ninth trial loses at a half-busy machine, then wins after correction.
  // Eight wins of nine fall short of the paired threshold. Nine clear it.
  x.samples = samples(9, 1, 0.75);
  x.samples.control.fill(2);
  x.samples.trial[8] = 1.1;
  const estimate = { low: 4 / 3, high: 4 / 3, noise: 0.5 };
  Object.assign(x, { before: 1, after: 0.75, speedup: 4 / 3, ...estimate });
  Object.assign(x.paired, {
    low: Math.SQRT2 / 0.75,
    high: Math.SQRT2 / 0.75,
    proves: true,
    load: { ...samples(9, 0, 0), slope: 2 * Math.log(2), agrees: true },
  });
  x.paired.load.control.fill(0.5);
  x.paired.load.trial[8] = 0.5;
  Object.assign(x.recheck, estimate);
  x.recheck.paired.decided = true;
  const output = check(
    t,
    [v],
    edited(
      v,
      (y) => delete y.paired.load,
      (y) => (y.paired.load.slope += 0.01),
      (y) => (y.paired.load.trial[8] = 0),
      (y) => (y.paired.load.agrees = false),
      (y) => (y.paired.load.control[0] = 1.1),
      (y) => y.paired.load.base.pop(),
      (y) => (y.paired.order = 'fixed'),
      (y) => (y.paired.proves = false),
      (y) => (y.settled = { after: 9, planned: 21 }),
      (y) => (y.recheck.paired.proves = false),
      (y) => (y.recheck.paired.matches = false),
    ),
  );
  assert.match(output, /9\/9 wins adjusted for machine load, 8\/9 before adjustment/);
});

test('ordinary resource recount needs the elapsed noise gate and a complete short-run check', (t) => {
  const v = exported('memory', 5);
  const x = v.attempts[0].result.timing;
  // The median control is unchanged, but drawing that outlier three times
  // is frequent enough to move the upper end of the exact control interval.
  x.samples.control[0] = 1.5;
  x.recheck.noise = 2 / 1.5 - 1;
  check(
    t,
    [v],
    edited(
      v,
      (y) => delete y.recheck,
      (y) => {
        y.samples.control[0] = 1;
        y.recheck.noise = 1;
      },
    ),
  );
});

test('even bootstrap medians include both middle ranks', (t) => {
  const v = exported('speed', 4);
  const x = v.attempts[0].result.timing;
  // Exhaustive enumeration of the 4^8 pairs gives ratio endpoints 1/4 and 4.
  const base = [1, 2, 4, 8];
  x.samples = { base, control: base, trial: base.map((z) => z / 32) };
  const bounds = { low: 8, high: 128, noise: 3 };
  Object.assign(x, { before: 3, after: 3 / 32, speedup: 32, ...bounds });
  Object.assign(x.paired, { low: 32, high: 32 });
  Object.assign(x.recheck, bounds);
  check(
    t,
    [v],
    edited(
      v,
      (y) => (y.samples.control[3] = 16),
      (y) => y.recheck.high--,
    ),
  );
});

function confirmed(goal = 'speed', runs = 7) {
  const v = exported(goal, runs);
  v.search.confirm = true;
  const a = v.attempts[0];
  a.patch = 'd'.repeat(64);
  const prior = exported(goal, runs > 98 ? runs - 2 : runs + 2).attempts[0].result;
  const t = prior.timing;
  (t.schedule ?? t.paired).orderSeed = 'b'.repeat(16);
  a.previous = [{ patch: a.patch, result: prior }];
  v.confirmation = { status: 'passed', runs, attempt: a.id, patch: a.patch };
  return v;
}

test('all 3 to 100 rounds support exact recounts, with legacy omissions only outside confirmation', (t) => {
  const all = Array.from({ length: 98 }, (_, i) => exported('speed', i + 3));
  const old = ['speed', 'memory'].map((goal) => {
    const v = exported(goal, 100);
    delete v.attempts[0].result.timing.recheck;
    return v;
  });
  check(t, [...all, ...old], []);
  const long = [confirmed('speed', 100), confirmed('memory', 100)];
  check(t, long, [
    exported('speed', 101),
    ...long.flatMap((v) =>
      edited(
        v,
        (x) => delete x.recheck,
        (_, w, a, prior) => delete prior.recheck,
        (x) => (x.recheck.method = 'SECRET'),
        (_, w, a, prior) => (prior.recheck.low -= 0.001),
        (x) => (x.recheck.high += 0.001),
        (x) => (x.recheck.noise = 0.006),
      ),
    ),
    ...edited(
      all.at(-1),
      (x) => delete x.recheck.paired,
      (x) => (x.recheck.paired.wins = 99),
      (x) => (x.recheck.passesTimeThreshold = false),
      (x) => (x.recheck.low = 1.99),
    ),
  ]);
});

test('distinct median pairs at both ends of the extended range retain exact ranks and control tails', (t) => {
  // Independent integer counts by draws above/below each rank, with a binary
  // search over representable ratios. At 100 runs all 5,050 midpoints differ.
  const cases = [
    [22, 10315110.5, 1.9653285749896297, 2.0352830823828563, 0.017641541191428134],
    [23, 10330121, 1.9652305991113637, 2.035384550702964, 0.0176922753514821],
    [99, 11472401, 1.9284058809794655, 2.074252126823188, 0.03712606341159397],
    [100, 11487450.5, 1.9299140527546, 2.0726311590356734, 0.036315579517836705],
  ].map(([n, mid, low, high, noise]) => {
    const view = confirmed('memory', n);
    const x = view.attempts[0].result.timing;
    const trial = Array.from({ length: n }, (_, i) => 10_000_000 + i * 30_000 + i * i);
    const base = trial.map((v) => 2 * v);
    Object.assign(x.resources.memory, {
      before: 2 * mid,
      after: mid,
      low,
      high,
      noise,
      samples: { base, trial, control: [...base] },
    });
    Object.assign(x.recheck.resource, { low, high, noise });
    return view;
  });
  check(
    t,
    cases,
    edited(
      cases.at(-1),
      (x) => (x.recheck.resource.low *= 1 + Number.EPSILON),
      (x) => (x.recheck.resource.high *= 1 - Number.EPSILON),
      (x) => (x.recheck.resource.noise *= 1 - Number.EPSILON),
      (x) => (x.recheck.resource.noise *= 1 + Number.EPSILON),
      (x) => x.resources.memory.samples.control.fill(x.resources.memory.before),
      (x) => delete x.recheck.resource,
    ),
  );
});

test('GPU recount uses rounded window adjustments and the larger control deviation', (t) => {
  const v = confirmed('memory', 100);
  const a = v.attempts[0];
  for (const o of [v.objective, v.search, a.objective]) o.goal = 'gpu';
  for (const x of [a.result.timing, a.previous[0].result.timing]) {
    x.goal = 'gpu';
    x.memoryRatio = null;
    const rows = samples(x.samples.base.length, 84, 25);
    rows.control.fill(93);
    // Inverting either adjustment rounds 84 / 25 up to 3.3600000000000003.
    const bounds = { low: 2.019230769230769, high: 4.024, noise: 1 - 84 / 93 };
    x.resources = {
      gpu: {
        unit: 'milliseconds',
        windowMs: 8.3,
        samples: rows,
        before: 84,
        after: 25,
        ratio: 25 / 84,
        saving: 1 - 25 / 84,
        ...bounds,
      },
    };
    Object.assign(x.recheck.resource, { metric: 'gpu', ...bounds });
  }
  const [outliers] = edited(v, (x) => {
    // One small reading changes only the uncertainty margin.
    const g = x.resources.gpu;
    g.samples.base[0] = 70;
    g.samples.trial[0] = 20;
    g.low = x.recheck.resource.low = 3.36 / (1 + 16.6 / 20);
    g.high = x.recheck.resource.high = 3.36 * (1 + 16.6 / 70);
  });
  check(
    t,
    [v, outliers],
    edited(
      v,
      (x) => delete x.resources.gpu.windowMs,
      (_, w, a, prior) => (prior.resources.gpu.windowMs = 8.2),
      (x) => (x.recheck.resource.low = 3.36),
      (x) => (x.recheck.resource.high = 3.36),
      (x) => (x.recheck.resource.noise = 0.005),
      (x) => (x.recheck.resource.noise *= 1 + Number.EPSILON),
      (x) => (x.resources.gpu.samples.trial[0] = 20),
    ),
  );
});

test('a ranked winner requires usable secondary metrics on both trials', (t) => {
  const v = confirmed();
  v.search.objectives = ['speed', 'cpu'];
  v.tradeoffs = { axes: ['speed', 'cpu'], preferred: 'a1' };
  const a = v.attempts[0];
  const cpu = (timing, before = 1, after = 1) => {
    timing.resources.cpu = {
      unit: 'seconds',
      before,
      after,
      ratio: after / before,
      saving: 1 - after / before,
      low: before / after,
      high: before / after,
      noise: 0.005,
      samples: samples(timing.samples.base.length, before, after),
    };
  };
  cpu(a.result.timing);
  cpu(a.previous[0].result.timing);
  const [standalone] = edited(v, (_, w) => delete w.search);
  check(
    t,
    [v, standalone],
    [
      ...edited(
        v,
        (x) => delete x.resources.cpu,
        (_, w, b, p) => delete p.resources.cpu,
        (x) => cpu(x, 0.01, 0.01),
        (_, w, b, p) => cpu(p, 1, 2),
        (x) => x.resources.cpu.samples.control.fill(2),
        (_, w) => (w.tradeoffs.axes = ['speed', 'memory']),
        (_, w) => (w.tradeoffs.axes = w.search.objectives = ['cpu', 'speed']),
        (_, w) => (w.tradeoffs.axes = w.search.objectives = ['speed', 'speed']),
      ),
      ...edited(standalone, (x) => delete x.resources.cpu),
    ],
  );
});

test('the confirmation digest covers files and both measurements beyond 21 runs', (t) => {
  const v = confirmed('speed', 23);
  const a = v.attempts[0];
  a.paths = ['SECRET.js'];
  a.files = { 'SECRET.js': ['a'.repeat(64), 'b'.repeat(64)] };
  bindEvidence(v);
  const stale = edited(
    v,
    (_, w) => delete w.confirmation.evidence,
    (_, w) => (w.confirmation.evidence = 'a'.repeat(64)),
    (_, w, b) => b.paths.push('SECRET2.js'),
    (_, w, b) => (b.files['SECRET.js'][1] = 'c'.repeat(64)),
    // Both outliers leave medians, paired wins and bounds unchanged.
    (x) => (x.samples.trial[0] = 0.99),
    (_, w, b, p) => (p.samples.base[0] = 2.01),
  );
  const updated = stale.slice(-2).map((x) => structuredClone(x));
  updated.forEach(bindEvidence);
  check(t, [v, ...updated], stale, { refresh: false });
});

test('confirmation binds the final trial to the last measured patch, policy and distinct drawn order', (t) => {
  const v = confirmed();
  const resource = confirmed('memory');
  const [pending, rejected] = edited(
    v,
    ...['pending', 'rejected'].map((status) => (_, w) => {
      w.confirmation.status = status;
      delete w.winner;
    }),
  );
  const [delivery, verify] = edited(
    v,
    (_, w, a) => {
      delete w.winner;
      w.delivery = { attempt: a.id, patch: a.patch, operation: 'apply' };
    },
    (_, w, a) => {
      w.action = 'verify';
      w.attempt = a;
      delete w.search;
      delete w.attempts;
    },
  );
  const invalid = [
    ...edited(
      delivery,
      (_, w) => (w.delivery.patch = 'a'.repeat(64)),
      (_, w) => delete w.delivery,
    ),
    ...edited(
      v,
      (_, w) => delete w.confirmation,
      (_, w) => (w.confirmation.status = 'inconclusive'),
      (_, w) => (w.confirmation.attempt = 'SECRET'),
      (_, w) => (w.confirmation.patch = 'a'.repeat(64)),
      (_, w, a) => {
        w.confirmation.patch = a.patch = a.previous[0].patch = 'A'.repeat(64);
      },
      (_, w, a) => delete a.previous,
      (_, w, a) => a.previous.push({ ...a.previous[0], patch: 'b'.repeat(64) }),
      (_, w, a) => (a.previous[0].result.status = 'rejected'),
      (_, w, a) => (a.previous[0].result.level = 'replay'),
      (_, w, a) => {
        delete a.previous[0].result.level;
        delete a.result.level;
      },
      (_, w, a, p) => (p.low = 1),
      (_, w, a, p) => (p.recheck.agrees = false),
      (_, w, a, p) => (p.minGain = 0.01),
      (x, w, a, p) => (p.paired.orderSeed = x.paired.orderSeed),
      (x) => (x.schedule = draw),
      (_, w) => (w.confirmation.runs = 9),
      (x) => (x.extendedFrom = 3),
      (x) => (x.settled = { after: 7, planned: 9 }),
    ),
    ...edited(
      resource,
      (x) => delete x.schedule,
      (x) => (x.schedule.order = 'fixed'),
      (x, w, a, p) => (p.schedule.orderSeed = x.schedule.orderSeed),
      (_, w, a, p) => (p.maxSlowdown = 0.04),
      (_, w, a, p) => (p.resources.memory.low = 1),
      (_, w, a, p) => delete p.recheck,
      (x) => delete x.recheck,
    ),
  ];
  const out = check(t, [v, resource, pending, rejected, delivery, verify], invalid);
  assert.equal(out.match(/confirmation passed/g)?.length, 4);
  assert.equal(out.match(/no declared winner/g)?.length, 3);
});

test('ordinary and confirmed workload keeps cannot rely on explicitly empty observations', (t) => {
  for (const v of [exported(), confirmed()]) {
    v.attempts[0].verifiedAt = '2026-01-01T00:00:00Z';
    const change = (view, fields) => {
      const a = view.attempts[0];
      for (const r of [a.result, a.previous?.[0].result]) {
        if (r) r.observed = { stdout: 'ignored', files: 0, state: 0, ...fields };
      }
    };
    change(v, { files: 1 });
    check(
      t,
      [v],
      edited(
        v,
        (_, w, a) => {
          delete a.result.observed;
          if (a.previous) delete a.previous[0].result.observed;
        },
        ...[{}, { stdout: 'empty' }, { stdout: 'unknown' }, { files: -1 }, { state: '1' }].map(
          (fields) => (_, w) => change(w, fields),
        ),
      ),
    );
  }
});

test('whole commands may have null replay, but confirmed replay needs actual cases in both trials', (t) => {
  const pair = (level, replay) => {
    const v = confirmed();
    const a = v.attempts[0];
    for (const r of [a.result, a.previous[0].result]) {
      r.level = level;
      if (replay !== undefined) r.replay = structuredClone(replay);
    }
    return v;
  };
  const whole = pair('workload', null);
  const counts = { recorded: 2, heldOut: 1, generated: 0, skipped: 0 };
  const provided = { ...counts, adapter: 'command', provided: 2, recorded: 0, heldOut: 0 };
  const targets = [{ source: 'SECRET::f', runtime: 'SECRET::f', counts }];
  const builtIn = { ...counts, targets };
  const replay = pair('replay', builtIn);
  check(
    t,
    [
      whole,
      confirmed(),
      replay,
      pair('replay', provided),
      pair('replay', { ...counts, adapter: 'command' }),
    ],
    [
      pair('replay', null),
      pair('replay', undefined),
      pair('replay', {}),
      pair('replay', { ...provided, provided: 0, generated: 10 }),
      pair('replay', { ...provided, adapter: ' ' }),
      pair('replay', { ...provided, adapter: 1 }),
      pair('replay', { ...provided, provided: -1 }),
      pair('replay', { ...provided, targets }),
      pair('replay', { ...provided, targets: [] }),
      ...edited(
        pair('replay', provided),
        (_, w, a) => (a.additional = [{ focus: { file: 'SECRET', name: 'g' } }]),
      ),
      pair('replay', counts),
      pair('replay', { ...builtIn, heldOut: 3 }),
      pair('replay', { ...builtIn, capture: { tests: 'failed' } }),
      pair('replay', { ...counts, targets: [] }),
      pair('workload', builtIn),
      ...edited(
        whole,
        (_, w, a) => delete a.result.replay,
        (_, w, a) => (a.previous[0].result.replay = builtIn),
      ),
      ...edited(
        replay,
        (_, w, a) => (a.result.replay = null),
        (_, w, a) => (a.previous[0].result.replay = null),
      ),
    ],
  );
});

test('a fresh trial must retain the tests, observations and cases of every replay target', (t) => {
  const v = confirmed();
  const a = v.attempts[0];
  a.focus = { file: 'SECRET.ts', name: 'first' };
  a.runtime = { file: 'SECRET.js', name: 'first' };
  a.additional = [{ focus: { file: 'SECRET.js', name: 'second' } }];
  for (const r of [a.result, a.previous[0].result]) {
    r.level = 'replay';
    r.checks = ['typecheck', 'test'];
    r.testCounts = { runner: 'SECRET', before: 10, after: 11 };
    r.observed = { stdout: 'exact', files: 1, state: 0 };
    const counts = { recorded: 10, heldOut: 3, generated: 20, skipped: 0, mutants: 3, caught: 2 };
    r.replay = {
      ...counts,
      recorded: 20,
      heldOut: 6,
      generated: 40,
      mutants: 6,
      caught: 4,
      capture: { tests: 'passed' },
      targets: [
        { source: 'SECRET.ts::first', runtime: 'SECRET.js::first', counts: { ...counts } },
        { source: 'SECRET.js::second', runtime: 'SECRET.js::second', counts: { ...counts } },
      ],
    };
  }
  // Change both measurements alike, then rebind the digest. Their agreement
  // alone cannot establish that they describe a valid scope or totals.
  const both = (fn) => (_, w, b) => {
    for (const r of [b.result, b.previous[0].result]) fn(r.replay, b);
  };
  check(
    t,
    [v],
    edited(
      v,
      (_, w, b) => b.result.testCounts.after++,
      (_, w, b) => b.result.checks.shift(),
      (_, w, b) => delete b.result.checks,
      (_, w, b) => {
        b.result.replay.targets[0].counts.caught--;
        b.result.replay.caught--;
      },
      both((p) => p.caught++),
      both((p) => {
        p.caught = 2;
        p.targets[0].counts.caught = 0;
      }),
      both((p) => {
        p.caught = 10;
        for (const target of p.targets) target.counts.caught = 5;
      }),
      (_, w, b) => (b.result.observed.stdout = 'ignored'),
      (_, w, b) => b.previous[0].result.observed.files++,
      (_, w, b) => delete b.result.replay,
      (_, w, b) => (b.result.replay.adapter = 'OTHER'),
      (_, w, b) => (b.result.replay.capture.tests = 'omitted'),
      (_, w, b) => b.result.replay.targets.reverse(),
      (_, w, b) => delete b.runtime,
      (_, w, b) => (b.additional = []),
      both((p) => p.targets.reverse()),
      ...['recorded', 'heldOut', 'generated', 'skipped'].map((key) => both((p) => p[key]++)),
      ...['source', 'runtime'].flatMap((key) =>
        ['', null, 'duplicate'].map((id) =>
          both((p, b) => {
            delete b.focus;
            delete b.runtime;
            delete b.additional;
            p.targets[0][key] = id === 'duplicate' ? p.targets[1][key] : id;
          }),
        ),
      ),
      (_, w, b) => {
        b.result.replay.targets[0].counts.generated--;
        b.result.replay.targets[1].counts.generated++;
      },
      (_, w, b) => b.result.replay.targets[1].counts.heldOut--,
    ),
  );
});

test('keeps require the full declared review and nondecreasing test counts on both trials', (t) => {
  const v = confirmed();
  const a = v.attempts[0];
  const plan = {
    checks: 'SECRET.json',
    planHash: 'a'.repeat(64),
    inputs: [],
    steps: [
      { id: 'SECRET1', kind: 'guard' },
      { id: 'SECRET2', kind: 'size' },
    ],
  };
  v.reviewPlan = plan;
  a.reviewPlan = structuredClone(plan);
  v.search.reviewPlan = structuredClone(plan);
  for (const r of [a.result, a.previous[0].result]) {
    r.testCounts = { runner: 'SECRET', before: 10, after: 11 };
    r.suite = {
      status: 'pass',
      exitCode: 0,
      path: plan.checks,
      planHash: plan.planHash,
      results: plan.steps.map((s) => ({ ...s, status: 'pass' })),
    };
    r.suite.results[0].testCounts = { runner: 'SECRET', before: 5, after: 5 };
  }
  const simple = exported();
  check(
    t,
    [v, simple],
    [
      ...edited(simple, (_, w, b) => (b.result.testCounts = { runner: 'SECRET', before: 4, after: 2 })),
      ...edited(
        v,
        (_, w) => delete w.reviewPlan,
        (_, w) => (w.search.reviewPlan.planHash = 'b'.repeat(64)),
        (_, w, b) => b.reviewPlan.inputs.push({ path: 'SECRET', digest: 'SECRET' }),
        (_, w, b) => (b.result.suite.path = 'SECRET'),
        (_, w, b) => (b.result.suite.status = 'preview'),
        (_, w, b) => (b.result.suite.only = 'SECRET1'),
        (_, w, b) => b.result.suite.results.reverse(),
        (_, w, b) => (b.result.suite.results[0].status = 'fail'),
        (_, w, b) => (b.result.suite.results[0].testCounts.after = null),
        (_, w, b) => {
          b.result.suite.results[0].testCounts = { runner: 'SECRET', before: 1, after: 1 };
        },
        (_, w, b) => delete b.result.suite.results[0].testCounts,
        (_, w, b) => (b.previous[0].result.suite.results[0].testCounts.runner = 'different'),
        (_, w, b) => delete b.previous[0].result.suite,
        (_, w, b) => b.previous[0].result.suite.results.pop(),
        (_, w, b) => b.previous[0].result.suite.results[0].testCounts.after--,
        (_, w, b) => (b.previous[0].result.suite.planHash = 'b'.repeat(64)),
      ),
    ],
  );
});
