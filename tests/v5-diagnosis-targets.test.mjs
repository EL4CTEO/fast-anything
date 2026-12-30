import { test } from 'node:test';
import assert from 'node:assert/strict';
import { diagnosis, profileOptions } from '../dist/diagnosis.js';
import { shortAnswer } from '../dist/compact.js';
import { visibleScan } from '../dist/engine/state.js';

function measured(file, name, share) {
  return {
    symbol: { file, line: 1, name },
    known: true,
    sampled: true,
    self: share,
    total: share,
    share,
    calls: 50_000,
    distinct: null,
  };
}
const driver = measured('bench.mjs', 'run', 0.1);
const helper = measured('lib/paths.ts', 'directory', 0.05);
const profile = (hot, details = {}) => ({
  session: 's1',
  scan: visibleScan({
    level: 'replay',
    seconds: 1,
    issues: [],
    notes: [],
    hot,
    ...details,
  }),
});

test('a measured helper and its caller survive the three-location cutoff ahead of a workload driver', () => {
  const links = {
    'lib/paths.ts::directory': {
      callers: [{ seconds: 0.05, symbol: { file: 'items.ts', name: 'describeItem', line: 5 } }],
      callees: [],
      sites: [],
      io: [],
      effects: [],
      patterns: [],
    },
  };
  const view = profile(
    [measured('rank.ts', 'rank', 0.3), measured('score.ts', 'score', 0.2), driver, helper],
    { links },
  );
  const result = diagnosis(view, 60);
  assert.deepEqual(
    result.hot.map((h) => h.focus),
    ['rank.ts::rank', 'score.ts::score', 'lib/paths.ts::directory'],
  );
  assert.match(result.hot[2].experiment, /describeItem/);
  assert.equal(result.hot[2].calls, 50_000);
  assert.equal(result.hot[2].selfShare, 0.05);
  assert.equal(result.actions[0].args.whole, true);
  assert.equal(view.scan.opportunities[2].focus.file, 'bench.mjs');
});

test('whole-command file candidates respect the invocation, checks and benchmark directories', () => {
  const hot = ['tools/entry.py', 'tools/tester.py', 'benchmarks/input.py', 'app.py'].map((file) =>
    measured(file, '[workload]', 0),
  );
  const view = profile(hot, { level: 'workload' });
  view.execution = { argv: ['python', '.\\tools\\entry.py'], test: ['python', './tools/tester.py'] };
  const result = diagnosis(view, 60);
  assert.deepEqual(result.candidates, ['app.py']);
  assert.deepEqual(result.hot, []);
});

test('driver-only measurements, replay and built-in changes retain their own scope', () => {
  const driverOnly = diagnosis(profile([driver]), 60);
  assert.equal(driverOnly.hot[0].focus, 'bench.mjs::run');
  assert.equal(driverOnly.hot[0].readOnly, true);
  assert.equal(driverOnly.hot[0].experiment, undefined);
  assert.ok(driverOnly.actions.every((action) => action.effect === 'read'));
  const mixed = diagnosis({ ...profile([driver, helper]), summary: 'Start with run.' }, 60);
  assert.match(mixed.summary, /lib\/paths.ts::directory/);
  assert.equal(mixed.hot.length, 1);
  const replay = diagnosis(profile([driver, helper], { callReplay: { target: driver.symbol } }), 60);
  assert.equal(replay.hot[0].focus, 'bench.mjs::run');
  assert.equal(replay.actions[0].tool, 'fast_prepare');
  const rewrite = { strategy: 'index', title: 'Index lookup', reason: 'Reduce repeated scans.' };
  const builtIn = diagnosis(profile([{ ...driver, rewrites: [rewrite] }, helper]), 60);
  assert.equal(builtIn.hot[0].focus, 'bench.mjs::run');
  assert.equal(builtIn.actions[0].args.focus, builtIn.hot[0].focus);
  const unstable = diagnosis(profile([driver, helper], { stdoutChecks: { profile: false } }), 60);
  assert.equal(unstable.hot[0].focus, 'bench.mjs::run');
  assert.deepEqual(unstable.actions, []);
});

