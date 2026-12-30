import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  compareScans,
  compareSessions,
  headline,
  judge,
  lopsided,
  sample,
  tick,
  upper,
} from '../dist/compare.js';

// A saved session built from sample counts. counts maps a function name to its samples, and one
// sample stands for `size` seconds. The flame holds single-sample stacks, as a real scan does.
function counted(id, clean, counts, { size = 0.0026, extra = {}, flame } = {}) {
  const scan = {
    command: 'node bench.mjs',
    workload: 'adhoc',
    level: 'replay',
    quick: true,
    seconds: clean,
    flame: flame ?? Array.from({ length: 12 }, () => [['(tick)'], size]),
    hot: Object.entries(counts).map(([name, n]) => ({
      symbol: { file: 'a.js', name, line: 1 },
      self: n * size,
      total: n * size,
      known: true,
    })),
    ...extra,
  };
  return {
    id,
    created: '2026-12-' + id.slice(-2) + 'T10:00:00.000Z',
    engine: '5.0.0',
    request: { argv: ['node', 'bench.mjs'] },
    scan,
  };
}
const named = (c) => c.functions.filter((f) => f.change !== 'same').map((f) => [f.id.slice(6), f.change]);
const row = (c, name) => c.functions.find((f) => f.id === 'a.js::' + name);
// Twelve functions of 40, 30, 20, ... samples. The second scan differs by sampling noise alone.
const base = { f0: 80, f1: 60, f2: 45, f3: 30, f4: 22, f5: 16, f6: 12, f7: 9, f8: 7, f9: 6 };
const noise = { f0: 74, f1: 66, f2: 41, f3: 33, f4: 19, f5: 18, f6: 10, f7: 11, f8: 5, f9: 8 };

test('the normal tail and the exact split chance match known values', () => {
  assert.ok(Math.abs(upper(0.025) - 1.959964) < 1e-5);
  assert.ok(Math.abs(upper(0.001) - 3.090232) < 1e-5);
  assert.ok(Math.abs(upper(1e-6) - 4.753424) < 1e-5);
  assert.ok(Math.abs(upper(1e-12) - 7.034484) < 1e-5);
  assert.equal(upper(0.5), 0);
  // 2 × 0.5^10, then the middle of the range, then 2 × (1 + 10 + 45 + 120) / 1024.
  assert.equal(lopsided(0, 10, 0.5), 2 / 1024);
  assert.equal(lopsided(5, 10, 0.5), 1);
  assert.ok(Math.abs(lopsided(3, 10, 0.5) - 352 / 1024) < 1e-12);
  // Ten of ten where only a quarter were expected: nothing else is as unlikely as that.
  assert.ok(Math.abs(lopsided(10, 10, 0.25) - 0.25 ** 10) < 1e-12);
  // Past 20000 samples the normal curve takes over. The two ways must agree where they meet.
  const [exact, curve] = [lopsided(10200, 20000, 0.5), lopsided(10201, 20001, 0.5)];
  assert.ok(Math.abs(exact - curve) < 5e-4 && exact < 0.01, exact + ' ' + curve);
});

test('the decision rule at its boundaries', () => {
  // With no other function to count, a split of 0 against m samples has a chance of 2 × 0.5^m.
  // The allowance is 0.001 shared by the functions looked at, so with ten of them the chance
  // must be 0.0001 or less: 14 samples give 0.00012 and 15 give 0.000061.
  assert.equal(judge(0, 14, 1, 10).told, false);
  assert.equal(judge(0, 15, 1, 10).told, true);
  // One function alone needs the chance to be 0.001 or less: 10 samples give 0.00195 and 11 give 0.00098.
  assert.equal(judge(0, 10, 1, 1).told, false);
  assert.equal(judge(0, 11, 1, 1).told, true);
  // A hundred functions looked at: 17 samples give 0.000015 and 18 give 0.0000076, against 0.00001.
  assert.equal(judge(0, 17, 1, 100).told, false);
  assert.equal(judge(0, 18, 1, 100).told, true);
  // The same split in the other direction is the same evidence.
  assert.deepEqual([judge(15, 0, 1, 10).told, judge(15, 0, 1, 10).direction], [true, -1]);
  assert.deepEqual([judge(0, 15, 1, 10).told, judge(0, 15, 1, 10).direction], [true, 1]);
  assert.equal(judge(15, 0, 1, 10).z, judge(0, 15, 1, 10).z);
  // Extra noise divides the evidence. 15 against 0 no longer passes with twice the noise. 40 does.
  assert.equal(judge(0, 15, 1, 10, 2).told, false);
  assert.equal(judge(0, 40, 1, 10, 2).told, true);
  // Noise below 1 is not credited: sampling alone is the least there is.
  assert.equal(judge(0, 14, 1, 10, 0.1).told, false);
  // A function with one or two samples is never told apart, nor is any with fewer than 5.
  for (const [a, b] of [
    [0, 1],
    [0, 2],
    [0, 4],
    [1, 3],
    [4, 0],
  ])
    assert.equal(judge(a, b, 1, 1).told, false, a + ' against ' + b);
  // 5 samples can pass when the runs differ a lot in length. Here 5 of 5 fall where only 2% were expected.
  assert.equal(judge(0, 5, 0.02, 1).told, true);
  // Equal readings have no direction. Growth moves the line: 10 samples where the run grew 4 times
  // is a fall, not a rise.
  assert.equal(judge(10, 10, 1, 5).direction, 0);
  assert.equal(judge(10, 10, 4, 5).direction, -1);
  assert.equal(judge(10, 10, 0.25, 5).direction, 1);
  // Large counts: 500 more than expected in 60 000 is 2.0 standard deviations. 1500 more is 6.0.
  assert.equal(judge(30000, 30500, 1, 10).told, false);
  assert.equal(judge(30000, 31500, 1, 10).told, true);
});

