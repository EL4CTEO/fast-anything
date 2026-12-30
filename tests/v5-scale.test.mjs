import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { stripVTControlCharacters } from 'node:util';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import {
  fit,
  growthLabel,
  scaleReport,
  scaleRequest,
  scaleSummary,
  shortName,
  withSize,
} from '../dist/scale.js';
import { guide } from '../dist/guidance.js';
import { compact } from '../dist/compact.js';
import { render } from '../dist/ui.js';
import { helpData } from '../dist/help.js';

const cli = resolve('dist/cli.js');
const four = [2000, 4000, 8000, 16000];
const six = [1000, 2000, 4000, 8000, 16000, 32000];
const series = (sizes, cost) => sizes.map((n) => cost(n) * 1e-9);
const close = (actual, expected, margin = 1e-9) =>
  assert.ok(Math.abs(actual - expected) <= margin, actual + ' is not within ' + margin + ' of ' + expected);

function fixture(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa-scale-'));
  const root = join(box, 'sample app');
  const home = join(box, 'home');
  mkdirSync(root);
  t.after(() => rmSync(box, { force: true, recursive: true, maxRetries: 5 }));
  const env = { ...process.env, FAST_ANYTHING_HOME: home };
  return {
    root,
    home,
    env,
    run: (...argv) =>
      spawnSync(process.execPath, [cli, '--cwd', root, ...argv], {
        encoding: 'utf8',
        env,
        timeout: 120000,
        windowsHide: true,
      }),
  };
}

test('exact power laws give their exponent, a narrow range around it and the plain label', () => {
  for (const [cost, exponent, label] of [
    [() => 5e6, 0, 'flat'],
    [(n) => Math.sqrt(n) * 1e5, 0.5, 'sublinear'],
    [(n) => n * 900, 1, 'linear'],
    [(n) => n ** 1.5 * 40, 1.5, 'between linear and quadratic'],
    [(n) => n * n, 2, 'quadratic'],
    [(n) => n ** 2.4 / 10, 2.4, 'between quadratic and cubic'],
    [(n) => n ** 3 / 1e4, 3, 'cubic or worse'],
  ]) {
    for (const sizes of [four, six, [100, 1000, 10000]]) {
      const found = fit(sizes, series(sizes, cost));
      close(found.exponent, exponent);
      // Without scatter the range is the noise that is assumed for every time, the same on both sides.
      close(found.exponent - found.low, found.high - found.exponent);
      assert.ok(found.high - found.low > 0 && found.high - found.low < 0.3, JSON.stringify(found));
      assert.equal(found.label, label);
    }
  }
});

test('n log n reads a little above linear, by an amount that depends on the sizes', () => {
  const cost = (n) => n * Math.log2(n) * 50;
  // At thousands of items the local slope is 1 + 1/ln(n), about 1.1. That is inside the linear band.
  const large = fit(four, series(four, cost));
  assert.ok(large.exponent > 1.09 && large.exponent < 1.14, String(large.exponent));
  assert.ok(large.low < 1.09 && large.high > 1.14);
  assert.equal(large.label, 'linear');
  const small = [16, 64, 256, 1024];
  const early = fit(small, series(small, cost));
  assert.ok(early.exponent > 1.15 && early.exponent < 1.4, String(early.exponent));
  assert.equal(early.label, 'between linear and quadratic');
});

test('a label follows the middle exponent, as in the table of docs/scale.md', () => {
  // The table in the docs is the rule. Read it, so that it cannot drift from the code.
  const rows = readFileSync(resolve('docs', 'scale.md'), 'utf8')
    .split('\n')
    .filter((line) => /^\| (flat|sublinear|linear|between|quadratic|cubic) /.test(line))
    .map((line) =>
      line
        .split('|')
        .map((cell) => cell.trim())
        .filter(Boolean),
    );
  assert.deepEqual(
    rows.map((row) => row[0]),
    [
      'flat',
      'sublinear',
      'linear',
      'between linear and quadratic',
      'quadratic',
      'between quadratic and cubic',
      'cubic or worse',
    ],
  );
  const edges = rows.map((row) => Number(row[1].match(/\d+(?:\.\d+)?/)[0]));
  assert.deepEqual(edges, [0.3, 0.3, 0.85, 1.15, 1.8, 2.2, 2.6]);
  rows.forEach((row, i) => {
    // A band holds its lower edge and stops short of the next one.
    const from = i ? edges[i] : -5;
    const to = i < rows.length - 1 ? edges[i + 1] : 9;
    for (const k of [from, (from + to) / 2, to - 0.01])
      assert.equal(growthLabel(k, k, k), row[0], row[0] + ' at ' + k);
    if (i) assert.notEqual(growthLabel(from - 0.01, from - 0.01, from - 0.01), row[0]);
  });
});

test('a label is given only when the whole range sits inside its band, give or take 0.25', () => {
  assert.equal(growthLabel(0.1, -0.5, 0.4), 'flat');
  assert.equal(growthLabel(0.6, 0.4, 0.8), 'sublinear');
  assert.equal(growthLabel(0.9, 0.7, 1.1), 'linear');
  assert.equal(growthLabel(1.3, 1.2, 1.4), 'between linear and quadratic');
  assert.equal(growthLabel(1.9, 1.7, 2.1), 'quadratic');
  assert.equal(growthLabel(2.4, 2.3, 2.5), 'between quadratic and cubic');
  assert.equal(growthLabel(2.7, 2.5, 3.9), 'cubic or worse');
  // The edge of the allowance holds. A hair beyond it does not.
  assert.equal(growthLabel(1, 0.6, 1.4), 'linear');
  assert.equal(growthLabel(1, 0.59, 1.4), 'unclear');
  assert.equal(growthLabel(1, 0.6, 1.41), 'unclear');
  // The label that was printed for a whole run: a range that reaches 0.59 is not linear, and the
  // middle of 1.61 is not linear either. The old rule let the range pick the word.
  assert.equal(growthLabel(1.61, 0.59, 1.82), 'unclear');
  // A range that holds two whole exponents settles nothing, whatever the middle.
  assert.equal(growthLabel(1, 0.9, 2.1), 'unclear');
  assert.equal(growthLabel(2, 0.9, 2.1), 'unclear');
  assert.equal(growthLabel(1.5, 0.9, 2.1), 'unclear');
  assert.equal(growthLabel(2, 1.5, 2.9), 'unclear');
  assert.equal(growthLabel(0.29, 0.1, 1.2), 'unclear');
  assert.equal(growthLabel(0.25, -0.5, 2.1), 'unclear');
  assert.equal(growthLabel(2.61, 1.9, 3), 'unclear');
  // Two exponents on one side are fine when both are inside the band.
  assert.equal(growthLabel(1.3, 0.9, 1.6), 'between linear and quadratic');
});

test('the range widens with noise, and one bent point is a wider range, not a different exponent', () => {
  const wobble = [1.08, 0.93, 1.05, 0.96, 1.1, 0.92];
  const noisy = fit(
    six,
    six.map((n, i) => n * n * 1e-9 * wobble[i]),
  );
  close(noisy.exponent, 2, 0.1);
  assert.ok(noisy.low < noisy.exponent && noisy.exponent < noisy.high);
  assert.equal(noisy.label, 'quadratic');
  // The smallest size is three times too slow, as with a cold cache or a JIT that has not warmed up.
  const clean = fit(
    six,
    series(six, (n) => n * 700),
  );
  const bent = series(six, (n) => n * 700);
  bent[0] *= 3;
  const robust = fit(six, bent);
  close(robust.exponent, 1, 0.05);
  // A point far from the line is not noise the model expected, so the range is several times wider.
  assert.ok(robust.high - robust.low > 3 * (clean.high - clean.low), JSON.stringify(robust));
  assert.equal(robust.label, 'linear');
  const logs = six.map((n, i) => [Math.log(n), Math.log(bent[i])]);
  const mean = (k) => logs.reduce((sum, p) => sum + p[k], 0) / logs.length;
  const leastSquares =
    logs.reduce((sum, p) => sum + (p[0] - mean(0)) * (p[1] - mean(1)), 0) /
    logs.reduce((sum, p) => sum + (p[0] - mean(0)) ** 2, 0);
  assert.ok(Math.abs(leastSquares - 1) > 2 * Math.abs(robust.exponent - 1));
  // A function seen in a handful of samples has a wide range: the count alone is noisy.
  const rare = fit(four, [0.0025, 0.005, 0.0025, 0.0075], 0.0025);
  assert.ok(rare.high - rare.low > 1.5, JSON.stringify(rare));
  assert.equal(rare.label, 'unclear');
  const plenty = fit(four, [0.5, 1.0, 2.0, 4.0], 0.0025);
  assert.ok(plenty.high - plenty.low < 0.3);
});

