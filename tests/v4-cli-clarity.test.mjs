import assert from 'node:assert/strict';
import test from 'node:test';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { guide } from '../dist/guidance.js';
import { action } from '../dist/commands.js';
import { homeFor, safeContinuations } from '../dist/console.js';
import { MenuState, menuFrame } from '../dist/menu.js';
import { columns, plain } from '../dist/terminal.js';
import { render } from '../dist/ui.js';
import { report } from '../dist/report.js';

const timing = {
  before: 1.5,
  after: 1,
  speedup: 1.5,
  minGain: 0.03,
  low: 1.41,
  high: 1.6,
  noise: 0.08,
  memoryRatio: null,
  samples: { base: [1.5, 1.5, 1.5], trial: [1, 1, 1], control: [1.5, 1.5, 1.5] },
};
const trial = (result = {}) => ({
  id: 'a1',
  paths: ['src/build.js'],
  focus: { name: 'group', file: 'src/build.js', line: 9 },
  choice: { strategy: 'cache', language: 'javascript' },
  result: { status: 'keep', reason: 'checked', timing, ...result },
});
const view = (a, extra = {}) =>
  guide({
    action: 'status',
    attempts: [a],
    session: 'app',
    ...(a.result.status === 'keep' ? { winner: a.id } : {}),
    ...extra,
  });
const output = (v, ...args) =>
  render(v, ...args)
    .split('\n')
    .map(plain)
    .join('\n');

test('a time comparison includes the per-run difference, evidence and files while preserving machine data', () => {
  const v = view(trial({ observed: { stdout: 'filtered', files: 1, state: 0 } }));
  const saved = structuredClone(v);
  const text = output(v);
  assert.match(text, /500\.0 ms less \(33\.3%\)/);
  assert.match(text, /Patch\s+src\/build\.js/);
  assert.match(text, /3 runs per version/);
  assert.match(text, /filtered output matched · 1 output file/);
  assert.match(text, /Your project is unchanged/);
  assert.match(text, /Review the winning patch/);
  assert.doesNotMatch(text, /95% interval/);
  assert.match(output(v, true), /95% interval/);
  assert.deepEqual(v, saved);
});

test('review, apply and undo include build outputs outside the patch without printing file hashes', () => {
  const attempt = trial();
  attempt.files = {
    'src/build.js': ['old-digest', 'new-digest'],
    'native/tool.node': [null, 'build-digest'],
  };
  const review = output({ action: 'diff', attempt, diff: '-original\n+replacement' });
  const applied = output({ action: 'apply', attempt });
  const undone = output({ action: 'undo', attempt });
  assert.match(review, /Build outputs included with this patch · native\/tool\.node/);
  assert.match(applied, /Updated · src\/build\.js/);
  assert.match(applied, /Added · native\/tool\.node/);
  assert.match(undone, /Restored · src\/build\.js/);
  assert.match(undone, /Removed · native\/tool\.node/);
  assert.doesNotMatch(review + applied + undone, /digest/);
});

test('a report does not substitute a time win for an unavailable resource goal', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-missing-goal-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const a = trial({
    status: 'inconclusive',
    reason: 'missing resource readings. Try a longer workload',
    timing: { ...timing, goal: 'cpu', resources: { cpu: null } },
  });
  const session = {
    id: 'app',
    root,
    created: '2026',
    attempts: [a],
    scan: {
      command: 'node task.js',
      workload: 'test',
      seconds: 1.5,
      level: 'workload',
      files: 1,
      symbols: 2,
      hot: [],
      flame: [],
    },
  };
  const html = readFileSync(report(session, root), 'utf8');
  assert.match(html, /<em class="tentative">Unavailable<\/em>/);
  assert.match(html, /CPU time unavailable for this command/);
  assert.doesNotMatch(html, /saved per run|Verified gain/);
  assert.match(readFileSync(join(root, 'PROOF.md'), 'utf8'), /CPU time unavailable for this command/);
  assert.equal(
    JSON.parse(readFileSync(join(root, 'report.json'), 'utf8')).attempts[0].result.timing.speedup,
    1.5,
  );
});