test('the size of one sample is read from the lighter stacks of the scan', () => {
  const scan = (weights, hot = []) => ({ scan: { flame: weights.map((w) => [['x'], w]), hot } });
  // Single samples of 2.6 ms, doubles and a few stray fractions from a pause.
  const real = [
    0.0001, 0.0002, 0.0008, 0.0026, 0.0026, 0.0026, 0.0027, 0.0052, 0.0052, 0.0078, 0.012, 0.03,
  ];
  assert.equal(tick(scan(real)), 0.0026);
  // Stacks of many samples alone do not make a sample longer than any probe takes.
  assert.equal(tick(scan([2, 3, 4, 5, 6, 7, 8, 9, 10])), 0.05);
  // Dust alone does not make it shorter than a thousandth of a second.
  assert.equal(tick(scan([1e-6, 1e-6, 1e-6, 1e-6, 1e-6, 1e-6, 1e-6, 1e-6, 1e-6])), 0.001);
  // No stacks at all: the function times stand in.
  const few = scan([0.01], [{ self: 0.0026 }, { self: 0.0026 }, { self: 0.0052 }, { self: 0.02 }]);
  assert.equal(tick(few), 0.0026);
  assert.equal(tick({ scan: { hot: [] } }), 0.05);
});

test('a scan with few distinct stacks is read at the size of its single samples', () => {
  const scan = (weights) => ({ scan: { flame: weights.map((w) => [['x'], w]), hot: [] } });
  // Real scans of a program with two functions: five stacks, three of them single samples. The
  // function times (2.30 s and 0.04 s) used to stand in and gave 39 ms for one sample.
  assert.equal(tick(scan([0.0025, 0.0025, 0.0026, 0.0388, 2.3016])), 0.0025);
  // Four stacks, two of them single samples.
  assert.equal(tick(scan([0.0026, 0.0026, 0.0337, 2.2624])), 0.0026);
  // A stray fraction before the single samples is alone, so it sets nothing.
  assert.equal(tick(scan([0.0003, 0.0025, 0.0026, 0.0388, 2.3])), 0.0026);
  // Fewer than a third of the stacks are single samples. The lower third used to land on the doubles
  // and read 5 ms. These are the weights of a Python parser: 20 single samples, 30 doubles, 15
  // triples and a few long stacks. The single samples are the lightest group that agrees.
  const lattice = [
    ...Array.from({ length: 20 }, (_, i) => 0.0021 + i * 0.00003),
    ...Array.from({ length: 30 }, (_, i) => 0.0048 + i * 0.00004),
    ...Array.from({ length: 15 }, (_, i) => 0.0075 + i * 0.0001),
    0.05,
    0.2,
    1.1,
  ];
  assert.ok(Math.abs(tick(scan(lattice)) - 0.0024) < 1e-4);
  // Three stacks of about 1.1 ms below 60 single samples of 2.1 to 2.5 ms, with a little dust under
  // them, as in a scan of luxon (117 stacks). They agree with each other, but they are a handful
  // next to the single samples, and the size is not 1.1 ms.
  const strays = [
    0.00001,
    0.00001,
    0.00002,
    0.00003,
    0.0001,
    0.00023,
    0.00108,
    0.00115,
    0.00123,
    ...Array.from({ length: 60 }, (_, i) => 0.00207 + i * 0.00001),
    ...Array.from({ length: 20 }, (_, i) => 0.0049 + i * 0.00004),
  ];
  assert.ok(Math.abs(tick(scan(strays)) - 0.0024) < 1e-4, String(tick(scan(strays))));
  // Stacks that do not agree with each other say nothing about one sample. The longest sample
  // any probe takes is the most it is held to.
  assert.equal(tick(scan([0.01, 0.05, 0.2, 1, 3])), 0.05);
  assert.equal(tick(scan([2.3])), 0.05);
  assert.equal(tick(scan([])), 0.05);
});

