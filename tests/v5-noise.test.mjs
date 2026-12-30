import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  advise,
  describeRuns,
  noiseLimits,
  noiseSummary,
  planRounds,
  provableGain,
  quantile,
  rate,
  shapeNoise,
} from '../dist/noise-report.js';
import { action } from '../dist/commands.js';
import { compact } from '../dist/compact.js';
import { guide } from '../dist/guidance.js';
import { commands } from '../dist/meta.js';
import { mapMcpActions } from '../dist/mcp-routes.js';
import { selectorOf } from '../dist/noise.js';
import { helpData } from '../dist/help.js';
import { stripVTControlCharacters } from 'node:util';
import { columns, plain } from '../dist/terminal.js';
import { render } from '../dist/ui.js';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const grid = [0, 0.01, 0.02, 0.03, 0.05, 0.08, 0.12, 0.2, 0.3, 0.5];
// A curve from the shares kept at each gain of the grid; the rounds shrink as the gain grows.
const curveOf = (kept) =>
  grid.map((gain, i) => ({ gain, kept: kept[i], byRounds: Math.min(0.1, kept[i]), rounds: 12 - i }));
const settings = { runs: 7, maxRuns: 21, minGain: 0.03, earlyStop: true };
const answer = (kept, wrapped = true) => ({ sessions: 400, wrapped, settings, curve: curveOf(kept) });
const steady = [0, 0, 0, 0, 0.9, 1, 1, 1, 1, 1];
const middling = [0, 0, 0, 0, 0.1, 0.5, 0.85, 1, 1, 1];
const jumpy = [0, 0, 0, 0, 0, 0.02, 0.1, 0.3, 0.9, 1];
const hopeless = [0, 0, 0, 0, 0, 0, 0, 0.05, 0.4, 0.7];
const plan = (extra = {}) => ({
  requested: 21,
  rounds: 21,
  budget: 90,
  budgetLimited: false,
  estimate: 30,
  ...extra,
});
const times = Array.from({ length: 63 }, (_, i) => 0.25 + 0.01 * ((i * 7) % 5));
const shape = (kept, extra = {}) =>
  shapeNoise({
    command: ['node', 'work.mjs'],
    selector: { argv: ['node', 'work.mjs'] },
    times,
    power: answer(kept),
    plan: plan(),
    ...extra,
  });

test('a machine is quiet up to 5%, usable up to 15% and noisy beyond, or when nothing was proven', () => {
  assert.equal(rate(0.01), 'quiet');
  assert.equal(rate(0.05), 'quiet');
  assert.equal(rate(0.08), 'usable');
  assert.equal(rate(0.12), 'usable');
  assert.equal(rate(0.15), 'usable');
  assert.equal(rate(0.2), 'noisy');
  assert.equal(rate(0.5), 'noisy');
  assert.equal(rate(null), 'noisy');
});

test('the provable gain is the smallest one that at least 80% of the sessions kept', () => {
  const found = (kept, max = 21) => provableGain(curveOf(kept), max);
  assert.deepEqual(found(steady), { gain: 0.05, rounds: 8 });
  assert.deepEqual(found(middling), { gain: 0.12, rounds: 6 });
  assert.deepEqual(found(jumpy), { gain: 0.3, rounds: 4 });
  // 79.9% is not enough, 80% is
  assert.equal(found([0, 0, 0, 0, 0, 0, 0, 0.799, 0.8, 1]).gain, 0.3);
  // nothing on the grid: no gain, and the rounds are the most a session may take
  assert.deepEqual(found(hopeless, 25), { gain: null, rounds: 25 });
  // the first gain that qualifies wins even if a later one dips
  assert.equal(found([0, 0, 0, 0, 0.8, 0.5, 0.9, 1, 1, 1]).gain, 0.05);
  // a gain of nothing is never "provable": a broken replay that keeps it is not a result
  assert.equal(found([0.9, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9, 0.9]).gain, 0.01);
});

