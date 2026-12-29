import assert from 'node:assert/strict';
import test from 'node:test';
import { tradeoffs } from '../dist/tradeoffs.js';
import { axisLabels, explainTradeoffs, measuredChange, stopNote } from '../dist/decision.js';

import { readFileSync, mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { choose, rankedTradeoffs } from '../dist/optimizer.js';
import { guide, compact } from '../dist/guidance.js';
import { report } from '../dist/report.js';
import { render } from '../dist/ui.js';
const MIB = 2 ** 20;
const flat = (before, after) => ({
  base: [before, before, before],
  trial: [after, after, after],
  control: [before, before, before],
});
const delta = (unit, before, after, low, high) => ({
  unit,
  before,
  after,
  ratio: after / before,
  saving: 1 - after / before,
  low,
  high,
  noise: 0,
  samples: flat(before, after),
});
// A passing attempt that satisfies every check in tradeoffs(): speed is [before, after, low, high].
function attempt(id, [before, after, low, high], resources) {
  const timing = {
    before,
    after,
    speedup: before / after,
    noise: 0.01,
    low,
    high,
    memoryRatio: null,
    minGain: 0.02,
    samples: flat(before, after),
    ...(resources ? { resources } : {}),
  };
  return {
    id,
    focus: { file: 'src/a.ts', name: 'work', line: 1 },
    choice: { strategy: 'local', language: 'typescript', reason: 'test', available: true, kind: 'local' },
    result: { status: 'keep', reason: 'verified', timing },
  };
}

const SPEED = [0.12, 0.1, 1.15, 1.25];
const efficient = (id) => attempt(id, SPEED, { memory: delta('bytes', 512 * MIB, 256 * MIB, 1.9, 2.1) });
const axes = ['speed', 'memory'];
const context = (root, attempts) => ({
  id: 's',
  root,
  created: '2026',
  objectives: axes,
  objective: { goal: 'speed' },
  scan: {
    level: 'workload',
    files: 1,
    symbols: 1,
    seconds: 0.12,
    command: 'node app.js',
    workload: 'test',
    hot: [],
    issues: [],
    flame: [],
    notes: [],
  },
  attempts,
});
function output(t, attempts, change = () => {}) {
  const root = mkdtempSync(join(tmpdir(), 'fa decision '));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
  const session = context(root, attempts);
  change(session);
  const winner = choose(session)?.id;
  const tradeoffs = rankedTradeoffs(session);
  const decision = explainTradeoffs(tradeoffs, attempts, session.search);
  const action = guide({
    action: 'status',
    winner,
    session: 's',
    attempts,
    tradeoffs,
    decision,
    search: session.search,
  });
  const html = readFileSync(report(session, root, winner), 'utf8');
  const md = readFileSync(join(root, 'PROOF.md'), 'utf8');
  const json = JSON.parse(readFileSync(join(root, 'report.json'), 'utf8'));
  const cli = render(action, true);
  assert.deepEqual(json.decision, JSON.parse(JSON.stringify(decision)));
  assert.deepEqual(compact(action).decision, decision);
  assert.equal(json.winner, winner);
  return { html, md, json, action, cli, decision };
}

test('the measured medians and the selection reason agree across the CLI and offline reports', (t) => {
  const a = efficient('a1');
  a.result.testCounts = { runner: 'node:test', before: 2, after: 2 };
  const b = attempt('a2', SPEED);
  const { html, md, cli, decision, action } = output(t, [a, b]);
  assert.equal(decision.kind, 'preferred');
  assert.equal(action.outcome, 'verified');
  assert.equal(action.actions[0].command, 'diff');
  assert.match(decision.method, /geometric mean/);
  assert.match(decision.method, /control noise/);
  assert.equal(decision.measurements[0], 'Elapsed time 120.0 ms → 100.0 ms (16.7% less)');
  assert.equal(decision.measurements[1], 'Peak memory 512.0 MiB → 256.0 MiB (50.0% less)');
  for (const doc of [html, md, cli]) {
    assert.ok(doc.includes(decision.headline));
    assert.match(doc, /Passing tests · node:test · 2 → 2/);
    assert.match(doc, /Excluded 1 patch \(a2\)/);
    assert.match(doc, /50.0% less/);
    assert.doesNotMatch(doc, /score [0-9.]+%/);
  }
  assert.ok(html.includes('href="#selection"'));
  assert.ok(html.includes('id="checks"'));
});

test('a tie stays inconclusive even when both primary timing checks passed', (t) => {
  const { html, md, cli, decision, action } = output(t, [efficient('a2'), efficient('a1')]);
  assert.equal(decision.kind, 'tie');
  assert.equal(action.outcome, 'inconclusive');
  assert.equal(action.winner, undefined);
  assert.equal(
    action.actions.some((x) => x.command === 'apply' || x.command === 'diff'),
    false,
  );
  for (const doc of [html, md, cli]) {
    assert.match(doc, /a1, a2 tied/);
    assert.doesNotMatch(doc, /Verified gain|Ready for review|Verified winner/);
  }
  assert.match(html, /No winner/);
});

test('missing resource readings produce a reason and keep the original untouched', (t) => {
  const { action, decision, html } = output(t, [attempt('a1', SPEED)]);
  assert.equal(decision.kind, 'empty');
  assert.equal(action.outcome, 'inconclusive');
  assert.match(action.summary, /unchanged/);
  assert.match(html, /Missing readings for Peak memory/);
  assert.equal(decision.measurements.length, 0);
  assert.equal(action.winner, undefined);
});

test('a faster trial can lose on memory, and a combined loss is never called a win', () => {
  const slower = attempt('a1', SPEED, { memory: delta('bytes', 128 * MIB, 256 * MIB, 0.47, 0.54) });
  const d = explainTradeoffs(tradeoffs([slower], axes), [slower]);
  assert.equal(d.kind, 'unclear');
  assert.match(d.measurements[1], /100.0% more/);
  assert.ok(d.details.some((x) => x.includes('normal variation')));
  const fast = attempt('a2', [0.2, 0.1, 1.8, 2.1], {
    memory: delta('bytes', 256 * MIB, 260 * MIB, 0.93, 1.1),
  });
  const pair = [efficient('a1'), fast];
  const compare = explainTradeoffs(tradeoffs(pair, axes), pair);
  assert.match(compare.headline, /a1 ranks first/);
  assert.ok(compare.details.some((s) => s.includes('a2 scored higher on Elapsed time')));
});

test('the report uses the last evaluated result when a new draft still awaits an edit', (t) => {
  const a = efficient('a1');
  a.result.status = 'rejected';
  a.result.reason = 'Fewer passing tests.';
  const draft = efficient('a2');
  delete draft.result;
  const { json, html } = output(t, [a, draft]);
  assert.equal(json.featured, 'a1');
  assert.match(html, /Rejected/);
  assert.doesNotMatch(html, /Ready for review/);
});

test('the plan and step descriptions are escaped in the report and inputs stay out of compact mode', (t) => {
  const a = efficient('a1');
  const attack = '</script><img src=x onerror=alert(0)>';
  const plan = {
    checks: 'suite.json',
    planHash: 'a'.repeat(64),
    steps: [{ id: 'limits', kind: 'resources' }],
    inputs: [{ path: 'secret.json', digest: 'b'.repeat(64) }],
  };
  a.reviewPlan = plan;
  a.result.suite = {
    status: 'pass',
    exitCode: 0,
    path: plan.checks,
    planHash: plan.planHash,
    summary: '1/1 checks passed.',
    results: [{ ...plan.steps[0], status: 'pass', summary: attack }],
  };
  const { html, md, json } = output(t, [a], (s) => {
    s.reviewPlan = plan;
  });
  for (const doc of [html, md]) {
    assert.ok(doc.includes('limits · pass'));
    assert.ok(!doc.includes(attack));
    assert.match(doc, /&lt;img/);
  }
  assert.equal(json.reviewPlan.planHash, plan.planHash);
  assert.equal(json.winner, 'a1');
  const small = compact({ reviewPlan: plan, search: { reviewPlan: plan }, attempt: a, attempts: [a] });
  assert.equal(small.reviewPlan.planHash, plan.planHash);
  assert.equal(small.attempts[0].suite.status, 'pass');
  assert.doesNotMatch(JSON.stringify(small), /secret\.json/);
});

test('display precision preserves small changes without claiming 100% savings', () => {
  const a = attempt('a1', SPEED, { memory: delta('bytes', 512 * MIB, 512 * MIB - 1, 1, 1.1) });
  assert.match(measuredChange(a, 'memory'), /536870912 B → 536870911 B \(under 0.1% less\)/);
  assert.doesNotMatch(measuredChange(a, 'memory'), /faster/);
  const tiny = attempt('a1', [1, 0.00001, 2, 200000]);
  assert.match(measuredChange(tiny, 'speed'), /over 99.9% less/);
  const saved = structuredClone(a);
  a.result.timing.before = 99;
  a.result.timing.after = 1;
  assert.equal(measuredChange(a, 'speed'), measuredChange(saved, 'speed'));
  a.result.timing.samples.base[0] = NaN;
  assert.equal(measuredChange(a, 'speed'), undefined);
  assert.equal(measuredChange(undefined, 'memory'), undefined);
  assert.equal(axisLabels.gpu, 'GPU engine time');
});

test('reasons use safe IDs and report only recorded budget counters', () => {
  const a = efficient('a1');
  const missing = attempt('bad\n<img>', SPEED);
  const d = explainTradeoffs(tradeoffs([a, missing], axes), [a, missing], {
    stop: 'budget',
    tried: 2,
    available: 4,
  });
  assert.doesNotMatch(JSON.stringify(d), /<img>/);
  assert.match(d.stop, /Tried 2 of 4/);
  assert.equal(stopNote({ stop: 'cancelled', tried: 5, available: 2 }), 'Search interrupted.');
  assert.equal(stopNote({ stop: 'exhausted' }), undefined);
  assert.equal(stopNote(undefined), undefined);
  const noDuplicate = explainTradeoffs(tradeoffs([a], axes), [a, a]);
  assert.deepEqual(noDuplicate.measurements, []);
});

test('a verified summary names surviving planted bugs instead of reading as a clean keep', () => {
  const thin = attempt('a1', SPEED);
  thin.result.replay = { recorded: 10, heldOut: 2, generated: 0, skipped: 0, caught: 1, mutants: 3 };
  const view = guide({ action: 'verify', session: 's', winner: 'a1', attempts: [thin] });
  assert.match(
    view.summary,
    /caught only 1 of 3 planted bugs: a pass on them proves little\. Your project is unchanged\./,
  );
  const full = attempt('a1', SPEED);
  full.result.replay = { recorded: 10, heldOut: 2, generated: 0, skipped: 0, caught: 3, mutants: 3 };
  assert.doesNotMatch(
    guide({ action: 'verify', session: 's', winner: 'a1', attempts: [full] }).summary,
    /planted bugs/,
  );
});