test('a program of two functions: six times the work in the small one is named, the same code is not', () => {
  // The numbers of the scans behind it: parse() takes 2.3 s and render() 15 samples, then 90.
  // One sample is 2.5 ms, and the profile has five stacks.
  const size = 0.0025;
  const scan = (id, clean, parse, render) => {
    const s = counted(id, clean, { parse, render }, { size });
    s.scan.flame = [
      [['parse'], parse * size],
      [['render'], render * size],
      [['boot', 'a'], size],
      [['boot', 'b'], size],
      [['boot', 'c'], size * 1.04],
    ];
    return s;
  };
  const before = ['day-01', 'day-02', 'day-03'].map((id, i) =>
    scan(id, 2.3 + i * 0.05, 920 - i * 10, 15 + i),
  );
  const after = ['day-04', 'day-05', 'day-06'].map((id, i) =>
    scan(id, 2.4 + i * 0.05, 890 + i * 10, 90 + i * 3),
  );
  const c = compareScans(before, after);
  assert.deepEqual(named(c), [['render', 'slower']]);
  // The sample size is 2.5 ms, not the 40 to 50 ms the function times used to give.
  assert.ok(Math.abs(c.evidence.sample - 0.0025) < 1e-4, String(c.evidence.sample));
  assert.equal(row(c, 'render').samples.join(), '48,279');
  assert.ok(c.evidence.samples.before > 2700);
  // The whole run moved +5%: under the floor, and still not stated.
  assert.equal(c.total.verdict, 'unclear');
  // The same code on both sides, with the machine's usual spread of 1% to 3% in each function: nothing.
  const calm = ['day-04', 'day-05', 'day-06'].map((id, i) =>
    scan(id, 2.3 + i * 0.02, 930 - i * 12, 14 + i),
  );
  const same = compareScans(before, calm);
  assert.deepEqual(named(same), []);
  assert.equal(same.total.verdict, 'unclear');
  // One scan each: 15 samples against 90 is also certain.
  assert.deepEqual(named(compareScans(before[0], after[0])), [['render', 'slower']]);
  // A scan of three stacks has one single sample, and no group that agrees: alone it reads 37 ms for
  // one sample. Next to scans that show 2.5 ms it takes that size, which is the machine's.
  const lone = (id, parse, render) => {
    const s = scan(id, 2.3, parse, render);
    s.scan.flame = [
      [['parse'], parse * size],
      [['render'], render * size],
      [['boot'], size],
    ];
    return s;
  };
  assert.equal(sample(lone('day-07', 920, 15)), undefined);
  assert.ok(Math.abs(tick(lone('day-07', 920, 15)) - 15 * size) < 1e-9);
  assert.equal(tick(lone('day-07', 920, 15), 0.0026), 0.0026);
  const odd = compareScans([lone('day-01', 920, 15), ...before.slice(1)], after);
  assert.deepEqual(named(odd), [['render', 'slower']]);
  assert.ok(Math.abs(odd.evidence.sample - 0.00255) < 1e-4, String(odd.evidence.sample));
  // Alone, with no scan to borrow from, the two single-sample scans have no size and the comparison
  // stays cautious: it reads 37 ms for a sample and names nothing.
  assert.deepEqual(named(compareScans(lone('day-01', 920, 15), lone('day-02', 890, 90))), []);
  // A renamed function is gone and new, with the same strength of evidence. Four stacks, two of
  // them single samples, as in a small Python program.
  const stacks = (counts) => [
    ...Object.entries(counts).map(([name, n]) => [[name], n * size]),
    [['x'], size],
    [['y'], size],
  ];
  const old = counted(
    'day-01',
    0.5,
    { legacy: 140, summarize: 30 },
    { size, flame: stacks({ legacy: 140, summarize: 30 }) },
  );
  const renamed = counted(
    'day-02',
    0.25,
    { fast: 55, summarize: 30 },
    { size, flame: stacks({ fast: 55, summarize: 30 }) },
  );
  assert.deepEqual(named(compareScans(old, renamed)), [
    ['legacy', 'gone'],
    ['fast', 'new'],
  ]);
});