test('a size with no measured time is left out and fewer than three leave no fit', () => {
  const quadratic = series(four, (n) => n * n);
  const gap = fit(four, [0, ...quadratic.slice(1)]);
  close(gap.exponent, 2);
  assert.equal(fit(four, [0, 0, ...quadratic.slice(2)]), undefined);
  assert.equal(fit(four, [0, 0, 0, 0]), undefined);
  assert.equal(fit([1000, 4000], [1, 4]), undefined);
  // Three sizes give three slopes, six sizes fifteen. The middle one is still the estimate.
  const three = [1000, 4000, 16000];
  const rough = fit(three, [1e-3, 5e-3, 14e-3]);
  close(rough.exponent, Math.log(14) / Math.log(16));
  close(rough.exponent - rough.low, rough.high - rough.exponent);
});

const steepLabels = ['quadratic', 'between quadratic and cubic', 'cubic or worse'];
const hot = (file, name, self, share) => ({ symbol: { file, name, line: 1 }, self, share });
function scans(sizes, functions, wall = (n) => 0.2 + n * 1e-4) {
  return sizes.map((n) => {
    const rows = functions.map(([file, name, cost]) => [file, name, cost(n)]);
    const total = rows.reduce((sum, row) => sum + row[2], 0) || 1;
    return {
      seconds: wall(n),
      hot: rows
        .filter((row) => row[2] > 0)
        .map(([file, name, self]) => hot(file, name, self, self / total)),
    };
  });
}
// A function whose time at each size is given, as sampled times come out of a profile.
const at = (sizes, values) => (n) => values[sizes.indexOf(n)];
const quiet = (seconds) => ({ seconds, hot: [] });

test('a report ranks by evidence, projects the steep one with its range and names what could not be fitted', () => {
  const functions = [
    ['src/load.js', 'parse', (n) => n * 1e-4],
    ['src/match.js', 'pairs', (n) => n * n * 3e-9],
    ['src/main.js', 'setup', () => 0.04],
    ['src/main.js', 'late', (n) => (n >= 8000 ? n * 1e-6 : 0)],
    ['src/main.js', 'never', () => 0],
  ];
  const r = scaleReport(four, ['node', 'run.js', '--rows={n}'], scans(four, functions));
  assert.deepEqual(r.sizes, four);
  assert.deepEqual(r.command, ['node', 'run.js', '--rows={n}']);
  assert.equal(r.program.rises, true);
  assert.deepEqual(
    r.functions.map((f) => [f.id, f.label]),
    [
      ['src/match.js::pairs', 'quadratic'],
      ['src/load.js::parse', 'linear'],
      ['src/main.js::setup', 'flat'],
    ],
  );
  assert.deepEqual(r.unfitted, ['src/main.js::late']);
  assert.deepEqual(r.warnings, []);
  const [pairs, parse, setup] = r.functions;
  close(pairs.exponent, 2);
  assert.equal(pairs.seconds.length, 4);
  assert.ok(pairs.share[0] < 0.06 && pairs.share[3] > pairs.share[0] * 5);
  assert.equal(pairs.headline, 'faster');
  // Ten times the largest size, from the function's exponent and the whole run's. The range is
  // carried through: the lowest share pairs the function's low end with the whole run's high end.
  const now = pairs.share[3];
  const share = (mine, rest) => (now * 10 ** mine) / (now * 10 ** mine + (1 - now) * 10 ** rest);
  assert.equal(pairs.projected.size, 160000);
  close(pairs.projected.share, share(pairs.exponent, r.program.exponent), 1e-3);
  close(pairs.projected.low, share(pairs.low, r.program.high), 1e-3);
  close(pairs.projected.high, share(pairs.high, r.program.low), 1e-3);
  assert.ok(pairs.projected.low < pairs.projected.share && pairs.projected.share < pairs.projected.high);
  assert.ok(pairs.projected.share > now && pairs.projected.high < 1);
  assert.ok(r.program.exponent > 0.5 && r.program.exponent < 1);
  // A linear function is not steep, even when start-up pulls the whole run below it. No projection.
  assert.ok(parse.exponent > r.program.exponent);
  assert.equal(parse.headline, undefined);
  assert.equal(parse.projected, undefined);
  assert.equal(setup.projected, undefined);
  assert.match(
    scaleSummary(r),
    /^pairs grows faster than the whole run: about n\^2\.00 \(1\.\d\d–2\.\d\d\), quadratic\. At 10× the largest size \(n = 160000\) it is projected to take \d+–\d+% of the profiled time, up from \d+% now\.$/,
  );

  const guided = guide({ action: 'scale', session: 'abc-1', scale: r });
  assert.equal(guided.outcome, 'measured');
  assert.equal(guided.summary, scaleSummary(r));
  assert.deepEqual(
    guided.actions.map((a) => [a.command, a.args]),
    [
      ['plan', { session: 'abc-1', focus: 'src/match.js::pairs' }],
      ['scan', { argv: ['node', 'run.js', '--rows=16000'] }],
    ],
  );
  assert.deepEqual(guided.actions[1].argv, ['fast', 'scan', '--', 'node', 'run.js', '--rows=16000']);
  const text = stripVTControlCharacters(render(guided));
  assert.match(text, /Growth with input size {2}\/ {2}4 sizes/);
  assert.match(text, /pairs\s+quadratic\s+n\^2\.00 \(1\.\d\d–2\.\d\d\)\s+\d+\.\d% → \d+\.\d%/);
  assert.match(text, /Whole run\s+\w+/);
  assert.match(text, /Too small to measure · src\/main\.js::late/);
  assert.match(stripVTControlCharacters(render(guided, true)), /plus or minus two standard errors/);
  assert.match(text, /pairs grows faster than the whole run/);
});

test('a function is named only with a narrow range, enough samples and a range clearly above linear', () => {
  const quadratic = (n) => n * n * 3e-9;
  const base = [
    ['a.js', 'work', (n) => n * 1e-4],
    ['a.js', 'pairs', quadratic],
  ];
  const named = (extra, wall) => {
    const r = scaleReport(four, ['app', '{n}'], scans(four, [...base, ...extra], wall));
    return { r, top: r.functions.find((f) => f.headline) };
  };
  assert.equal(named([]).top.id, 'a.js::pairs');
  // Few samples: well under 10 ms at three of the four sizes. The exponent is steep, the evidence is not.
  const faint = named([['a.js', 'faint', (n) => n * n * 1e-11]]);
  assert.equal(faint.top.id, 'a.js::pairs');
  assert.equal(faint.r.functions.find((f) => f.id === 'a.js::faint').label, 'unclear');
  // A steep point estimate with a range that says nothing: the old rule named this one.
  const wobbly = at(four, [0.03, 0.0125, 0.05, 0.4]);
  const noisy = named([['a.js', 'noisy', wobbly]]);
  const row = noisy.r.functions.find((f) => f.id === 'a.js::noisy');
  assert.ok(row.exponent > 1.5 && row.high - row.low > 1, JSON.stringify(row));
  assert.equal(row.label, 'unclear');
  assert.equal(noisy.top.id, 'a.js::pairs');
  assert.equal(noisy.r.functions[0].id, 'a.js::pairs');
  // Seen at the largest size and two others, but only at two sizes with enough samples.
  const late = named([['a.js', 'late', at(four, [0.002, 0.004, 0.05, 0.4])]]);
  assert.equal(late.top.id, 'a.js::pairs');
  // Steepest point estimate loses to the heaviest function whose range is sound. Cubic here, but small.
  const cubic = named([['a.js', 'cubic', (n) => n ** 3 * 2e-14]]);
  assert.equal(cubic.top.id, 'a.js::pairs');
  assert.ok(cubic.r.functions.find((f) => f.id === 'a.js::cubic').exponent > 2.9);
});