test('the budget lowers the rounds for a slow command, never below 8, and says so', () => {
  const fast = planRounds({}, 0.2);
  assert.deepEqual(
    { rounds: fast.rounds, requested: fast.requested, limited: fast.budgetLimited, budget: fast.budget },
    { rounds: 21, requested: 21, limited: false, budget: 90 },
  );
  // at 2 s a run a round costs 6 s, so 90 s pays for 15 rounds
  const slow = planRounds({}, 2);
  assert.equal(slow.rounds, 15);
  assert.equal(slow.budgetLimited, true);
  // a very slow command still gets the fewest rounds that give an answer
  const crawl = planRounds({}, 20);
  assert.equal(crawl.rounds, noiseLimits.minRounds);
  assert.equal(crawl.budgetLimited, true);
  assert.equal(crawl.estimate, 3 * 8 * 20);
  // asking for the fewest rounds is not "limited", even when they cost more than the budget
  const least = planRounds({ rounds: 8 }, 20);
  assert.equal(least.rounds, 8);
  assert.equal(least.budgetLimited, false);
  // a bigger budget or fewer rounds change the answer
  assert.equal(planRounds({ budget: 300 }, 2).rounds, 21);
  assert.equal(planRounds({ rounds: 40, budget: 3600 }, 1).rounds, 40);
  assert.equal(planRounds({ rounds: 40 }, 1).rounds, 30);
  assert.equal(planRounds({ rounds: 12 }, 1).rounds, 12);
  assert.equal(planRounds({ rounds: 99, budget: 100000 }, 1).rounds, noiseLimits.maxRounds);
});

test('run times are described by median, extremes, 90th percentile and the step from one run to the next', () => {
  assert.equal(quantile([1, 2, 3, 4, 5], 0.5), 3);
  assert.equal(quantile([1, 2, 3, 4], 0.5), 2.5);
  assert.equal(quantile([10, 20], 0.9), 19);
  assert.ok(Number.isNaN(quantile([], 0.5)));
  const steadyRuns = describeRuns([1, 1, 1, 1, 1, 1]);
  assert.deepEqual(steadyRuns, { seconds: { median: 1, min: 1, p90: 1, max: 1 }, spread: 0 });
  const shaky = describeRuns([1, 1.2, 1, 1.2, 1, 1.2]);
  assert.equal(shaky.seconds.min, 1);
  assert.equal(shaky.seconds.max, 1.2);
  assert.ok(Math.abs(shaky.seconds.median - 1.1) < 1e-9);
  assert.ok(Math.abs(shaky.spread - 0.2 / 1.1) < 1e-9);
  // the order matters: the same numbers sorted differ little from run to run
  const sorted = describeRuns([1, 1, 1, 1.2, 1.2, 1.2]);
  assert.ok(sorted.spread < shaky.spread);
  assert.equal(describeRuns([2]).spread, 0);
});

test('the report picks the rating, the false keeps and plain advice from the curve', () => {
  const quiet = shape(steady);
  assert.equal(quiet.rating, 'quiet');
  assert.equal(quiet.provable.gain, 0.05);
  assert.equal(quiet.falseKeeps, 0);
  assert.equal(quiet.runs, 63);
  assert.equal(quiet.rounds, 21);
  assert.deepEqual(quiet.settings, settings);
  assert.deepEqual(quiet.seconds.min, 0.25);
  assert.ok(quiet.advice.includes('Gains under 5% cannot be proven here with the default settings.'));
  assert.ok(!quiet.advice.some((line) => /quieter machine/.test(line)));
  // The smallest gain and its rounds have a line of their own. The advice does not repeat it.
  assert.ok(!quiet.advice.some((line) => /^A gain of 5%/.test(line)));
  assert.ok(quiet.advice.includes('A gain of 20% is proven in about 5 rounds.'));

  const usable = shape(middling);
  assert.equal(usable.rating, 'usable');
  assert.ok(usable.advice.includes('Gains under 12% cannot be proven here with the default settings.'));
  assert.ok(
    usable.advice.includes('Close other programs or use a quieter machine to prove smaller gains.'),
  );

  const noisy = shape(jumpy);
  assert.equal(noisy.rating, 'noisy');
  assert.equal(noisy.provable.gain, 0.3);
  assert.ok(!noisy.advice.some((line) => /^A gain of 30%/.test(line)));

  const none = shape(hopeless);
  assert.equal(none.rating, 'noisy');
  assert.deepEqual(none.provable, { gain: null, rounds: 21 });
  assert.equal(none.advice[0], 'No gain up to 50% can be proven here with the default settings.');
  assert.match(noiseSummary(none), /No gain up to 50% can be proven here · noisy/);
  assert.match(noiseSummary(quiet), /smallest provable gain is 5% · quiet/);
});