test('a function that did not change is not called faster because another one made the run grow', () => {
  // Two functions: parse is 98% of the run and unchanged, render went from 12 samples to 326 and
  // took the whole run up by 30%. Measured on a program that runs parse for 2.2 s. The yardstick
  // for "did it move with the run" came from the totals, so the run's growth was parse's yardstick
  // too: its 851 samples against 806 read as far below the +31% of the run, and it was named faster.
  const size = 0.0026;
  const first = counted('day-01', 2.25, { parse: 851, render: 12 }, { size });
  const second = counted('day-02', 2.94, { parse: 806, render: 326 }, { size });
  const c = compareScans(first, second);
  assert.deepEqual(named(c), [['render', 'slower']]);
  assert.equal(row(c, 'parse').change, 'same');
  // The run grew by 30% by the clean run and the profile, and the function that did it is named.
  assert.equal(c.total.verdict, 'slower');
  // The same in the other direction: render fell, parse did not move.
  const reversed = compareScans(second, first);
  assert.deepEqual(named(reversed), [['render', 'faster']]);
  // Two functions that did change, each against the part that did not: both are named.
  const three = compareScans(
    counted('day-01', 3, { a: 800, b: 60, c: 40, d: 250 }, { size }),
    counted('day-02', 4, { a: 790, b: 260, c: 0, d: 255 }, { size }),
  );
  assert.deepEqual(named(three), [
    ['b', 'slower'],
    ['c', 'gone'],
  ]);
});

test('a function that was renamed does not make the ones that stayed look slower', () => {
  // legacy_pass is gone and fast_pass, half its cost, is new. summarize was not touched. The scans
  // after the change ran on a machine 2.5 times as busy, three scans a side. The growth of the
  // whole run (0.54 with the busy machine in it) is not how the machine moved: most of it is the
  // function that went away. Read from the totals, summarize at 2.5 times its samples was far
  // above the run and was called slower.
  const side = (day, clean, counts) =>
    [1, 2, 3].map((i) => counted('day-' + day + i, clean, counts, { extra: { quick: true } }));
  const c = compareScans(
    side(0, 0.6, { legacy_pass: 150, summarize: 60 }),
    side(1, 1.0, { fast_pass: 188, summarize: 150 }),
  );
  assert.deepEqual(
    c.functions.map((f) => [f.id.slice(6), f.change]),
    [
      ['fast_pass', 'new'],
      ['legacy_pass', 'gone'],
      ['summarize', 'same'],
    ],
  );
  assert.deepEqual(row(c, 'summarize').samples, [180, 450]);
  // The same on a machine that got faster, and with one scan a side.
  const quick = compareScans(
    counted('day-01', 0.6, { legacy_pass: 150, summarize: 60 }),
    counted('day-02', 0.2, { fast_pass: 30, summarize: 24 }),
  );
  assert.deepEqual(named(quick), [
    ['legacy_pass', 'gone'],
    ['fast_pass', 'new'],
  ]);
  // A function that stayed and did change is still named, against the others that stayed.
  const real = compareScans(
    side(0, 0.9, { legacy_pass: 150, summarize: 60, load: 200, render: 90 }),
    side(1, 1.4, { fast_pass: 188, summarize: 150, load: 500, render: 520 }),
  );
  assert.deepEqual(
    real.functions.map((f) => [f.id.slice(6), f.change]),
    [
      ['render', 'slower'],
      ['fast_pass', 'new'],
      ['legacy_pass', 'gone'],
      ['load', 'same'],
      ['summarize', 'same'],
    ],
  );
  // With no function on both sides there is nothing else to read the machine from, and the whole
  // run stays the yardstick.
  const apart = compareScans(counted('day-01', 0.6, { old: 150 }), counted('day-02', 0.6, { fresh: 150 }));
  assert.deepEqual(named(apart), [
    ['fresh', 'new'],
    ['old', 'gone'],
  ]);
});