test('nothing is named when no function is clearly steep, and the whole run is said plainly', () => {
  // Linear work plus start-up: the whole run reads sublinear, a linear function sits above it.
  // That is start-up, not a function that grows faster, and none is named.
  const linear = [
    ['a.js', 'load', (n) => n * 1e-4],
    ['a.js', 'save', (n) => n * 5e-5],
    ['a.js', 'parse', (n) => n * 2e-5],
    ['a.js', 'tick', at(four, [0.0025, 0.0125, 0.0075, 0.04])],
    ['a.js', 'pulse', at(four, [0.005, 0.0025, 0.02, 0.05])],
  ];
  const r = scaleReport(
    four,
    ['app', '{n}'],
    scans(four, linear, (n) => 0.3 + n * 1e-4),
  );
  assert.ok(r.program.exponent < 0.8);
  assert.ok(r.functions.every((f) => !f.headline && !f.projected));
  assert.equal(r.functions.find((f) => f.id === 'a.js::load').label, 'linear');
  assert.match(
    scaleSummary(r),
    /^The whole run is sublinear, about n\^0\.\d\d \(0\.\d\d–0\.\d\d\)\. No function stands out/,
  );
  assert.deepEqual(
    guide({ action: 'scale', session: 'abc-1', scale: r }).actions.map((a) => a.command),
    ['scan'],
  );
  // A whole run that is itself steep: the function that carries it is named, but not as faster.
  const steepWhole = [
    ['a.js', 'copy', (n) => n * n * 6e-9],
    ['a.js', 'visit', (n) => n * n * 3e-9],
    ['a.js', 'sum', (n) => n * n * 1e-9],
  ];
  const every = scaleReport(
    four,
    ['app', '{n}'],
    scans(four, steepWhole, (n) => n * n * 1e-8),
  );
  assert.equal(every.program.label, 'quadratic');
  const [top] = every.functions;
  assert.equal(top.id, 'a.js::copy');
  assert.equal(top.headline, 'carries');
  assert.ok(every.functions.every((f) => !f.projected));
  assert.match(
    scaleSummary(every),
    /^The whole run is quadratic, about n\^2\.00 \(.*\)\. copy grows steeply, about n\^2\.00 \(.*\), quadratic, and took 60% of the profiled time at n = 16000\. It is not clearly faster than the whole run\.$/,
  );
  assert.deepEqual(
    guide({ action: 'scale', session: 'abc-1', scale: every }).actions.map((a) => a.command),
    ['plan', 'scan'],
  );
});

test('a time that does not rise beyond the variation between runs is reported as such, with no labels', () => {
  const functions = [
    ['a.js', 'work', () => 0.1],
    ['a.js', 'more', () => 0.05],
  ];
  const flat = scans(four, functions, () => 0.3);
  // The smallest and the largest size run twice. The two runs of one size differ by a few percent.
  const same = scaleReport(four, ['app', '{n}'], flat, [
    { size: 2000, scan: quiet(0.31) },
    { size: 16000, scan: quiet(0.29) },
  ]);
  assert.equal(same.program.rises, false);
  assert.deepEqual(same.functions, []);
  assert.deepEqual(same.unfitted, []);
  assert.deepEqual(same.program.repeats, [
    { size: 2000, seconds: [0.3, 0.31] },
    { size: 16000, seconds: [0.3, 0.29] },
  ]);
  assert.deepEqual(same.program.seconds, [0.3, 0.3, 0.3, 0.29]);
  assert.equal(same.warnings.length, 1);
  assert.match(
    same.warnings[0],
    /Whole-run times: 300 ms at n = 2000 and 290 ms at n = 16000\. The same sizes run twice: n = 2000: 300 ms and 310 ms; n = 16000: 300 ms and 290 ms\./,
  );
  assert.match(
    scaleSummary(same),
    /^The run time did not rise with n, so no growth is reported\. Either the command does not use \{n\}/,
  );
  assert.doesNotMatch(
    JSON.stringify(same.functions) + scaleSummary(same),
    /linear|quadratic|flat|sublinear/,
  );
  const text = stripVTControlCharacters(render(guide({ action: 'scale', session: 'abc-1', scale: same })));
  assert.doesNotMatch(text, /Function\s+Growth/);
  assert.doesNotMatch(text, /Whole run/);
  assert.match(text, /did not rise with n/);
  // A run that is mostly start-up rises by less than half over a 4x range: no better than noise.
  const slight = scaleReport(
    four,
    ['app', '{n}'],
    scans(four, functions, (n) => 0.3 + n * 2e-6),
  );
  assert.equal(slight.program.rises, false);
  // Runs so far apart that a rise cannot be told from them: the gap between two runs of 16000 is
  // larger than the rise from the smallest size.
  const loud = scaleReport(
    four,
    ['app', '{n}'],
    scans(four, functions, (n) => 0.2 + n * 1e-5),
    [
      { size: 2000, scan: quiet(0.5) },
      { size: 16000, scan: quiet(1.2) },
    ],
  );
  assert.equal(loud.program.rises, false);
  // A real rise with quiet repeats: shown, and the faster run of a size is the one used.
  const grows = scans(four, functions, (n) => 0.2 + n * 1e-4);
  const real = scaleReport(four, ['app', '{n}'], grows, [
    { size: 2000, scan: { seconds: 0.39, hot: grows[0].hot } },
    { size: 16000, scan: { seconds: 1.9, hot: grows[3].hot } },
  ]);
  assert.equal(real.program.rises, true);
  assert.deepEqual(real.program.seconds, [0.39, 0.6, 1, 1.8]);
  assert.ok(real.functions.length > 0);
  assert.deepEqual(
    real.warnings.filter((w) => /Two runs/.test(w)),
    [],
  );
  // Without repeats the rise is judged on the single runs, against a smaller allowance.
  assert.equal(scaleReport(four, ['app', '{n}'], grows).program.rises, true);
  assert.equal(scaleReport(four, ['app', '{n}'], grows).program.repeats, undefined);
});

test('a larger size that ran faster, or two runs of one size that differ, is warned about with the sizes to drop', () => {
  const times = [2.1, 0.92, 1.78, 5.39];
  const sizes = [25, 50, 100, 200];
  const fns = [['a.py', 'run', (n) => n * 1e-2]];
  const cold = scaleReport(
    sizes,
    ['python', 'a.py', '{n}'],
    scans(sizes, fns, (n) => times[sizes.indexOf(n)]),
  );
  const text = cold.warnings.join('\n');
  assert.match(text, /The run took longer at n = 25 \(2\.10 s\) than at n = 50 \(920 ms\)\./);
  assert.match(text, /Drop n = 25 or raise it until the run takes at least 0\.2 s\./);
  assert.equal(cold.program.rises, true);
  // The same, with the smallest size run again at the end. The first run was cold: the faster
  // run is used, nothing is out of order, and the gap is said.
  const again = scaleReport(
    sizes,
    ['python', 'a.py', '{n}'],
    scans(sizes, fns, (n) => times[sizes.indexOf(n)]),
    [
      { size: 25, scan: quiet(0.93) },
      { size: 200, scan: quiet(5.2) },
    ],
  );
  assert.equal(again.program.seconds[0], 0.93);
  assert.equal(again.program.seconds[3], 5.2);
  assert.doesNotMatch(again.warnings.join('\n'), /took longer/);
  assert.match(
    again.warnings.join('\n'),
    /Two runs of n = 25 took 2\.10 s and 930 ms\. The faster one is used\./,
  );
  // A cold first run opens a wide gap at the smallest size. The gap between the two runs of the
  // largest size is small, so the rise is still judged against that, not against the cold start.
  const coldStart = scaleReport(
    sizes,
    ['python', 'a.py', '{n}'],
    scans(sizes, fns, (n) => [3.35, 0.92, 1.78, 6.34][sizes.indexOf(n)]),
    [
      { size: 25, scan: quiet(0.72) },
      { size: 200, scan: quiet(6.01) },
    ],
  );
  assert.equal(coldStart.program.rises, true);
  assert.deepEqual(coldStart.program.seconds, [0.72, 0.92, 1.78, 6.01]);
  // Several sizes out of order are all named.
  const worse = scaleReport(
    sizes,
    ['python', 'a.py', '{n}'],
    scans(sizes, fns, (n) => [3, 2, 0.9, 5][sizes.indexOf(n)]),
  );
  assert.match(worse.warnings.join('\n'), /Drop n = 25 and 50 or raise them/);
  // In order, nothing is said.
  assert.doesNotMatch(
    scaleReport(four, ['app', '{n}'], scans(four, fns)).warnings.join('\n'),
    /took longer|Two runs/,
  );
});