test('false keeps, a budget cut and a short series each get a line of advice', () => {
  const lax = shape([0.12, 0.1, 0.1, 0.1, 0.9, 1, 1, 1, 1, 1]);
  assert.equal(lax.falseKeeps, 0.12);
  assert.ok(
    lax.advice.some((line) => /With no real gain, 12% of replayed sessions still said faster/.test(line)),
  );
  assert.ok(!shape(steady).advice.some((line) => /With no real gain/.test(line)));

  const limited = shape(steady, {
    plan: plan({ rounds: 8, budgetLimited: true, estimate: 60 }),
    times: times.slice(0, 24),
  });
  assert.equal(limited.budgetLimited, true);
  assert.equal(limited.rounds, 8);
  assert.equal(limited.requestedRounds, 21);
  assert.ok(
    limited.advice.some((line) => line.startsWith('The 90 s budget lowered the rounds from 21 to 8.')),
  );
  assert.ok(limited.advice.some((line) => /Only 24 runs were taken/.test(line)));

  const over = shape(steady, { plan: plan({ rounds: 8, budgetLimited: true, estimate: 400 }) });
  assert.ok(
    over.advice.some((line) =>
      /8 rounds is the least that gives an answer, and takes about 400 s/.test(line),
    ),
  );

  // the full 63 runs are the normal case: no complaint about reusing them
  assert.ok(!shape(steady).advice.some((line) => /reuses them/.test(line)));
  assert.deepEqual(shape(steady).advice, advise(shape(steady), plan()));
});

test('noise is a command, has help, and its follow-ups depend on the rating', () => {
  assert.ok(commands.includes('noise'));
  const info = helpData('noise');
  assert.match(info.usage, /^noise \[--rounds 21\] \[--budget 90\]/);
  assert.ok(info.examples.length >= 2);
  assert.ok(Object.keys(info.flags).some((flag) => flag.startsWith('rounds')));
  assert.match(info.flags['rounds N'], /8–40/);
  assert.equal(info.impact, 'run');
  assert.ok(helpData().commands.includes('noise'));
  // --rounds means editing rounds (1 to 4) everywhere else
  assert.match(helpData('go').flags['rounds N'], /1–4/);

  const quiet = guide({ action: 'noise', noise: shape(steady) });
  assert.equal(quiet.outcome, 'measured');
  assert.deepEqual(
    quiet.actions.map((a) => a.command),
    ['scan'],
  );
  assert.deepEqual(quiet.actions[0].args, { argv: ['node', 'work.mjs'] });
  assert.deepEqual(quiet.actions[0].argv, ['fast', 'scan', '--', 'node', 'work.mjs']);
  assert.equal(guide({ action: 'noise', noise: shape(middling) }).actions[0].command, 'scan');

  const noisy = guide({ action: 'noise', noise: shape(jumpy) });
  assert.deepEqual(
    noisy.actions.map((a) => a.command),
    ['noise', 'scan'],
  );
  assert.match(noisy.actions[0].title, /after closing other programs/);
  assert.equal(noisy.actions[0].effect, 'run');
  assert.equal(noisy.actions[0].tool, 'fast_noise');
  assert.deepEqual(noisy.actions[0].argv, ['fast', 'noise', '--', 'node', 'work.mjs']);

  // --rounds in a follow-up is the CLI flag, not the internal name
  assert.deepEqual(action('noise', 'Again', { noiseRounds: 12, budget: 60 }).argv, [
    'fast',
    'noise',
    '--rounds',
    '12',
    '--budget',
    '60',
  ]);
  // a compact answer keeps the curve and drops the raw runs
  const small = compact(guide({ action: 'noise', noise: shape(steady) }));
  assert.equal(small.noise.samples, undefined);
  assert.equal(small.noise.curve.length, 10);
  assert.equal(small.noise.rating, 'quiet');
});