test('a scan that says how far apart its samples were is counted at that spacing', () => {
  // A quiet Python run has three stacks: two functions and one stray sample. No two stacks agree,
  // so the stacks cannot show the size of a sample. Both sides are like that here. Without the
  // spacing the profiler measured, a sample was taken to be 50 ms, the 150 samples of a function
  // became 8, and a function that was plainly gone read as "same".
  const quiet = (id, counts, interval) =>
    counted(id, 0.6, counts, {
      flame: [
        [['run', 'heavy'], 0.39],
        [['run', 'light'], 0.156],
        [['boot'], 0.0021],
      ],
      extra: interval ? { interval } : {},
    });
  const before = { legacy_pass: 150, summarize: 60 };
  const after = { fast_pass: 75, summarize: 60 };
  assert.equal(sample(quiet('day-01', before)), undefined);
  assert.equal(tick(quiet('day-01', before)), 0.05);
  assert.equal(tick(quiet('day-01', before, 0.0026)), 0.0026);
  const blind = compareScans(quiet('day-01', before), quiet('day-02', after));
  assert.deepEqual(named(blind), []);
  const c = compareScans(quiet('day-01', before, 0.0026), quiet('day-02', after, 0.0026));
  assert.deepEqual(named(c), [
    ['legacy_pass', 'gone'],
    ['fast_pass', 'new'],
  ]);
  assert.equal(row(c, 'summarize').change, 'same');
  assert.deepEqual(row(c, 'legacy_pass').samples, [150, 0]);
  // A spacing finer than the stacks show never raises the count: the larger of the two is used.
  const stacks = Array.from({ length: 12 }, () => [['(tick)'], 0.0026]);
  assert.equal(
    tick(counted('day-01', 0.6, before, { flame: stacks, extra: { interval: 0.0005 } })),
    0.0026,
  );
  assert.equal(tick(counted('day-01', 0.6, before, { flame: stacks, extra: { interval: 0.004 } })), 0.004);
  // A spacing that is no number of seconds is not used.
  for (const bad of [0, -1, Number.NaN])
    assert.equal(tick(counted('day-01', 0.6, before, { flame: stacks, extra: { interval: bad } })), 0.0026);
});

test('two scans of the same code name nothing and say what they could not tell', () => {
  const c = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.31, noise));
  assert.deepEqual(named(c), []);
  assert.equal(c.total.verdict, 'unclear');
  assert.equal(c.focus, undefined);
  assert.deepEqual(c.evidence.samples, { before: 287, after: 285 });
  assert.equal(c.evidence.untold, 10);
  assert.equal(c.evidence.looked, 10);
  assert.ok(c.notes.includes('10 functions moved less than this comparison can tell apart.'));
  assert.match(headline(c), /^Total 300\.0 ms → 310\.0 ms · \+3\.3%, cannot tell$/);
  // The seconds of every row are still there to read.
  assert.equal(row(c, 'f0').samples.join(), '80,74');
  // The same data, with the second scan on a machine twice as busy: every function takes twice the
  // samples. The run is 100% longer and still nothing is named.
  const busy = Object.fromEntries(Object.entries(noise).map(([k, v]) => [k, v * 2]));
  const slow = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.6, busy));
  assert.deepEqual(named(slow), []);
  assert.equal(slow.total.verdict, 'unclear');
  assert.match(headline(slow), /\+100\.0%, cannot tell$/);
  assert.ok(slow.notes.some((note) => /not called faster or slower/.test(note)));
});

test('a function is named when its samples moved beyond sampling and the others did not', () => {
  // f1 more than doubled while the others stayed where they were.
  const after = { ...noise, f1: 150 };
  const c = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.4, after));
  assert.deepEqual(named(c), [['f1', 'slower']]);
  assert.equal(c.focus, 'a.js::f1');
  assert.equal(row(c, 'f1').samples.join(), '60,150');
  // The others lost share only because f1 grew. They are not called faster.
  assert.equal(row(c, 'f0').change, 'same');
  // Half as many samples for the same change is not enough.
  const small = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.33, { ...noise, f1: 90 }));
  assert.deepEqual(named(small), []);
  // The reverse: f0 fell to a quarter.
  const fell = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.2, { ...noise, f0: 20 }));
  assert.deepEqual(named(fell), [['f0', 'faster']]);
});

test('new and gone need as many samples as any other claim', () => {
  const at = (n) =>
    compareScans(counted('day-01', 0.3, base), counted('day-02', 0.3, { ...noise, fresh: n }));
  // One sample, two, ten, even twenty-four: not new. With eleven functions looked at and the
  // assumed noise of 2, 25 are.
  for (const n of [1, 2, 5, 10, 24]) assert.deepEqual(named(at(n)), [], n + ' samples');
  assert.equal(row(at(24), 'fresh').change, 'same');
  for (const n of [25, 40]) assert.deepEqual(named(at(n)), [['fresh', 'new']], n + ' samples');
  // The same in the other direction.
  const lost = (n) =>
    compareScans(counted('day-01', 0.3, { ...base, old: n }), counted('day-02', 0.3, noise));
  // The run before was longer by those samples, so 26 are needed here.
  for (const n of [1, 3, 25]) assert.deepEqual(named(lost(n)), [], n + ' samples');
  for (const n of [26, 40]) assert.deepEqual(named(lost(n)), [['old', 'gone']], n + ' samples');
});

