import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { collect } from '../dist/calls/index.js';
import { captureBudgetMs, diagnosis, verificationRuns } from '../dist/diagnosis.js';
import { visibleScan } from '../dist/engine/state.js';

// Use real Rust declaration discovery, stopping at the first probe boundary.
// No compiler or wall-clock race is needed to exercise a cold build.
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-probes-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  mkdirSync(join(dir, 'base'));
  writeFileSync(join(dir, 'base', 'main.rs'), 'fn plus(x: u32) -> u32 { x + 1 }\n');
  const symbol = { file: 'main.rs', name: 'plus', line: 1 };
  const scan = {
    seconds: 0.25,
    buildSeconds: 12,
    level: 'profile',
    hot: [{ symbol, known: true, self: 0.2, total: 0.2, share: 0.8 }],
    issues: [],
    notes: [],
  };
  return {
    vault: { dir: () => dir },
    session: { id: 's1', request: {}, scan },
    progress(message) {
      throw new Error(message);
    },
  };
}

test('capture reserves two probe pairs and the minimum paired comparison', () => {
  const scan = { seconds: 1, buildSeconds: 4, runs: 9 };
  // 10 seconds for capture, 10 for replay and ceil((8 + 2 + 3*3) / .72) for comparison.
  assert.equal(captureBudgetMs(scan, 46.9), 0);
  assert.equal(captureBudgetMs(scan, 47), 10_000);
  assert.equal(captureBudgetMs({ ...scan, profileSeconds: 99 }, 47), 10_000);
  assert.equal(captureBudgetMs({ ...scan, warmup: 3 }, 54.9), 0);
  assert.equal(captureBudgetMs({ ...scan, warmup: 3 }, 55), 10_000);
  assert.equal(verificationRuns(scan, 27), 3);
  assert.equal(verificationRuns(scan, 300), 9);
  assert.ok(captureBudgetMs({ seconds: 0.1 }, 60) > 0);
});

test('budget includes a third control run, two output checks and warmups on both sides', () => {
  const scan = { seconds: 2, buildSeconds: 3, runs: 20 };
  // Six rounds cost 36s after 6s building and 4s for reference and candidate.
  assert.equal(verificationRuns(scan, 64), 6);
  assert.equal(verificationRuns(scan, 63), 5);
  assert.equal(verificationRuns({ ...scan, warmup: 3 }, 64), 4);
  assert.equal(verificationRuns(scan, 64, 'probes'), 4);
  assert.equal(verificationRuns(scan, 64, 'recorder'), 5);
  assert.equal(verificationRuns(scan, 2), 3);
  assert.equal(verificationRuns(scan, 1000), 15);
});

test('a short diagnosis retains the measured location and a whole-command trial', async (t) => {
  const ctx = fixture(t);
  const { scan } = ctx.session;
  await collect(ctx, performance.now() + 50_000);
  const result = diagnosis({ session: 's1', scan: visibleScan(scan) }, 49);
  assert.equal(result.hot[0].focus, 'main.rs::plus');
  assert.equal(result.buildSeconds, 12);
  assert.equal(result.seconds, 0.25);
  assert.equal(result.outcome, 'measured');
  assert.match(result.warnings[0], /Skipped optional call replay/);
  assert.equal(result.actions[0].tool, 'fast_verify');
  assert.deepEqual(result.actions[0].requires, ['edits']);
  assert.deepEqual(result.actions[0].args, { session: 's1', whole: true, budget: 49, compact: true });

  scan.stdoutChecks = { baseline: false };
  assert.deepEqual(diagnosis({ session: 's1', scan: visibleScan(scan) }, 49).actions, []);
});

test('a file candidate stays unmeasured and a missing target is not a budget skip', async (t) => {
  const ctx = fixture(t);
  const { scan } = ctx.session;
  scan.level = 'workload';
  scan.hot = [{ symbol: { file: 'main.rs', name: '[workload]', line: 1 }, known: true }];
  await collect(ctx, performance.now() + 20_000);
  const result = diagnosis({ session: 's1', scan: visibleScan(scan) }, 19);
  assert.deepEqual(result.hot, []);
  assert.deepEqual(result.candidates, ['main.rs']);
  assert.match(result.warnings[0], /Skipped optional call replay/);
  scan.hot = [];
  scan.notes = [];
  await collect(ctx, performance.now() + 20_000);
  assert.deepEqual(scan.notes, []);
});

test('ordinary scans, affordable diagnosis and required replay still reach the probe', async (t) => {
  const ctx = fixture(t);
  await assert.rejects(collect(ctx), /Recording calls/);
  await assert.rejects(collect(ctx, performance.now() + 300_000), /Recording calls/);
  ctx.session.request.calls = true;
  await assert.rejects(collect(ctx, performance.now() - 1), /Recording calls/);
});

test('a slow optional probe can stop independently, user cancellation always wins', async (t) => {
  const ctx = fixture(t);
  const user = new AbortController();
  ctx.signal = user.signal;
  const probe = new AbortController();
  t.mock.method(AbortSignal, 'timeout', () => probe.signal);
  ctx.progress = () => probe.abort();
  await collect(ctx, performance.now() + 300_000);
  assert.equal(ctx.session.scan.callReplay, undefined);
  assert.equal(ctx.session.callDigest, undefined);
  assert.match(ctx.session.scan.notes[0], /ran out of time/);
  ctx.progress = () => user.abort(new Error('user cancelled'));
  await assert.rejects(collect(ctx, performance.now() + 300_000), /user cancelled/);
});

test('a short budget keeps manual verification and advises reusing the measured session', (t) => {
  const { scan } = fixture(t).session;
  const view = { session: 's1', scan: visibleScan({ ...scan, buildSeconds: 0, seconds: 6.66 }) };
  const brief = diagnosis(view, 25.9);
  assert.equal(brief.coach.step, 'review');
  assert.match(brief.coach.why, /25 s left.*reuse this session.*manually supervised/);
  assert.ok(brief.verificationBudget.minimumSeconds > 74);
  assert.equal(brief.verificationBudget.phases.rounds, 59.94);
  assert.equal(brief.actions[0].tool, 'fast_status');
  assert.equal(brief.actions[0].effect, 'read');
  assert.equal(brief.actions[0].args.session, 's1');
  assert.equal(diagnosis(view, brief.verificationBudget.minimumSeconds).coach.step, 'select');
  const replay = diagnosis(
    { ...view, scan: { ...view.scan, callReplay: { target: scan.hot[0].symbol } } },
    74,
  );
  assert.equal(replay.coach.step, 'review');
  assert.equal(replay.actions[0].tool, 'fast_prepare');
  assert.ok(diagnosis(view, 2).actions.every((a) => a.effect === 'read'));
});

test('a changed output identifies the failing stage and rules out edits', (t) => {
  const { scan } = fixture(t).session;
  for (const [stage, explanation] of [
    ['baseline', /original command/],
    ['profile', /during profiling/],
    ['census', /counting calls/],
  ]) {
    const data = visibleScan({ ...scan, stdoutChecks: { [stage]: false } });
    const d = diagnosis({ session: 's1', scan: data }, 300);
    assert.equal(d.coach.step, 'review');
    assert.match(d.coach.why, explanation);
    assert.equal(d.outcome, 'inconclusive');
    assert.deepEqual(d.actions, []);
    assert.equal(d.hot[0].focus, 'main.rs::plus');
    assert.ok(!('experiment' in d.hot[0]) && !('check' in d.hot[0]));
  }
});