test('the goal and its costs stay distinct, even with no readings or a zero reference', () => {
  const mib = 2 ** 20;
  const memory = { before: 100 * mib, after: 30 * mib, unit: 'bytes', saving: 0.7 };
  const t = {
    ...timing,
    goal: 'memory',
    maxSlowdown: 0.05,
    before: 1,
    after: 1.025,
    speedup: 1 / 1.025,
    resources: { memory },
  };
  const text = output(view(trial({ timing: t })));
  assert.match(text, /70\.0 MiB less \(70\.0%\)/);
  assert.match(text, /Elapsed time\s+1\.000 s → 1\.025 s · 25\.0 ms more \(2\.5%\)/);
  assert.match(text, /Allowed slowdown 5\.0%/);
  const missing = output(
    view(
      trial({
        status: 'inconclusive',
        reason: 'GPU counters cover only the direct process and the workload started children',
        timing: { ...timing, goal: 'gpu', resources: { gpu: null } },
      }),
    ),
  );
  assert.match(missing, /GPU engine time unavailable/);
  assert.match(missing, /Run the GPU program directly/);
  assert.doesNotMatch(missing, /speedup|Verified|[0-9]× speed/);
  const zero = output(
    view(
      trial({
        status: 'rejected',
        reason: 'the candidate used more of the selected resource',
        timing: { ...t, resources: { memory: { ...memory, before: 0 } } },
      }),
    ),
  );
  assert.match(zero, /30\.0 MiB more/);
  assert.doesNotMatch(zero, /NaN|Infinity|MiB more \(/);
});

test('the reason and recovery come before scan and plan details with no claim that a changed output passed', () => {
  const reason = 'candidate output, state or exit status differs from original';
  const a = trial({ status: 'rejected', reason, timing: undefined });
  const scan = {
    command: 'node build.js',
    level: 'replay',
    hot: [],
    files: 1,
    symbols: 4,
    seconds: 1,
    issues: [],
    notes: [],
    stdoutChecks: { census: false },
  };
  const v = view(a, {
    action: 'optimize',
    scan,
    plan: { focus: a.focus, mode: 'native', choices: [], warnings: [] },
  });
  const text = output(v);
  assert.match(text, /Rejected/);
  assert.match(text, /Compare both versions with the same input/);
  assert.match(text, /Output changed while counting calls/);
  assert.doesNotMatch(text, /✓|Where the time goes|Options  \/|output matched|apply --/);
  const details = output(v, true);
  assert.ok(details.includes(reason));
  assert.ok(details.indexOf('Rejected') < details.indexOf('Where the time goes'));
  const verify = output(guide({ action: 'verify', session: 's', attempt: a }));
  assert.equal(verify.match(/exit status/g)?.length, 1);
  assert.match(verify, /Retry after revising the trial/);
});

test('the guided view fits a small terminal without hiding the outcome or percentage', (t) => {
  const old = Object.getOwnPropertyDescriptor(process.stdout, 'columns');
  t.after(() => {
    if (old) Object.defineProperty(process.stdout, 'columns', old);
    else delete process.stdout.columns;
  });
  const a = trial({ observed: { stdout: 'ignored', files: 1, state: 0 } });
  a.choice.rewrite = { title: 'Turn repeated lookups into a single pass through the list' };
  for (const width of [28, 32, 35, 38, 44, 55, 61, 72, 82]) {
    Object.defineProperty(process.stdout, 'columns', { value: width + 2, configurable: true });
    const text = output(view(a), false, true);
    for (const line of text.split('\n')) assert.ok(columns(line) <= width, width + ' ' + line);
    assert.match(text, /33\.3%/);
    assert.match(text, /Standard output ignored/);
    assert.doesNotMatch(text, /Next |--details|output matched/);
  }
});

test('unverified limits lead the resource report and missing counters never look like zero', () => {
  const resources = {
    runs: 3,
    seconds: 1,
    samples: [1, 1, 1],
    outputChecked: true,
    scope: {},
    metrics: { memory: null, cpu: null, read: { unit: 'bytes', median: 0, samples: [0, 0, 0] } },
    limits: {
      status: 'inconclusive',
      checks: [
        {
          status: 'unavailable',
          metric: 'cpu',
          requested: '100ms',
          observedMax: null,
        },
      ],
    },
  };
  const text = output(guide({ action: 'resources', resources }), true);
  assert.match(text, /Could not verify every limit/);
  assert.ok(text.indexOf('100ms limit unverified') < text.indexOf('Output checks passed'));
  assert.match(text, /Unavailable for this command · Peak memory/);
  assert.match(text, /Read I\/O\s+0 B/);
  assert.doesNotMatch(text, /undefined|NaN|All limits met/);
});

test('the project menu and its search surface only plan previews and retain full narrow labels', () => {
  const { home, more } = homeFor(undefined, { plan: true, git: true });
  assert.equal(home[0].value, 'check');
  assert.ok(!homeFor(undefined, {}).home.some((i) => i.value === 'check'));
  const search = new MenuState('Project', home, more);
  search.search('slow function');
  assert.equal(search.current.value, 'scan');
  search.search('example');
  assert.equal(search.current.value, 'demo');
  const actions = [
    action('check', 'Review', { dryRun: true }),
    action('check', 'Execute'),
    action('apply', 'Write'),
  ];
  assert.deepEqual(safeContinuations({ actions }), [actions[0]]);
  const selected = new MenuState('Project', [
    { value: 'a', label: 'Compare with a Git commit', hint: 'Check for slowdowns' },
  ]);
  const { lines } = menuFrame(selected, 28, 14);
  assert.ok(lines.every((l) => columns(l) <= 28));
  assert.match(lines.map(plain).join('\n'), /Compare with a Git commit/);
});

test('project previews keep argument boundaries and show human units, then distinguish all outcomes', () => {
  const check = {
    path: 'fast-checks.json',
    status: 'preview',
    summary: 'No project commands ran.',
    runsCode: true,
    results: [
      {
        id: 'bench',
        kind: 'guard',
        status: 'preview',
        config: {
          argv: ['node', 'a  b.mjs', '', 'stop\nhere', '\x1b[2J'],
          slowdown: 0.03,
          base: 'HEAD',
        },
      },
    ],
  };
  const text = output({ action: 'check', check });
  assert.match(text, /node 'a  b\.mjs' '' "stop\\nhere" "\\u001b\[2J"/);
  assert.match(text, /Allowed slowdown\s+3%/);
  assert.doesNotMatch(text, /"argv"|Run these checks/);
  const done = output({
    action: 'check',
    check: {
      ...check,
      status: 'error',
      summary: '1 of 4 checks passed',
      results: ['pass', 'fail', 'inconclusive', 'error'].map((status) => ({
        id: 'bench-' + status,
        status,
        kind: 'size',
        summary: 'Files checked.',
        config: { argv: ['HIDDEN'] },
        ...(status === 'error' ? { error: { hint: 'Check the file path.' } } : {}),
      })),
    },
  });
  for (const label of ['Passed', 'Failed', 'Inconclusive', 'Could not run'])
    assert.ok(done.includes(label + ' · bench-'));
  assert.match(done, /Check the file path/);
  assert.doesNotMatch(done, /HIDDEN/);
});

test('a Git comparison opens with its verdict and calls a change only what is outside the noise', () => {
  const row = { candidate: 'WORKTREE', status: 'pass', reason: 'The full interval is within the limit.' };
  const samples = { base: [1, 1, 1], trial: [0.5, 0.5, 0.5], control: [1, 1, 1] };
  const guard = (status, extra) =>
    output({
      action: 'guard',
      regression: {
        status,
        summary: 'unused',
        workload: 'adhoc',
        dependencies: 'current',
        baseline: 'b7604440b1a7ffff',
        candidate: 'WORKTREE',
        slowdown: 0.05,
        comparisons: [{ ...row, status, ...extra }],
      },
    });
  const timed = { before: 1, noise: 0.03, samples };
  const faster = guard('pass', { ...timed, after: 0.5, change: -0.5, low: -0.52, high: -0.48 });
  assert.match(faster, /✓ Within the limit\s+50\.0% less time/);
  assert.match(faster, /At most 5\.0% more time/);
  assert.match(
    guard('pass', { ...timed, after: 0.99, change: -0.01, low: -0.03, high: 0.01 }),
    /no clear change/,
  );
  assert.match(
    guard('regression', { ...timed, after: 2, change: 1, low: 0.9, high: 1.1 }),
    /✗ Regression\s+100\.0% more time/,
  );
  assert.doesNotMatch(guard('mismatch', { reason: 'Output changed.' }), /undefined|NaN/);
});