test('the old thresholds still hold back a change the samples would allow', () => {
  const run = (id, work) => counted(id, 100, { work, rest: 100000 });
  // 40 000 samples to 41 000 is certain by the samples. It is 2.5% of the function: under the 5% bar.
  assert.equal(row(compareScans(run('day-01', 40000), run('day-02', 41000)), 'work').change, 'same');
  assert.equal(row(compareScans(run('day-01', 40000), run('day-02', 44000)), 'work').change, 'slower');
  // 1000 to 1300 samples is 30% of the function and certain. But 0.78 s on a 100 s run is under 1%.
  const small = compareScans(run('day-01', 1000), run('day-02', 1300));
  assert.equal(row(small, 'work').change, 'same');
  assert.equal(row(small, 'work').delta, 0.78);
  assert.equal(row(compareScans(run('day-01', 1000), run('day-02', 1600)), 'work').change, 'slower');
  // A function that grew by the same factor as the rest of the run is not beyond it.
  const busy = compareScans(
    counted('day-01', 100, { work: 5000, rest: 5000 }),
    counted('day-02', 150, { work: 7500, rest: 7500 }),
  );
  assert.deepEqual(named(busy), []);
  assert.equal(row(busy, 'work').beyond, 0);
});

test('the total is stated only beyond the floor, from both readings and with a function that agrees', () => {
  const slower = { ...noise, f1: 150 };
  // Clean 0.3 s to 0.4 s: +33%. The profile grew by 31%. f1 agrees. Stated.
  const stated = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.4, slower));
  assert.equal(stated.total.verdict, 'slower');
  assert.match(headline(stated), /33\.3% slower$/);
  // The same functions but the clean run grew by 20%: below the floor of 25%.
  const near = compareScans(counted('day-01', 0.3, base), counted('day-02', 0.36, slower));
  assert.equal(near.total.verdict, 'unclear');
  assert.deepEqual(named(near), [['f1', 'slower']]);
  // Exactly 25% is not beyond the floor. A hair more is.
  assert.equal(
    compareScans(counted('day-01', 0.4, base), counted('day-02', 0.5, slower)).total.verdict,
    'unclear',
  );
  assert.equal(
    compareScans(counted('day-01', 0.4, base), counted('day-02', 0.5001, slower)).total.verdict,
    'slower',
  );
  // The total fell by 40% while f1 got slower: the machine, not the code. Not stated.
  const opposite = compareScans(counted('day-01', 0.4, base), counted('day-02', 0.24, slower));
  assert.equal(opposite.total.verdict, 'unclear');
  assert.deepEqual(named(opposite), [['f1', 'slower']]);
  // A faster total with a function that got faster is stated too.
  const faster = compareScans(
    counted('day-01', 0.4, base),
    counted('day-02', 0.24, { ...noise, f0: 20, f1: 44 }),
  );
  assert.equal(faster.total.verdict, 'faster');
  assert.match(headline(faster), /40\.0% faster$/);
  // A clean run that doubled with a profile that did not: one of them met a busy machine.
  const apart = compareScans(counted('day-01', 0.4, base), counted('day-02', 0.8, noise));
  assert.equal(apart.total.verdict, 'unclear');
  assert.ok(
    apart.notes.some((note) => /clean runs differ by \+100\.0% but the profiled runs by -0\.7%/.test(note)),
  );
  // No function times at all: one run each cannot show it.
  const bare = (id, clean) => counted(id, clean, {}, { extra: { level: 'workload' } });
  const totals = compareScans(bare('day-01', 1), bare('day-02', 3));
  assert.deepEqual([totals.total.verdict, totals.functions.length], ['unclear', 0]);
});

test('the strict total floor holds across time scales, directions and repeated scans', () => {
  for (const seconds of [0.4, 1.2, 2, 8]) {
    const before = counted('day-01', seconds, base);
    const after = counted('day-02', seconds * 1.25, { ...noise, f1: 150 });
    for (const [a, b] of [
      [before, after],
      [after, before],
    ]) {
      assert.equal(compareScans(a, b).total.verdict, 'unclear');
      assert.equal(
        compareScans([a, { ...a, id: 'day-03' }], [b, { ...b, id: 'day-04' }]).total.verdict,
        'unclear',
      );
    }
    after.scan.seconds += 0.0001;
    assert.equal(compareScans(before, after).total.verdict, 'slower');
  }
});

test('a change in sampled self time cannot override a contradictory profile duration', () => {
  const before = counted('day-01', 0.3, base, { extra: { profileSeconds: 1.5 } });
  const after = (profileSeconds) =>
    counted('day-02', 0.4, { ...noise, f1: 150 }, { extra: { profileSeconds } });
  for (const seconds of [1, 1.5, 1.875, undefined, 0, '2', Infinity]) {
    const result = compareScans(before, after(seconds));
    assert.deepEqual(named(result), [['f1', 'slower']]);
    assert.equal(result.total.verdict, 'unclear');
    assert.match(result.notes.join('\n'), /elapsed times recorded during profiling/);
    assert.equal(compareScans(after(seconds), before).total.verdict, 'unclear');
  }
  assert.equal(compareScans(before, after(2)).total.verdict, 'slower');
  assert.equal(compareScans(after(2), before).total.verdict, 'faster');
});