test('times measured on real projects: noise is not named, the steep function is', () => {
  const rows = (sizes, wall, series) =>
    sizes.map((n, i) => ({
      seconds: wall[i],
      hot: Object.entries(series)
        .filter(([, values]) => values[i] > 0)
        .map(([name, values]) => hot('src/lib.js', name, values[i], values[i] / wall[i] / 2)),
    }));
  // immer, 1000 to 8000 items, one run on a busy PC. `freeze` is 0.1% of the profile at the largest
  // size, and its three times, 5 ms, 5 ms and 38 ms, are one or two samples. It once headed the
  // report as n^3.09 (-0.03 to 7.04). The three others carry the profile.
  const immer = scaleReport(
    [1000, 2000, 4000, 8000],
    ['node', 'immer.mjs', '{n}'],
    rows([1000, 2000, 4000, 8000], [1.313126, 3.084401, 14.359543, 52.436634], {
      freeze: [0.00004, 0.005246, 0.005138, 0.038092],
      isDraft: [0.015531, 0.100573, 0.619618, 1.876902],
      get: [0.055989, 0.289093, 1.497616, 5.201324],
    }),
  );
  const freeze = immer.functions.find((f) => f.id.endsWith('::freeze'));
  assert.ok(freeze.exponent > 3 && freeze.high - freeze.low > 3, JSON.stringify(freeze));
  assert.equal(freeze.label, 'unclear');
  assert.equal(freeze.headline, undefined);
  assert.equal(freeze.projected, undefined);
  assert.equal(immer.functions[0].id, 'src/lib.js::get');
  assert.equal(immer.functions[0].headline, 'carries');
  assert.ok(immer.functions[0].low > 1.15 && immer.functions[0].high - immer.functions[0].low < 1);
  assert.match(
    scaleSummary(immer),
    /^The whole run grows about n\^1\.8\d .* get grows steeply, about n\^2\.\d\d/,
  );
  // moment, 4000 to 32000 dates, a run with one slow size. Every function is a few samples and
  // linear work. One of them read n^1.60 once and was named as growing faster.
  const sizes = [4000, 8000, 16000, 32000];
  const moment = scaleReport(
    sizes,
    ['node', 'fa-scale.mjs', '{n}'],
    rows(sizes, [0.134, 0.208, 0.243, 0.484], {
      configFromStringAndFormat: [0.0226, 0.0238, 0.0259, 0.0886],
      regexEscape: [0.0026, 0.0105, 0.0156, 0.0449],
      module: [0.0092, 0.0305, 0.0026, 0.0441],
      isValid: [0.0026, 0.0051, 0.0208, 0.0388],
      hasOwnProp: [0, 0.0048, 0.0099, 0.0289],
      getParseRegexForToken: [0.0105, 0.0052, 0.0129, 0.0213],
      createUTCDate: [0.0026, 0, 0, 0.0211],
      prepareConfig: [0.0053, 0.0029, 0.003, 0.0205],
    }),
  );
  assert.ok(moment.functions.length > 0);
  assert.ok(
    moment.functions.every((f) => !f.headline && !f.projected),
    JSON.stringify(moment.functions),
  );
  assert.match(scaleSummary(moment), /No function stands out as growing faster/);
});

test('a quadratic function seen in two samples at the smallest size is named, but the label waits for more samples', () => {
  // A fixture measured on a PC whose profiler takes one sample every 2.5 ms: `tally` is linear
  // and takes most of the run, `pairs` is quadratic and is 4.7 ms at n = 3000. Three runs gave
  // n^1.76 to n^1.79 with a range from 1.31 to 2.26. The data cannot say "quadratic" at 2 samples.
  const hotRow = (name, self, wall) => ({
    symbol: { file: 'grow.mjs', name, line: 1 },
    self,
    share: self / wall,
  });
  const flame = [
    [['a'], 0.0025],
    [['b'], 0.0025],
    [['c'], 0.0026],
    [['tally'], 1],
  ];
  const measured = (sizes, wall, pairs, tally) =>
    sizes.map((n, i) => ({
      seconds: wall[i],
      flame,
      hot: [hotRow('pairs', pairs[i], wall[i]), hotRow('tally', tally[i], wall[i])],
    }));
  const small = [3000, 6000, 12000, 24000];
  const thin = scaleReport(
    small,
    ['node', 'grow.mjs', '{n}'],
    measured(
      small,
      [0.454, 0.847, 1.671, 3.373],
      [0.0047, 0.0154, 0.0497, 0.2082],
      [0.3912, 0.7907, 1.5901, 3.1984],
    ),
  );
  const pairs = thin.functions.find((f) => f.id.endsWith('::pairs'));
  assert.equal(pairs.label, 'unclear');
  assert.ok(pairs.exponent > 1.7 && pairs.low < 1.5 && pairs.high > 2.1, JSON.stringify(pairs));
  // It is still the function that grows faster than the whole run. Nothing else is claimed.
  assert.equal(pairs.headline, 'faster');
  assert.equal(thin.functions.find((f) => f.id.endsWith('::tally')).label, 'linear');
  // And the report says why, and what to do: the profile needs ten samples of it at the smallest
  // size. It names the sizes that give them (4.7 ms growing like n^1.77 is 33 ms at three times
  // the size) and what the largest run would then cost (3.4 s, linear, times three).
  assert.equal(
    thin.warnings.join('\n'),
    'At n = 3000 pairs (about 2 samples) had too few profiler samples to place its exponent. Use --sizes 9000,18000,36000,72000: it should then take about 25 ms at the smallest size (10 samples), and the largest run about 10 s.',
  );
  // Sizes where `pairs` has 12 samples at the smallest: the same function reads quadratic, no warning.
  const large = [6000, 12000, 24000, 48000];
  const quad = (n) => n * n * 3.5e-10;
  const line = (n) => n * 1.33e-4;
  const sure = scaleReport(
    large,
    ['node', 'grow.mjs', '{n}'],
    measured(
      large,
      large.map((n) => 0.06 + quad(n) + line(n)),
      large.map(quad),
      large.map(line),
    ),
  );
  assert.deepEqual(
    sure.functions.map((f) => [f.id, f.label]),
    [
      ['grow.mjs::pairs', 'quadratic'],
      ['grow.mjs::tally', 'linear'],
    ],
  );
  assert.deepEqual(sure.warnings, []);
});

test('time in built-ins and libraries is charged to the project function that called them', () => {
  // `dedupe` hands its work to a library and `load` to a built-in parser. Their own bodies take a
  // constant 2 ms. What the profile charges to them (own time and everything they called outside
  // the project) is quadratic for one and linear for the other.
  const row = (name, self, charged, whole) => ({
    symbol: { file: 'app.js', name, line: 1 },
    self,
    total: charged,
    charged,
    share: self / whole,
  });
  const measured = four.map((n) => {
    const quad = n * n * 3e-9;
    const line = n * 1e-4;
    const whole = 0.3 + quad + line;
    return {
      seconds: whole,
      hot: [row('dedupe', 0.002, 0.002 + quad, whole), row('load', 0.002, 0.002 + line, whole)],
    };
  });
  const r = scaleReport(four, ['node', 'app.js', '{n}'], measured);
  const [dedupe, load] = r.functions;
  assert.equal(dedupe.id, 'app.js::dedupe');
  assert.equal(dedupe.label, 'quadratic');
  assert.equal(dedupe.headline, 'faster');
  assert.equal(load.label, 'linear');
  // Seconds and shares are the charged ones, so the table and the fit agree.
  close(dedupe.seconds[3], 0.002 + 16000 * 16000 * 3e-9, 1e-6);
  close(dedupe.share[3], dedupe.seconds[3] / measured[3].seconds, 1e-3);
  assert.ok(dedupe.share[3] > dedupe.share[0] * 5);
  // A profile without that reading (an older scan, another language) keeps the own time.
  const plain = scaleReport(
    four,
    ['node', 'app.js', '{n}'],
    measured.map((scan) => ({ ...scan, hot: scan.hot.map(({ charged: _, ...h }) => h) })),
  );
  assert.ok(
    plain.functions.every(
      (f) => Math.abs(f.exponent) < 1e-9 && !f.headline && !steepLabels.includes(f.label),
    ),
    JSON.stringify(plain.functions),
  );
});

test('a profile that says how far apart its samples were is read at that spacing', () => {
  // `pairs` is quadratic and takes 3 ms at the smallest size. With samples 2.5 ms apart that is
  // 1 sample and the label must wait. With samples 0.5 ms apart it is 6, and the same times
  // carry a label. The spacing comes from the scan, never from a guess.
  const wall = (n) => 0.2 + n * 1.2e-4;
  const functions = [
    ['grow.mjs', 'tally', (n) => n * 1e-4],
    ['grow.mjs', 'pairs', (n) => n * n * 7.5e-10],
  ];
  const coarse = scaleReport(four, ['node', 'grow.mjs', '{n}'], scans(four, functions, wall));
  const thin = coarse.functions.find((f) => f.id.endsWith('::pairs'));
  assert.equal(thin.label, 'unclear');
  assert.match(coarse.warnings.join('\n'), /pairs \(about 1 sample\) had too few profiler samples/);
  const dense = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    scans(four, functions, wall).map((scan) => ({ ...scan, interval: 0.0005 })),
  );
  const sure = dense.functions.find((f) => f.id.endsWith('::pairs'));
  assert.equal(sure.label, 'quadratic');
  assert.ok(sure.high - sure.low < thin.high - thin.low);
  assert.deepEqual(dense.warnings, []);
  // The same exponent either way: more samples narrow the range, they do not move the estimate.
  close(sure.exponent, thin.exponent);
  // A spacing that cannot be right (zero, or finer than any profiler here takes) is not trusted.
  const zero = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    scans(four, functions, wall).map((scan) => ({ ...scan, interval: 0 })),
  );
  assert.equal(zero.functions.find((f) => f.id.endsWith('::pairs')).label, 'unclear');
  const absurd = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    scans(four, functions, wall).map((scan) => ({ ...scan, interval: 1e-7 })),
  );
  const floor = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    scans(four, functions, wall).map((scan) => ({ ...scan, interval: 0.0002 })),
  );
  assert.deepEqual(
    absurd.functions.find((f) => f.id.endsWith('::pairs')),
    floor.functions.find((f) => f.id.endsWith('::pairs')),
  );
});