test('the terminal view is a few lines, then a small table, and fits narrow screens', () => {
  const view = guide({ action: 'noise', noise: shape(middling) });
  for (const width of [90, 60, 40]) {
    const saved = process.stdout.columns;
    process.stdout.columns = width + 2;
    try {
      const text = stripVTControlCharacters(render(view)).split('\n');
      assert.ok(
        text.every((line) => columns(line) <= width + 2),
        width + ' ' + text.join('|'),
      );
      const body = text.join('\n');
      assert.match(body, /Steadiness/);
      assert.match(body, /Smallest gain/);
      assert.match(body, /12%/);
      assert.match(body, /Rating/);
      assert.match(body, /usable/);
      assert.match(body, /Advice/);
      // one table row per gain on the grid
      assert.equal(text.filter((line) => /^\s+\d+%\s+\d+%/.test(line)).length, 10, body);
    } finally {
      process.stdout.columns = saved;
    }
  }
});

test('wrong input is refused before anything runs, with the flag the person typed', () => {
  const box = mkdtempSync(join(tmpdir(), 'fa noise '));
  try {
    const project = join(box, 'project');
    mkdirSync(project);
    const run = (...args) =>
      spawnSync(process.execPath, [cli, '--cwd', project, ...args], {
        encoding: 'utf8',
        windowsHide: true,
        timeout: 30000,
        env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') },
      });
    for (const [args, message] of [
      [['noise', '--rounds', '5'], /--rounds must be a whole number from 8 to 40/],
      [['noise', '--rounds', '41'], /--rounds must be a whole number from 8 to 40/],
      [['noise', '--rounds', 'many'], /--rounds must be a whole number from 8 to 40/],
      [['noise', '--budget', 'long'], /--budget must be a duration from 1 second to 24 hours/],
      [['noise', '--gain', '5', '--', 'node', '-v'], /× noise does not take --gain\.\n/],
      [['noise', '--runs', '7', '--', 'node', '-v'], /× noise does not take --runs\.\n/],
      [['scan', '--budget', '30', '--', 'node', '-v'], /--deep and --budget with optimize/],
      [['scan', '--rounds', '9', '--', 'node', '-v'], /rounds/],
    ]) {
      const result = run(...args);
      assert.equal(result.status, 1, args.join(' ') + result.stdout);
      assert.match(result.stderr, message, args.join(' '));
    }
    const missing = run('noise', '--json');
    assert.equal(missing.status, 1);
    assert.match(JSON.parse(missing.stdout).error.message, /./);
  } finally {
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  }
});