test('scans added up give more samples and a floor from their own spread', () => {
  const side = (ids, clean, counts) => ids.map((id, i) => counted(id, clean[i], counts));
  // 35 samples against none in one scan each is a doubt. Four scans each make the same function certain.
  const mild = { ...noise, f9: 30 };
  assert.deepEqual(named(compareScans(counted('day-01', 0.3, base), counted('day-02', 0.3, mild))), []);
  const four = compareScans(
    side(['day-01', 'day-02', 'day-03', 'day-04'], [0.3, 0.3, 0.3, 0.3], base),
    side(['day-05', 'day-06', 'day-07', 'day-08'], [0.3, 0.3, 0.3, 0.3], mild),
  );
  assert.deepEqual(named(four), [['f9', 'slower']]);
  assert.deepEqual(four.before.sessions, ['day-01', 'day-02', 'day-03', 'day-04']);
  assert.equal(four.before.session, 'day-04');
  assert.equal(four.after.session, 'day-08');
  assert.equal(row(four, 'f9').samples.join(), '24,120');
  // Seconds per scan stay comparable: the mean of the scans.
  assert.ok(Math.abs(row(four, 'f9').after - 30 * 0.0026) < 1e-9);
  assert.ok(four.notes.at(-1).startsWith('4 scans before and 4 after are added up.'));
  // Their own spread raises the floor of the total: clean runs of 0.3 and 0.5 on each side. The
  // same function is named, and the same total is not stated.
  const wide = compareScans(
    side(['day-01', 'day-02', 'day-03'], [0.3, 0.5, 0.3], base),
    side(['day-04', 'day-05', 'day-06'], [0.5, 0.9, 0.5], { ...noise, f1: 150 }),
  );
  assert.deepEqual(named(wide), [['f1', 'slower']]);
  assert.equal(wide.total.verdict, 'unclear');
  // Quiet scans leave the floor where one run each puts it, so 40% is stated.
  const quiet = compareScans(
    side(['day-01', 'day-02', 'day-03', 'day-04'], [0.3, 0.301, 0.299, 0.3], base),
    side(['day-05', 'day-06', 'day-07', 'day-08'], [0.42, 0.421, 0.419, 0.42], { ...noise, f1: 150 }),
  );
  assert.equal(quiet.total.verdict, 'slower');
  // Scans that agree with each other do not make a total of the same code stated: no function moved.
  const calm = compareScans(
    side(['day-01', 'day-02', 'day-03', 'day-04'], [0.3, 0.301, 0.299, 0.3], base),
    side(['day-05', 'day-06', 'day-07', 'day-08'], [0.42, 0.421, 0.419, 0.42], noise),
  );
  assert.deepEqual([named(calm), calm.total.verdict], [[], 'unclear']);
  // Commands must match across all of them.
  const other = counted('day-09', 0.3, base, { extra: { command: 'node other.mjs' } });
  assert.throws(
    () => compareScans([counted('day-01', 0.3, base), other], counted('day-02', 0.3, base)),
    /different commands/,
  );
});

test('a borrowed sample period respects the spacing of the scan that supplied it', () => {
  // The stacks suggest 1 ms but the profiler measured 5 ms. The second
  // scan has no single-sample group and needs to borrow a period.
  const before = counted(
    'day-01',
    1,
    { steady: 200 },
    {
      size: 0.005,
      extra: { interval: 0.005 },
      flame: Array.from({ length: 12 }, () => [['boot'], 0.001]),
    },
  );
  const after = counted('day-02', 1, { steady: 200, fresh: 18 }, { size: 0.005, flame: [] });
  assert.equal(sample(after), undefined);
  assert.equal(tick(before), 0.005);
  const result = compareScans(before, after);
  assert.deepEqual(named(result), []);
  assert.deepEqual(row(result, 'fresh').samples, [0, 18]);
  assert.deepEqual(result.evidence.samples, { before: 200, after: 218 });
});

test('a different result in a measured run cannot support a function or total verdict', () => {
  const before = counted('day-01', 0.3, base);
  const slower = (stdoutChecks) =>
    counted('day-02', 0.4, { ...noise, f1: 150 }, { extra: { stdoutChecks } });
  // Calls are counted in a separate run. A failed census does not affect self times.
  const valid = compareScans(before, slower({ profile: true, census: false }));
  assert.equal(valid.total.verdict, 'slower');
  for (const phase of ['baseline', 'profile']) {
    const changed = slower({ [phase]: false });
    const third = counted('day-03', 0.3, base);
    for (const result of [compareScans(before, changed), compareScans(before, [third, changed], true)]) {
      assert.equal(result.total.verdict, 'unclear');
      assert.equal(result.comparable, false);
      assert.deepEqual(result.functions, []);
      assert.equal(result.focus, undefined);
      assert.equal(result.profiled, undefined);
      assert.equal(result.evidence, undefined);
      assert.match(result.notes.join('\n'), /output.*day-02.*only.*totals/i);
    }
    assert.equal(compareScans(before, changed).total.ratio, valid.total.ratio);
  }
});