test('a function with no name of its own is shown with its file', () => {
  assert.equal(shortName('networkx/classes/graph.py::Graph.add_edges_from'), 'Graph.add_edges_from');
  assert.equal(shortName('networkx/algorithms/ego.py::<module>'), 'ego.py::<module>');
  assert.equal(shortName('lib/index.js::(module)'), 'index.js::(module)');
  assert.equal(shortName('lib/index.js::(anonymous)'), 'index.js::(anonymous)');
  const functions = [
    ['pkg/a.py', '<module>', (n) => n * n * 3e-9],
    ['pkg/b.py', '<module>', (n) => n * 1e-4],
    ['pkg/c.py', '<module>', (n) => (n > 2000 ? n * n * 3e-10 : 0)],
  ];
  const r = scaleReport(four, ['python', 'app.py', '{n}'], scans(four, functions));
  assert.match(scaleSummary(r), /^a\.py::<module> grows faster than the whole run/);
  assert.match(r.warnings.join('\n'), /c\.py::<module>/);
  // On a narrow terminal the table keeps one line per function: file and name, not three `<module>`.
  const columns = process.stdout.columns;
  process.stdout.columns = 40;
  try {
    const text = stripVTControlCharacters(render(guide({ action: 'scale', session: 'abc-1', scale: r })));
    for (const file of ['a.py', 'b.py']) assert.match(text, new RegExp(file + '::<module>'));
  } finally {
    process.stdout.columns = columns;
  }
});

test('a function that stops showing up at the larger sizes gets no growth label', () => {
  // Below 8000 `small` does the work, from 8000 on `large` does: the command picks its algorithm
  // by size. The fit skips sizes without time, so `small` was fitted over the three sizes where
  // it ran and called linear, while it took nothing at the two largest. `large`, most of the run
  // there, was listed as too small to measure.
  const five = [1000, 2000, 4000, 8000, 16000];
  const functions = [
    ['app.js', 'small', (n) => (n < 8000 ? n * 2e-5 : 0)],
    ['app.js', 'large', (n) => (n >= 8000 ? n * 1e-4 : 0)],
    ['app.js', 'steady', (n) => n * 1e-5],
    // Steep and too small to see below 4000: a zero that sampling explains.
    ['app.js', 'late', (n) => (n >= 4000 ? n ** 3 * 2.5e-14 : 0)],
  ];
  const r = scaleReport(five, ['node', 'app.js', '{n}'], scans(five, functions));
  const small = r.functions.find((f) => f.id === 'app.js::small');
  assert.equal(small.label, 'unclear');
  assert.equal(small.headline, undefined);
  assert.deepEqual(small.seconds.slice(3), [0, 0]);
  assert.equal(r.functions.find((f) => f.id === 'app.js::steady').label, 'linear');
  // `large` is not "too small to measure", and `late` is not blamed for its early zeros.
  assert.deepEqual(r.unfitted, []);
  assert.equal(r.functions.find((f) => f.id === 'app.js::late').seconds[0], 0);
  const told = r.warnings.filter((w) => /took no time/.test(w));
  assert.deepEqual(told, [
    'small took no time at n = 8000 and 16000, large took no time at n = 4000, though each was sampled well at other sizes. Their times do not follow one curve over these sizes, so no growth is given for them. Check that the command does the same work at every size.',
  ]);
  // One such function, and a steep one that vanishes at the largest size is not the headline.
  const one = scaleReport(
    five,
    ['node', 'app.js', '{n}'],
    scans(five, [
      ['app.js', 'pairs', (n) => (n < 16000 ? n * n * 4e-9 : 0)],
      ['app.js', 'steady', (n) => n * 1e-5],
    ]),
  );
  assert.equal(one.functions.find((f) => f.id === 'app.js::pairs').label, 'unclear');
  assert.ok(one.functions.every((f) => !f.headline));
  assert.match(
    one.warnings.join('\n'),
    /^pairs took no time at n = 16000, though it was sampled well at other sizes\. Its time does not follow one curve over these sizes, so no growth is given for it\./m,
  );
});

test('a well-sampled function whose times do not sit on one curve is told so, without a label', () => {
  // Measured: the quadratic `pairs` of a small Node program took 238 to 414 ms at n = 24000 in six
  // plain runs, as the JIT compiled it sooner or later. One slow point at the largest size bends
  // the fit. The exponent in the middle is still 2, but the range is wide, and the label is
  // "unclear" with nothing said about why: every size had far more than 10 samples.
  const functions = [
    ['grow.mjs', 'tally', (n) => n * 1.4e-4],
    ['grow.mjs', 'pairs', at(four, [0.0073, 0.0161, 0.0745, 0.414])],
  ];
  const spaced = (list) => list.map((scan) => ({ ...scan, interval: 0.0006 }));
  const r = scaleReport(four, ['node', 'grow.mjs', '{n}'], spaced(scans(four, functions)));
  const pairs = r.functions.find((f) => f.id === 'grow.mjs::pairs');
  assert.equal(pairs.label, 'unclear');
  // The range holds both 1.7 and 2.4: wider than the quadratic band and its allowance.
  assert.ok(pairs.low < 1.7 && pairs.high > 2.45, JSON.stringify(pairs));
  assert.deepEqual(
    r.warnings.filter((w) => /one curve/.test(w)),
    [
      'pairs (7.3 ms, 16 ms, 75 ms, 414 ms) was sampled well at every size, but its times do not sit close enough to one curve for a label. The time of a function changes from run to run. Run scale again, or add sizes in between.',
    ],
  );
  // The same function on the curve has its label and no such warning, and a thin one gets the
  // warning about samples, not this one.
  const clean = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    spaced(scans(four, [functions[0], ['grow.mjs', 'pairs', (n) => n * n * 1.6e-9]])),
  );
  assert.equal(clean.functions.find((f) => f.id === 'grow.mjs::pairs').label, 'quadratic');
  assert.doesNotMatch(clean.warnings.join('\n'), /one curve/);
  const thin = scaleReport(
    four,
    ['node', 'grow.mjs', '{n}'],
    scans(four, [functions[0], ['grow.mjs', 'pairs', at(four, [0.0073, 0.0161, 0.0745, 0.414])]]),
  );
  assert.match(thin.warnings.join('\n'), /too few profiler samples/);
  assert.doesNotMatch(thin.warnings.join('\n'), /one curve/);
});