test('short direct scans explain lost census evidence and the cost of restoring it', () => {
  const request = { argv: ['python', '-u', 'runner.py'], test: ['python', 'checks.py'] };
  assert.equal(profileOptions(request, 90).quick, true);
  assert.equal(profileOptions(request, 91).quick, undefined);
  assert.equal(profileOptions({ argv: ['python', '-c', 'print(1)', 'runner.py'] }, 90).quick, undefined);
  assert.equal(profileOptions({ argv: ['./native.exe', 'runner.py'] }, 90).quick, undefined);
  const view = profile([helper], {
    quick: true,
    buildSeconds: 2,
    profileSeconds: 3,
    phases: { snapshotMs: 2000, workerMs: 10_000, analysisMs: 3000 },
  });
  const result = diagnosis(view, 17, request);
  assert.match(result.quickCoverage.limits, /skipped the call and argument census.*partial dependency map/);
  assert.equal(result.quickCoverage.estimatedCensusSeconds, 3);
  assert.equal(result.quickCoverage.estimatedFullScanSeconds, 18);
  assert.equal(result.quickCoverage.next, undefined);
  assert.deepEqual(diagnosis(view, 18, request).quickCoverage.next.args, {
    ...request,
    quick: false,
    compact: true,
  });
  assert.match(shortAnswer(view).scan.quickCoverage.limits, /argument census/);
});

test('architecture evidence stays bounded and skips the locked entry point', () => {
  const hot = [
    driver,
    helper,
    measured('lib/input.ts', 'read', 0.02),
    measured('lib/output.ts', 'write', 0.01),
  ];
  const architecture = {
    opportunities: hot.map(({ symbol }) => ({
      kind: 'hot-chain',
      title: 'Trace work through three functions',
      focus: symbol,
      related: [],
      basis: 'sampled',
      evidence: 'Sampled call pairs link this path.',
      experiment: 'Trace one input through both calls.',
      caution: 'Confirm the full path.',
      validation: 'Compare output on duplicate inputs.',
      edges: [
        {
          caller: symbol,
          callee: helper.symbol,
          seconds: 0.02,
          sites: [2, 4, 6].map((line) => ({ file: symbol.file, line })),
        },
      ],
    })),
    notes: ['Inclusive samples can overlap.', 'Resolved sites describe source structure.'],
  };
  const view = { ...profile(hot), architecture };
  const result = diagnosis(view, 2, { argv: ['node', 'bench.mjs'] });
  assert.deepEqual(
    result.architecture.opportunities.map((o) => o.focus.file),
    ['lib/paths.ts', 'lib/input.ts'],
  );
  assert.deepEqual(
    result.architecture.opportunities[0].edges[0].sites.map((site) => site.line),
    [2, 4],
  );
  assert.equal(result.actions[0].args.action, 'context');
  assert.equal(result.actions[0].effect, 'read');
  assert.equal(result.actions[0].args.focus, 'lib/paths.ts::directory');
  assert.ok(shortAnswer(view).architecture.opportunities[0].edges[0].sites.length <= 2);
});

test('a child launch with unknown function time remains diagnostic and supplies no guessed command', () => {
  const wrapper = measured('tools/run.py', 'main', 0.8);
  const view = profile([wrapper], {
    command: 'python tools/run.py',
    quick: true,
    seconds: 3,
    childProcesses: [
      {
        command: 'renderer.exe',
        image: 'tools/renderer.exe',
        seconds: 2.8,
        count: 2,
        cpuSeconds: 2.6,
        cpuCount: 2,
        site: wrapper.symbol,
        line: 12,
        profiled: false,
      },
    ],
  });
  const result = diagnosis(view, 80, { argv: ['python', 'tools/run.py'] });
  assert.equal(result.command, 'python tools/run.py');
  assert.match(
    result.summary,
    /Subprocess.*tools\/renderer\.exe.*tools\/run\.py:12.*CPU was 2\.6 s.*Function time inside this child is unknown/,
  );
  assert.equal(result.hot[0].experiment, undefined);
  assert.equal(result.coach.step, 'attribute-child');
  assert.match(result.coach.why, /exact argv, working directory.*reviewed child argv/);
  assert.equal(result.quickCoverage.next, undefined);
  assert.ok(result.actions.every((action) => action.effect === 'read' && !action.args.argv));
  const native = { name: 'render_tiles', file: 'native/render.c', line: 42, samples: 45 };
  view.scan.childProcesses = [
    { command: 'cmd.exe', seconds: 3, count: 1, profiled: false },
    {
      ...view.scan.childProcesses[0],
      durationBasis: 'process',
      site: undefined,
      line: undefined,
      nativeFunctions: [native],
      nativeSamples: 64,
    },
  ];
  const attributed = diagnosis({ ...view, scan: { ...view.scan, level: 'workload' } }, 80);
  assert.match(attributed.summary, /Observed child tools\/renderer\.exe ran for 2\.8 s/);
  assert.match(attributed.summary, /Native child samples led by render_tiles/);
  assert.deepEqual(attributed.childProcesses[0].nativeFunctions, [native]);
});