test(
  'one real run takes repeated timings of an unchanged command and replays sessions from them',
  { timeout: 120000 },
  () => {
    const box = mkdtempSync(join(tmpdir(), 'fa noise '));
    try {
      const project = join(box, 'project');
      mkdirSync(project);
      writeFileSync(
        join(project, 'work.mjs'),
        'let s = 0;\nfor (let i = 0; i < 200000; i++) s += i % 7;\nconsole.log(s);\n',
      );
      const env = { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') };
      const run = (...args) =>
        spawnSync(process.execPath, [cli, '--cwd', project, ...args, '--', process.execPath, 'work.mjs'], {
          encoding: 'utf8',
          windowsHide: true,
          timeout: 110000,
          env,
        });
      const result = run('noise', '--rounds', '8', '--json');
      assert.equal(result.status, 0, result.stderr + result.stdout);
      const view = JSON.parse(result.stdout);
      assert.equal(view.schema, 1);
      assert.equal(view.action, 'noise');
      const noise = view.noise;
      assert.equal(noise.rounds, 8);
      assert.equal(noise.runs, 24);
      assert.equal(noise.samples.length, 24);
      assert.ok(noise.samples.every((s) => s > 0 && s < 60));
      assert.equal(noise.budgetLimited, false);
      assert.equal(noise.command.at(-1), 'work.mjs');
      assert.deepEqual(Object.keys(noise.seconds).sort(), ['max', 'median', 'min', 'p90']);
      assert.ok(noise.seconds.min <= noise.seconds.median && noise.seconds.median <= noise.seconds.max);
      assert.ok(noise.spread >= 0);
      assert.equal(noise.curve.length, 10);
      assert.deepEqual(
        noise.curve.map((row) => row.gain),
        grid,
      );
      assert.ok(
        noise.curve.every((row) => row.kept >= 0 && row.kept <= 1 && row.rounds >= 3 && row.rounds <= 21),
      );
      assert.ok(noise.sessions >= 400);
      // 24 runs cannot give twelve different starts for a session of up to 63 runs
      assert.equal(noise.wrapped, true);
      assert.ok(['quiet', 'usable', 'noisy'].includes(noise.rating));
      assert.ok(
        noise.falseKeeps < 0.5,
        'no gain was given, so most sessions must not keep it: ' + noise.falseKeeps,
      );
      assert.equal(noise.rating, rate(noise.provable.gain));
      assert.ok(noise.advice.length >= 1);
      assert.equal(view.outcome, 'measured');
      assert.ok(view.actions.some((a) => a.command === 'scan'));
    } finally {
      rmSync(box, { recursive: true, force: true, maxRetries: 5 });
    }
  },
);

test('an inconclusive timing suggests noise for the same session, next to the other suggestions', () => {
  const timing = {
    before: 0.388,
    after: 0.346,
    low: 1.06,
    high: 1.19,
    noise: 0.07,
    minGain: 0.03,
    speedup: 1.12,
    samples: { base: Array(21).fill(0.388) },
  };
  const attempt = (reason) => ({
    id: 'a1',
    focus: { file: 'a.mjs', name: 'f', line: 1 },
    choice: { language: 'javascript', strategy: 'cache' },
    result: { status: 'inconclusive', reason, timing },
  });
  const view = guide({
    action: 'verify',
    session: 'mxw7-abc',
    attempt: attempt('gain did not clear noise and minimum gain'),
  });
  assert.equal(view.outcome, 'inconclusive');
  const found = view.actions.find((a) => a.command === 'noise');
  assert.equal(found.title, 'See the smallest gain that can be proven here');
  assert.equal(found.effect, 'run');
  assert.equal(found.tool, 'fast_noise');
  assert.deepEqual(found.args, { session: 'mxw7-abc' });
  assert.deepEqual(found.argv, ['fast', 'noise', '--session', 'mxw7-abc']);
  // the suggestions that were there before are still there, in the same order, and noise comes after them
  const others = view.actions.filter((a) => a.command !== 'noise').map((a) => a.command);
  assert.deepEqual(others, ['verify', 'report', 'plan']);
  assert.equal(view.actions.at(-1).command, 'noise');
  assert.equal(view.actions[0].command, 'verify');
  // an agent reaches it through fast_resources
  const routed = mapMcpActions(view).actions.find((a) => a.command === 'noise');
  assert.equal(routed.tool, 'fast_resources');
  assert.deepEqual(routed.args, { session: 'mxw7-abc', action: 'noise' });
  // other reasons for an inconclusive result are not about the noise of the clock
  const memory = guide({
    action: 'verify',
    session: 'mxw7-abc',
    attempt: attempt('missing peak memory samples'),
  });
  assert.ok(!memory.actions.some((a) => a.command === 'noise'));
  // without a session there is nothing for noise to take the command from
  const unsaved = guide({
    action: 'verify',
    attempt: attempt('gain did not clear noise and minimum gain'),
  });
  assert.ok(!unsaved.actions.some((a) => a.command === 'noise'));
});

test('a session that measured a service scenario is not sent to noise, which would refuse it', () => {
  const attempt = {
    id: 'a1',
    focus: { file: 'a.mjs', name: 'f', line: 1 },
    choice: { language: 'javascript', strategy: 'cache' },
    result: {
      status: 'inconclusive',
      reason: 'gain did not clear noise and minimum gain',
      timing: {
        before: 0.388,
        after: 0.346,
        low: 1.06,
        high: 1.19,
        noise: 0.07,
        minGain: 0.03,
        speedup: 1.12,
        samples: { base: Array(21).fill(0.388) },
      },
    },
  };
  const view = (extra) => guide({ action: 'verify', session: 'mxw7-abc', attempt, ...extra });
  // the same result, with and without a scenario: only the scenario takes noise away
  const command = view({});
  const service = view({ scenario: 'fast-service.json' });
  assert.ok(command.actions.some((a) => a.command === 'noise'));
  assert.ok(!service.actions.some((a) => a.command === 'noise'));
  assert.deepEqual(
    service.actions.map((a) => a.command),
    command.actions.map((a) => a.command).filter((c) => c !== 'noise'),
  );
  assert.equal(service.outcome, 'inconclusive');
  // and noise really does refuse such a session, so the two stay in step
  assert.throws(
    () => selectorOf({ id: 'mxw7-abc', request: { scenario: 'fast-service.json' } }),
    /measured a local service scenario/,
  );
});

test('the command of a saved session comes back the way its scan chose it, or the kind is named', () => {
  const of = (request) => selectorOf({ id: 'mxw7-abc', request });
  assert.deepEqual(of({ argv: ['node', 'work.mjs'] }), { argv: ['node', 'work.mjs'] });
  assert.deepEqual(of({ workload: 'catalog' }), { workload: 'catalog' });
  assert.deepEqual(of({ script: 'bench', workspace: 'packages/app', noInfer: true }), {
    script: 'bench',
    workspace: 'packages/app',
    noInfer: true,
  });
  // a scan with no choice at all used the project's own default, and so does noise
  assert.deepEqual(of({}), {});
  assert.deepEqual(of({ argv: [] }), {});
  // options that only shaped the scan are not part of the command
  assert.deepEqual(of({ argv: ['python', 'app.py'], quick: true, whole: true, runs: 5 }), {
    argv: ['python', 'app.py'],
  });
  // a service scenario runs a driver, not a command: say so and point to what does measure it
  assert.throws(
    () => of({ scenario: 'fast-service.json', argv: ['node', 'driver.js', 'fast-service.json'] }),
    /Session mxw7-abc measured a local service scenario \(fast-service\.json\).*resources --scenario fast-service\.json/,
  );
});

test(
  'noise --session times the command a saved scan used, and refuses a second way to choose it',
  { timeout: 120000 },
  () => {
    const box = mkdtempSync(join(tmpdir(), 'fa noise '));
    try {
      const project = join(box, 'project');
      mkdirSync(project);
      writeFileSync(
        join(project, 'work.mjs'),
        'let s = 0;\nfor (let i = 0; i < 200000; i++) s += i % 7;\nconsole.log(s);\n',
      );
      const env = { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') };
      const run = (...args) =>
        spawnSync(process.execPath, [cli, '--cwd', project, ...args], {
          encoding: 'utf8',
          windowsHide: true,
          timeout: 110000,
          env,
        });
      const scanned = run('scan', '--quick', '--json', '--', process.execPath, 'work.mjs');
      assert.equal(scanned.status, 0, scanned.stderr + scanned.stdout);
      const id = JSON.parse(scanned.stdout).session;
      assert.match(id, /^[\w-]+$/);

      const result = run('noise', '--session', id, '--rounds', '8', '--json');
      assert.equal(result.status, 0, result.stderr + result.stdout);
      const { noise } = JSON.parse(result.stdout);
      assert.equal(noise.session, id);
      assert.deepEqual(noise.selector, { argv: [process.execPath, 'work.mjs'] });
      assert.equal(noise.command.at(-1), 'work.mjs');
      assert.equal(noise.rounds, 8);
      assert.equal(noise.runs, 24);
      assert.equal(noise.samples.length, 24);
      // the terminal view says where the command came from
      const shown = run('noise', '--session', id, '--rounds', '8');
      assert.equal(shown.status, 0, shown.stderr);
      assert.match(stripVTControlCharacters(shown.stdout), new RegExp('Command taken from session ' + id));

      for (const [args, message] of [
        [['noise', '--session', 'no-such-session'], /No session no-such-session in this project/],
        [['noise', '--session', '../escape'], /× --session must be a session ID as history lists it\.\n/],
        [['noise', '--session', id, '--', 'node', '-v'], /Use --session without a command/],
        [['noise', '--session', id, '--script', 'bench'], /Use --session without a command/],
        [['noise', '--session', id, '--workload', 'catalog'], /Use --session without a command/],
      ]) {
        const bad = run(...args);
        assert.equal(bad.status, 1, args.join(' ') + bad.stdout);
        assert.match(bad.stderr, message, args.join(' '));
      }
    } finally {
      rmSync(box, { recursive: true, force: true, maxRetries: 5 });
    }
  },
);