test('a missing profile in a pool is not a measurement of zero seconds', () => {
  const before = counted('day-01', 0.3, base);
  const absent = counted('day-02', 0.3, { caller: 0 });
  const after = counted('day-03', 0.4, { ...noise, f1: 150 });
  for (const result of [compareScans([before, absent], after), compareScans(after, [before, absent])]) {
    assert.deepEqual(result.functions, []);
    assert.equal(result.total.verdict, 'unclear');
    assert.equal(result.evidence, undefined);
    assert.match(result.notes.join('\n'), /no function times.*Only the totals/);
  }
});

test('named workloads with identical executable paths still need matching Cargo builds', () => {
  const job = (id, cargoTarget) => ({
    ...counted(
      id,
      1,
      {},
      {
        extra: {
          level: 'workload',
          command: 'target/release/job',
          profileArgv: ['target/release/job'],
          workload: 'job',
          cargoTarget,
        },
      },
    ),
    request: { workload: 'job' },
  });
  const first = job('day-01', { package: 'first' });
  const same = job('day-02', { package: 'first' });
  const second = job('day-03', { package: 'second' });
  const manifest = job('day-04', { package: 'first', manifest: 'other/Cargo.toml' });
  const built = job('day-05', { package: 'first', buildHash: 'abc' });
  const changed = job('day-06', { package: 'first', buildHash: 'def' });
  assert.doesNotThrow(() => compareScans(first, same));
  assert.throws(() => compareScans(first, second), /different Cargo targets/);
  assert.throws(() => compareScans([first, manifest], same), /different Cargo targets/);
  assert.throws(() => compareScans(first, built), /missing Cargo build information/);
  assert.throws(() => compareScans(built, changed), /different Cargo build commands/);
  assert.ok(compareScans(built, changed, true).notes.some((note) => note.includes('--force')));
  const scans = [second, same, first];
  const store = { list: () => scans.map((s) => s.id), load: (id) => scans.find((s) => s.id === id) };
  assert.equal(compareSessions(store, { before: first.id }).after.session, same.id);
});

test('IDs separated by commas name several scans of a side', () => {
  const all = [1, 2, 3, 4, 5].map((n) => counted('day-0' + n, 0.3, n < 3 ? base : noise));
  const other = counted('day-06', 0.3, base, { extra: { command: 'node other.mjs' } });
  const sessions = [other, ...all.toReversed()];
  const store = {
    list: () => sessions.map((s) => s.id),
    load(id) {
      const found = sessions.find((s) => s.id === id);
      if (!found) throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
      return found;
    },
  };
  const c = compareSessions(store, { before: 'day-01,day-02', after: 'day-03,day-04,day-05' });
  assert.deepEqual(
    [c.before.sessions, c.after.sessions],
    [
      ['day-01', 'day-02'],
      ['day-03', 'day-04', 'day-05'],
    ],
  );
  // One list alone is paired with the newest other scan of that command.
  const lone = compareSessions(store, { before: 'day-01,day-02' });
  assert.deepEqual([lone.before.sessions, lone.after.session], [['day-01', 'day-02'], 'day-05']);
  const newer = compareSessions(store, { after: 'day-04,day-05' });
  assert.deepEqual([newer.after.sessions, newer.before.session], [['day-04', 'day-05'], 'day-03']);
  // A list with one ID is that one scan.
  assert.equal(compareSessions(store, { before: 'day-01,', after: 'day-02' }).before.sessions, undefined);
  assert.throws(
    () => compareSessions(store, { before: 'day-01,day-02', after: 'day-02,day-03' }),
    /^Error: Session day-02 is on both sides\. Give each session to BEFORE or to AFTER, not both\.$/,
  );
  assert.throws(
    () => compareSessions(store, { before: 'day-01,nope', after: 'day-03' }),
    /No session nope/,
  );
  assert.throws(
    () => compareSessions(store, { before: 'day-01,day-06', after: 'day-03' }),
    /different commands/,
  );
  const many = Array.from({ length: 17 }, (_, i) => 'day-' + (i + 10)).join();
  assert.throws(() => compareSessions(store, { before: many, after: 'day-03' }), /at most 16 scans/);
});