test('the table names every function the same way and fits the terminal', () => {
  const functions = [
    ['src/pipeline/dedupe.mjs', 'unique', (n) => n * n * 3e-9],
    ['src/pipeline/dedupe.mjs', 'checksum', (n) => n * 1e-4],
    ['src/pipeline/dedupe.mjs', '(module)', (n) => n * 2e-5],
    ['src/pipeline/merge.mjs', 'Merger.mergeSortedRunsIntoOutput', (n) => n * 5e-5],
  ];
  const r = scaleReport(four, ['node', 'dedupe.mjs', '{n}'], scans(four, functions));
  const view = guide({ action: 'scale', session: 'abc-1', scale: r });
  const shown = (width) => {
    const columns = process.stdout.columns;
    process.stdout.columns = width;
    try {
      return stripVTControlCharacters(render(view)).split('\n');
    } finally {
      process.stdout.columns = columns;
    }
  };
  const names = (width) =>
    shown(width)
      .filter((line) => /^ {2}\S.* n\^\d\.\d\d \(/.test(line) && !/grows|whole run is/.test(line))
      .map((line) => line.trim().split(/\s{2,}/)[0]);
  // The file of the long name does not fit beside it. The table showed the file for the rows where
  // it did fit and not for the others, as if they were in different files. Now no row shows it,
  // except the one whose name says nothing without it.
  assert.deepEqual(names(92), [
    'unique',
    'checksum',
    'Merger.mergeSortedRunsIntoOutput',
    'dedupe.mjs::(module)',
    'Whole run',
  ]);
  // Short labels leave their room to the names: a terminal of 80 columns still has the table,
  // with nothing cut from the start of a file name.
  assert.deepEqual(names(80), [
    'unique',
    'checksum',
    '…ortedRunsIntoOutput',
    'dedupe.mjs::(module)',
    'Whole run',
  ]);
  assert.ok(
    shown(80).some((line) => /^ {2}Function +Growth +n\^k \(range\) +Share at 2000 → 16000$/.test(line)),
  );
  // With room for every file, every row has it.
  const short = scaleReport(four, ['node', 'dedupe.mjs', '{n}'], scans(four, functions.slice(0, 3)));
  const all = guide({ action: 'scale', session: 'abc-1', scale: short });
  process.stdout.columns = 104;
  try {
    const text = stripVTControlCharacters(render(all));
    for (const name of ['unique', 'checksum', '(module)'])
      assert.ok(
        text.includes('\n  …/dedupe.mjs::' + name + ' ') ||
          text.includes('\n  src/pipeline/dedupe.mjs::' + name + ' '),
        text,
      );
  } finally {
    process.stdout.columns = undefined;
  }
  // No line is wider than the terminal, at any width, with or without the table. A command to
  // copy is never broken.
  for (const width of [104, 92, 80, 60, 40])
    for (const line of shown(width))
      assert.ok(line.length <= width || /^ {2}fast /.test(line), width + ': ' + line);
});

test('a report without a steep function says so and only suggests a full scan', () => {
  const linear = [['app.py', 'total', (n) => n * 2e-5]];
  const r = scaleReport(
    [1000, 4000, 16000],
    ['python', 'app.py', '{n}'],
    scans([1000, 4000, 16000], linear),
  );
  assert.match(r.warnings.join('\n'), /Three sizes give a rough label/);
  assert.match(scaleSummary(r), /Only 3 sizes were used, so the labels are rough\.$/);
  assert.equal(r.functions[0].label, 'linear');
  // Linear is not steep: no headline, no projection. Before, the start-up in the whole run made
  // every linear function "grow faster" and gave it a projection.
  assert.equal(r.functions[0].headline, undefined);
  assert.equal(r.functions[0].projected, undefined);
  const guided = guide({ action: 'scale', session: 'abc-1', scale: r });
  assert.deepEqual(
    guided.actions.map((a) => a.command),
    ['scan'],
  );
  const bare = scaleReport(four, ['app', '{n}'], scans(four, []));
  assert.deepEqual(bare.functions, []);
  assert.match(bare.warnings.join('\n'), /No per-function times/);
  assert.match(scaleSummary(bare), /No function could be fitted/);
});

test('a report warns when start-up, tiny readings or close sizes make the fit weak', () => {
  const warned = (r) => r.warnings.join('\n');
  // Most of the profile sits outside project functions at the smallest size: start-up, not the code.
  const hollow = four.map((n) => ({
    seconds: 0.2 + n * 1e-4,
    hot: [
      {
        symbol: { file: 'a.js', name: 'work', line: 1 },
        self: n * 1e-5,
        share: Math.min(1, (n * 1e-5) / 0.4),
      },
    ],
  }));
  assert.match(
    warned(scaleReport(four, ['app', '{n}'], hollow)),
    /At n = 2000 only 5\.0% of the profiled time was inside project functions \(n = 4000: 10\.0%, n = 8000: 20%, n = 16000: 40%\)\..*Drop those sizes or raise them\./,
  );
  // A command that waits: next to nothing is inside the project at any size, and larger sizes
  // would not change that. The advice to drop or raise "those sizes" named all of them.
  const waiting = four.map((n) => ({
    seconds: 0.1 + n * 1e-4,
    hot: [
      {
        symbol: { file: 'a.js', name: '(module)', line: 1 },
        self: 0.0006,
        share: 0.0006 / (0.1 + n * 1e-4),
      },
    ],
  }));
  const idle = warned(scaleReport(four, ['app', '{n}'], waiting));
  assert.match(
    idle,
    /At every size less than 10% of the profiled time was inside project functions \(under 0\.1% at n = 16000\)\. The command waits, or spends its time in start-up or outside the project, so the functions say little about how the run grows\./,
  );
  assert.doesNotMatch(idle, /Drop those sizes|only 0\.0%/);
  assert.match(
    warned(
      scaleReport(
        four,
        ['app', '{n}'],
        hollow
          .slice()
          .reverse()
          .map((s, i) => ({ ...s, seconds: hollow[i].seconds })),
      ),
    ),
    /Drop those sizes or raise them/,
  );
  assert.doesNotMatch(
    warned(scaleReport(four, ['app', '{n}'], scans(four, [['a.js', 'f', (n) => n * 1e-5]]))),
    /only/,
  );
  // The smallest run under 50 ms: start-up. Say how far to raise it.
  const brief = scaleReport(
    four,
    ['app', '{n}'],
    scans(four, [['a.js', 'f', (n) => n * 1e-6]], (n) => n * 2e-5),
  );
  assert.match(
    warned(brief),
    /smallest size ran in 40 ms\. Start-up time dominates there and bends the fit\. Use larger sizes: the smallest run should take at least 0\.2 s\./,
  );
  // Fewer than ten samples at the smallest size and an unclear label: the data cannot tell, and the
  // warning says how much time the function needs there. A function not seen there counts too. One
  // that is thin at the largest size as well is just small, and is not listed.
  const faint = scans(four, [
    ['a.js', 'big', (n) => n * 1e-5],
    ['a.js', 'tiny', (n) => n * n * 3e-10],
    ['a.js', 'late', (n) => (n > 2000 ? n * n * 3e-10 : 0)],
    ['a.js', 'small', (n) => n * n * 1e-13],
  ]);
  const thin = scaleReport(four, ['app', '{n}'], faint);
  assert.match(
    warned(thin),
    /At n = 2000 (?:tiny \(less than 1 sample\)|late \(no samples\)), (?:tiny \(less than 1 sample\)|late \(no samples\)) had too few profiler samples to place their exponents\. Use --sizes 12000,24000,48000,96000: each should then take about 25 ms at the smallest size \(10 samples\), and the largest run about 11 s\./,
  );
  assert.doesNotMatch(warned(thin), /\b(?:big|small)\b/);
  // A function so thin that no round factor up to 50 gets it there keeps the plain advice.
  const eight = [1000, 2000, 4000, 8000, 16000, 32000, 64000, 128000];
  const speck = scaleReport(
    eight,
    ['app', '{n}'],
    scans(eight, [
      ['a.js', 'big', (n) => n * 1e-5],
      ['a.js', 'speck', (n) => n * 2.5e-7],
    ]),
  );
  assert.match(
    warned(speck),
    /At n = 1000 speck \(less than 1 sample\) had too few profiler samples to place its exponent\. Raise the smallest size until it takes about 25 ms there \(10 samples\)\./,
  );
  // The sample is read from the scan: samples 5 ms apart make the same function thinner, and the
  // time it needs there twice as long.
  const coarse = scans(four, [['a.js', 'big', (n) => n * 1e-5]]).map((s) => ({
    ...s,
    flame: [
      [['a'], 0.005],
      [['b'], 0.005],
      [['c'], 0.0051],
      [['big'], 0.1],
    ],
  }));
  assert.match(warned(scaleReport(four, ['app', '{n}'], coarse)), /big \(about 4 samples\) had too few/);
  assert.match(
    warned(scaleReport(four, ['app', '{n}'], coarse)),
    /Use --sizes 6000,12000,24000,48000: it should then take about 50 ms at the smallest size/,
  );
  // Sizes closer than 2× apart make noisy slopes.
  const close = [1000, 1500, 2500, 4000];
  assert.match(
    warned(
      scaleReport(
        close,
        ['app', '{n}'],
        scans(close, [['a.js', 'f', (n) => n * 1e-5]], (n) => 0.2 + n * 1e-3),
      ),
    ),
    /less than twice the one before/,
  );
  assert.doesNotMatch(
    warned(scaleReport(four, ['app', '{n}'], scans(four, [['a.js', 'f', (n) => n * 1e-5]]))),
    /twice/,
  );
  // Candidates with no sampled time are not a measurement, so no per-function claim is made.
  const unsampled = four.map((n) => ({
    seconds: 0.3 + n * 1e-4,
    hot: [{ symbol: { file: 'a.sh', name: 'main', line: 1 }, self: 0, share: 0 }],
  }));
  const none = scaleReport(four, ['sh', 'a.sh', '{n}'], unsampled);
  assert.match(warned(none), /No per-function times for this command\. Only the whole run was fitted/);
  assert.match(warned(none), /usually reads low/);
  assert.doesNotMatch(warned(none), /only 0/);
  assert.deepEqual(none.functions, []);
  assert.deepEqual(none.unfitted, []);
});

test('a long report keeps the twelve functions that matter at ten times the size', () => {
  const many = Array.from({ length: 20 }, (_, i) => ['lib.js', 'step' + i, (n) => n * 1e-6 * (i + 1)]);
  many.push(['lib.js', 'tiny', (n) => n * n * 1e-13]);
  const faint = Array.from({ length: 15 }, (_, i) => ['lib.js', 'faint' + i, (n) => (n > 8000 ? 1e-4 : 0)]);
  const r = scaleReport(four, ['app', '{n}'], scans(four, [...many, ...faint]));
  assert.equal(r.functions.length, 12);
  assert.equal(r.unfitted.length, 12);
  const weight = (f) => f.seconds[3];
  assert.ok(r.functions.every((f, i) => i === 0 || weight(f) <= weight(r.functions[i - 1])));
  assert.ok(r.functions.some((f) => f.id === 'lib.js::step19'));
  assert.ok(!r.functions.some((f) => f.id === 'lib.js::step0'));
  assert.match(r.warnings.join('\n'), /9 more fitted functions are not listed/);
  assert.match(r.warnings.join('\n'), /3 more functions were too small to measure/);
  const small = compact(guide({ action: 'scale', session: 'abc-1', scale: r })).scale;
  assert.equal(small.functions.length, 5);
  assert.deepEqual(small.omitted, { functions: 7, unfitted: 9 });
  assert.deepEqual(small.program, r.program);
});

const requests = [
  [{ argv: ['node', 'bench.mjs'], sizes: four }, /Write \{n\} in the command/],
  [{ argv: ['node', 'bench.mjs', '{n}'], sizes: [2000, 4000, 4000] }, /at least 3 different sizes/],
  [{ argv: ['node', 'bench.mjs', '{n}'], sizes: [1, 2, 3, 4, 5, 6, 7, 8, 9] }, /at most 8 sizes/],
  [{ argv: ['node', 'bench.mjs', '{n}'], sizes: [2000, 4000.5, 9000] }, /positive whole numbers/],
  [{ argv: ['node', 'bench.mjs', '{n}'], sizes: [2000, 3000, 7999] }, /at least 4 times the smallest/],
];

test('a request is checked before anything runs', (t) => {
  for (const [input, message] of requests) assert.throws(() => scaleRequest(input), message);
  assert.throws(() => scaleRequest({ sizes: four }), /Add the command after --/);
  assert.throws(() => scaleRequest({ argv: ['app', '{n}'], sizes: [0, 4, 16] }), /positive whole numbers/);
  assert.throws(() => scaleRequest({ argv: ['app', '{n}'] }), /at least 3 different sizes/);
  assert.deepEqual(
    scaleRequest({ argv: ['app', '--rows={n}', '{n}x{n}'], sizes: [8000, 2000, 2000, 4000] }),
    {
      argv: ['app', '--rows={n}', '{n}x{n}'],
      sizes: [2000, 4000, 8000],
    },
  );
  assert.deepEqual(withSize(['app', '--rows={n}', '{n}x{n}', 'n'], 40), ['app', '--rows=40', '40x40', 'n']);

  const { run, home } = fixture(t);
  const command = ['--', process.execPath, 'bench.mjs', '{n}'];
  for (const [args, message] of [
    [['--sizes', '2000,4000,8000', '--', process.execPath, 'bench.mjs'], requests[0][1]],
    [['--sizes', '2000,4000,4000', ...command], requests[1][1]],
    [['--sizes', '1,2,3,4,5,6,7,8,9', ...command], requests[2][1]],
    [['--sizes', '2000,4e3,8000', ...command], requests[3][1]],
    [['--sizes', '2000,-4000,8000', ...command], requests[3][1]],
    [['--sizes', '2000,3000,7999', ...command], requests[4][1]],
    [['--sizes', '2000,4000,8000', '--quick', ...command], /^scale does not take --quick\.$/],
    [['--sizes', '2000,4000,8000', '--runs', '5', ...command], /^scale does not take --runs\.$/],
    // Each of these is one sentence about the option as typed: no "--sizes:" and no "--sizes.2:".
    [
      ['--sizes', '10,20', ...command],
      /^Give at least 3 different sizes with --sizes, e\.g\. 2000,4000,8000\.$/,
    ],
    [
      ['--sizes', '1,2,99999999999999999999', ...command],
      /^Use positive whole numbers for --sizes, e\.g\. 2000,4000,8000\.$/,
    ],
    [
      ['--sizes', '0,-1,2.5', ...command],
      /^Use positive whole numbers for --sizes, e\.g\. 2000,4000,8000\.$/,
    ],
    [['--sizes', '1,2,3,4,5,6,7,8,9', ...command], /^Give at most 8 sizes with --sizes\.$/],
  ]) {
    const result = run('scale', '--json', ...args);
    assert.equal(result.status, 1, result.stdout + result.stderr);
    const failure = JSON.parse(result.stdout).error;
    assert.match(failure.message, message);
    assert.equal(failure.code, 'invalid_input', failure.message);
    assert.match(failure.hint, /^Run fast scale --help/);
  }
  const other = run('scan', '--json', '--sizes', '2000,4000,8000', ...command);
  assert.equal(other.status, 1);
  assert.match(JSON.parse(other.stdout).error.message, /Use --sizes with scale/);
  const plain = run('scale', '--sizes', '2000,4000', ...command);
  assert.equal(plain.status, 1);
  assert.match(plain.stderr, /at least 3 different sizes/);
  // Nothing was locked, copied or measured.
  assert.equal(existsSync(home), false);
});

// What a native command receives when PowerShell meets a bare {n}: a script block, as base64.
const block = ['-encodedCommand', 'bgA=', '-inputFormat', 'xml', '-outputFormat', 'text'];

test('a {n} that PowerShell turned into a script block gets a hint about quotes', (t) => {
  for (const argv of [
    ['node', 'bench.mjs', ...block],
    ['node', 'bench.mjs', '--rows=', ...block],
    // Piped output makes PowerShell ask for xml in both directions.
    ['node', 'bench.mjs', '-encodedCommand', 'bgA=', '-inputFormat', 'xml', '-outputFormat', 'xml'],
    ['node', 'bench.mjs', '-EncodedCommand', 'bgA=', '-InputFormat', 'xml', '-OutputFormat', 'text'],
    // Even when another argument holds a good {n}: the command would still get the block.
    ['node', 'bench.mjs', '--rows={n}', ...block],
  ]) {
    assert.throws(
      () => scaleRequest({ argv, sizes: four }),
      (error) =>
        /In PowerShell write '\{n\}' in quotes/.test(error.message) &&
        /script block/.test(error.message) &&
        !/^Write \{n\} in the command/.test(error.message),
      argv.join(' '),
    );
  }
  // A real PowerShell command in the argv is not mistaken for the shape.
  assert.doesNotThrow(() =>
    scaleRequest({ argv: ['pwsh', '-encodedCommand', 'abcd', '{n}'], sizes: four }),
  );
  assert.doesNotThrow(() =>
    scaleRequest({ argv: ['node', 'bench.mjs', '-encodedCommand', 'bgA=', '{n}'], sizes: four }),
  );
  // Nothing is run: the check comes first.
  const { run, home } = fixture(t);
  const result = run('scale', '--json', '--sizes', '2000,4000,8000', '--', 'node', 'bench.mjs', ...block);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(JSON.parse(result.stdout).error.message, /In PowerShell write '\{n\}' in quotes/);
  assert.equal(existsSync(home), false);
  // Help and the error use the quoted form, which every shell passes through unchanged.
  const examples = helpData('scale').examples;
  assert.ok(examples.length && examples.every((line) => line.includes('"{n}"')), examples.join('\n'));
  assert.match(helpData('scale').usage, /"\{n\}"/);
  // Every command line in the docs that runs scale writes {n} in quotes.
  for (const file of ['scale.md', 'cli.md', 'migrating-from-v4.md']) {
    const lines = readFileSync(resolve('docs', file), 'utf8')
      .split('\n')
      .flatMap((line) => line.match(/scale --sizes [^`|]*/g) ?? []);
    assert.ok(lines.length, file);
    for (const line of lines) assert.doesNotMatch(line.replace(/"[^"]*\{n\}[^"]*"/g, ''), /\{n\}/, line);
  }
});

test('help and the MCP catalog list scale as an action of the scan tool', async (t) => {
  const topic = helpData('scale');
  assert.match(topic.usage, /--sizes .*\{n\}/);
  assert.match(topic.flags['sizes LIST'], /3–8 input sizes/);
  assert.ok(topic.examples.some((line) => line.includes('{n}')));
  assert.ok(helpData().commands.includes('scale'));

  const { root, home, env } = fixture(t);
  const connect = async (...flags) => {
    const client = new Client({ name: 'scale-test', version: '1' });
    t.after(() => client.close());
    await client.connect(
      new StdioClientTransport({
        command: process.execPath,
        args: [cli, 'mcp', '--cwd', root, ...flags],
        env,
      }),
    );
    return client;
  };
  const client = await connect();
  const tools = (await client.listTools()).tools;
  assert.ok(!tools.some((tool) => tool.name === 'fast_scale'));
  const scan = tools.find((tool) => tool.name === 'fast_scan');
  assert.deepEqual(scan.inputSchema.properties.action.enum, ['scan', 'scale']);
  assert.equal(scan.inputSchema.properties.action.default, 'scan');
  // The schema says what the runtime enforces: 3 to 8 positive whole numbers.
  const sizes = scan.inputSchema.properties.sizes;
  assert.equal(sizes.type, 'array');
  assert.equal(sizes.minItems, 3);
  assert.equal(sizes.maxItems, 8);
  assert.equal(sizes.items.type, 'integer');
  assert.equal(sizes.items.minimum, 1);
  assert.match(scan.description, /scale · .*\{n\}/);
  const call = (args) => client.callTool({ name: 'fast_scan', arguments: args });
  const noMarker = await call({ action: 'scale', argv: ['node', 'bench.mjs'], sizes: four });
  assert.equal(noMarker.isError, true);
  assert.match(noMarker.structuredContent.error, /Write \{n\} in the command/);
  const close = await call({
    action: 'scale',
    argv: ['node', 'bench.mjs', '{n}'],
    sizes: [2000, 3000, 4000],
  });
  assert.match(close.structuredContent.error, /at least 4 times the smallest/);
  // Each action keeps its own arguments.
  for (const args of [
    { action: 'scale', argv: ['node', 'bench.mjs', '{n}'], sizes: four, quick: true },
    { argv: ['node', 'bench.mjs'], sizes: four },
  ]) {
    const refused = await call(args);
    assert.equal(refused.isError, true);
    assert.match(refused.content[0].text, /invalid arguments/i);
  }
  for (const bad of [
    [2000, 4000],
    [1, 2, 3, 4, 5, 6, 7, 8, 9],
    [2000, 4000.5, 9000],
    [0, 4, 16],
  ]) {
    const refused = await call({ action: 'scale', argv: ['node', 'bench.mjs', '{n}'], sizes: bad });
    assert.equal(refused.isError, true, String(bad));
    assert.match(refused.content[0].text, /invalid arguments/i);
  }
  const hidden = await client.callTool({ name: 'fast_scale', arguments: {} });
  assert.equal(hidden.isError, true);
  assert.match(hidden.content[0].text, /not found/i);
  // The original tool names stay as they were.
  const legacy = (await (await connect('--legacy-tools')).listTools()).tools;
  assert.ok(!legacy.some((tool) => tool.name === 'fast_scale'));
  assert.equal(legacy.find((tool) => tool.name === 'fast_scan').inputSchema.properties.action, undefined);
  assert.equal(existsSync(home), false);
});

test(
  'a quadratic function is found while a linear pass still takes most of the run',
  { timeout: 120000 },
  (t) => {
    const { root, run } = fixture(t);
    cpSync(resolve('examples', 'v5-scale'), root, { recursive: true });
    const sizes = '32000,4000,16000,8000';
    const result = run('scale', '--json', '--sizes', sizes, '--', process.execPath, 'bench.mjs', '{n}');
    assert.equal(result.status, 0, result.stdout + result.stderr);
    const view = JSON.parse(result.stdout);
    const r = view.scale;
    assert.deepEqual(r.sizes, [4000, 8000, 16000, 32000]);
    assert.deepEqual(r.command.slice(1), ['bench.mjs', '{n}']);
    assert.equal(r.program.seconds.length, 4);
    assert.ok(r.program.seconds[3] > r.program.seconds[0]);
    const [first] = r.functions;
    const linear = r.functions.find((f) => f.id === 'bench.mjs::smooth');
    assert.equal(first.id, 'bench.mjs::closePairs', JSON.stringify(r.functions));
    assert.ok(first.exponent > 1.6 && first.exponent < 2.4, JSON.stringify(first));
    assert.ok(linear.exponent > 0.7 && linear.exponent < 1.3, JSON.stringify(linear));
    assert.ok(first.low <= first.exponent && first.exponent <= first.high);
    // Small today, and smaller than the linear pass at every measured size.
    assert.ok(first.share[0] < 0.2, JSON.stringify(first.share));
    assert.ok(linear.share[0] > first.share[0] * 2);
    assert.ok(first.share[3] > first.share[0]);
    // Named, because its whole range is above the whole run's. The projection carries both ranges.
    assert.equal(first.headline, 'faster');
    assert.ok(first.low > r.program.high, JSON.stringify([first, r.program]));
    assert.equal(first.projected.size, 320000);
    assert.ok(first.projected.share > first.share[3]);
    assert.ok(first.projected.low < first.projected.share && first.projected.share < first.projected.high);
    assert.equal(linear.headline, undefined);
    assert.equal(linear.projected, undefined);
    // The smallest and the largest size ran twice, and the fit used the faster run of each.
    assert.equal(r.program.rises, true);
    assert.deepEqual(
      r.program.repeats.map((x) => [x.size, x.seconds.length]),
      [
        [4000, 2],
        [32000, 2],
      ],
    );
    assert.equal(r.program.seconds[0], Math.min(...r.program.repeats[0].seconds));
    assert.equal(r.program.seconds[3], Math.min(...r.program.repeats[1].seconds));
    assert.equal(view.outcome, 'measured');
    assert.match(view.summary, /^closePairs grows faster than the whole run: about n\^\d\.\d\d \(/);
    // The largest run is a saved session, so the suggested plan can read it.
    assert.match(view.session, /^[a-z0-9]+-[a-f0-9]{10}$/);
    assert.deepEqual(
      view.actions.map((a) => a.command),
      ['quadratic', 'between quadratic and cubic', 'cubic or worse'].includes(first.label)
        ? ['plan', 'scan']
        : ['scan'],
    );
    assert.deepEqual(view.actions.at(-1).args.argv.slice(1), ['bench.mjs', '32000']);
    const history = JSON.parse(run('history', '--json').stdout).history;
    assert.equal(history.length, 1);
    assert.equal(history[0].id, view.session);
    assert.match(history[0].command, /bench\.mjs 32000$/);
    const planned = run('plan', '--json', '--session', view.session, '--focus', 'bench.mjs::closePairs');
    assert.equal(planned.status, 0, planned.stdout + planned.stderr);
    assert.equal(JSON.parse(planned.stdout).plan.focus.name, 'closePairs');
  },
);

const shell = spawnSync('sh', ['-c', 'exit 0'], { windowsHide: true }).status === 0;

test(
  'a command the quick profile cannot read still gives the whole-run fit',
  { timeout: 120000, skip: shell ? false : 'sh is not on PATH' },
  (t) => {
    const { root, run } = fixture(t);
    // A shell script has no sampled functions. The worker refuses the quick scan and scale retries.
    writeFileSync(
      join(root, 'bench.sh'),
      ['i=0', 'while [ "$i" -lt "$1" ]; do', '  i=$((i + 1))', 'done', 'echo "$1 steps"', ''].join('\n'),
    );
    // The sizes are far apart and the largest takes over a second, so the cost of starting sh on a
    // busy machine (it moved a 40 ms run to 190 ms) cannot hide that the time rises.
    const result = run(
      'scale',
      '--json',
      '--sizes',
      '2000,8000,32000,128000',
      '--',
      'sh',
      'bench.sh',
      '{n}',
    );
    assert.equal(result.status, 0, result.stdout + result.stderr);
    const view = JSON.parse(result.stdout);
    const r = view.scale;
    assert.deepEqual(r.sizes, [2000, 8000, 32000, 128000]);
    assert.equal(r.program.seconds.length, 4);
    assert.ok(r.program.seconds.every((seconds) => seconds > 0));
    assert.deepEqual(r.functions, []);
    assert.deepEqual(r.unfitted, []);
    assert.match(
      r.warnings.join('\n'),
      /No per-function times for this command\. Only the whole run was fitted/,
    );
    assert.equal(view.outcome, 'measured');
    assert.match(view.summary, /^The whole run is .*No function could be fitted\.$/);
    assert.deepEqual(
      view.actions.map((a) => a.command),
      ['scan'],
    );
    assert.deepEqual(view.actions[0].args.argv, ['sh', 'bench.sh', '128000']);
    const history = JSON.parse(run('history', '--json').stdout).history;
    assert.equal(history.length, 1);
    assert.equal(history[0].id, view.session);
  },
);

test('a command that fails names its size and leaves no session behind', { timeout: 120000 }, (t) => {
  const { root, run } = fixture(t);
  writeFileSync(
    join(root, 'fail.mjs'),
    'const n = Number(process.argv[2]);\nif (n > 1000) throw new Error("too big");\nconsole.log(n);\n',
  );
  const result = run(
    'scale',
    '--json',
    '--sizes',
    '1000,2000,4000',
    '--',
    process.execPath,
    'fail.mjs',
    '{n}',
  );
  assert.equal(result.status, 1, result.stdout + result.stderr);
  const message = JSON.parse(result.stdout).error.message;
  assert.match(message, /^At n = 2000: /);
  assert.match(message, /too big/);
  assert.deepEqual(JSON.parse(run('history', '--json').stdout).history, []);
});

test('a folder with no source code is refused without a hint that scale cannot follow', (t) => {
  const { run } = fixture(t);
  const result = run(
    'scale',
    '--json',
    '--sizes',
    '1000,2000,4000',
    '--',
    process.execPath,
    '-e',
    '1',
    '{n}',
  );
  assert.equal(result.status, 1, result.stdout + result.stderr);
  const failure = JSON.parse(result.stdout);
  assert.match(failure.error.message, /no source code to profile/);
  assert.doesNotMatch(JSON.stringify(failure), /--whole/);
});
