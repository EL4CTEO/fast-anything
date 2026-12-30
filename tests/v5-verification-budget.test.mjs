import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { Engine } from '../dist/engine.js';
import {
  estimateVerification,
  verificationPreflight,
  verificationRunLimit,
} from '../dist/engine/verification-budget.js';
import { withTemporaryHome } from '../dist/workspace.js';

test('verification accounts for copies, checks, replay, warmup and every requested round', () => {
  const scan = {
    seconds: 2,
    buildSeconds: 4,
    warmup: 2,
    tests: true,
    verificationCosts: { copies: 3, configuredChecks: 13, draft: 1, probes: 18, round: 7 },
  };
  const estimate = estimateVerification(scan, {
    scope: 'probes',
    draft: true,
    runs: 5,
    confirmationRuns: 7,
  });
  assert.deepEqual(estimate.phases, {
    copies: 7,
    builds: 16,
    checks: 10,
    replay: 36,
    warmup: 16,
    output: 8,
    rounds: 84,
    review: 0,
  });
  assert.equal(estimate.estimatedChecks, false);
  assert.equal(estimate.minimumSeconds, 204);
  assert.ok(estimate.optimisticSeconds < estimate.minimumSeconds);
  const cold = estimateVerification(
    { ...scan, verificationCosts: { checkCount: 2 } },
    {
      scope: 'recorder',
      reviewSteps: 1,
    },
  );
  assert.equal(cold.estimatedChecks, true);
  assert.equal(cold.phases.checks, 8);
  assert.ok(cold.phases.replay > 0 && cold.phases.review > 0);
});

test('the ceiling reserves confirmation and never changes the three-round minimum', () => {
  const scan = { seconds: 1, buildSeconds: 4, verificationCosts: { copies: 2, probes: 10 } };
  const spent = { copies: true, probes: true };
  const whole = verificationRunLimit(scan, 90, { scope: 'whole' }, spent);
  const confirmed = verificationRunLimit(scan, 90, { scope: 'probes', confirmationRuns: 7 }, spent);
  assert.ok(confirmed < whole);
  assert.equal(verificationRunLimit(scan, 0.1, {}, spent), 3);
  assert.equal(verificationRunLimit(scan, 10_000, {}, spent), 100);
  assert.doesNotThrow(() => verificationPreflight(undefined, scan, { runs: 100 }));
  const quick = { seconds: 0.01, tests: true, phases: { snapshotMs: 2000 } };
  assert.ok(estimateVerification(quick).minimumSeconds > 1);
  assert.doesNotThrow(() => verificationPreflight(performance.now() + 1000, quick, {}));
});

test('an unaffordable whole trial stages edits and retries the same attempt manually', async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa-verify-budget-'));
  t.after(() => {
    assert.equal(resolve(box, '..'), resolve(tmpdir()));
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  const root = join(box, 'project');
  mkdirSync(root);
  const original = 'def value():\n    return 7\n';
  writeFileSync(join(root, 'app.py'), original);
  await withTemporaryHome(join(box, 'store'), async () => {
    const progress = [];
    const engine = new Engine(root, (step) => progress.push(step));
    const { vault } = engine;
    const { id, commit, tree, modules } = await vault.snapshot(undefined, undefined, false);
    vault.save({
      id,
      root: vault.root,
      commit,
      tree,
      modules,
      attempts: [],
      created: '2026-01-01T00:00:00.000Z',
      request: { whole: true, argv: ['python', 'bench.py'] },
      scan: {
        level: 'workload',
        seconds: 50,
        runs: 7,
        gain: 0.03,
        command: 'python bench.py',
        workload: 'default',
        tests: false,
        hot: [],
        flame: [],
        issues: [],
        notes: [],
        ports: false,
        files: 1,
        symbols: 0,
        probes: 0,
        languages: ['python'],
      },
    });
    const result = await engine.execute('verify', {
      session: id,
      whole: true,
      budget: 1,
      runs: 5,
      confirm: true,
      edits: [{ file: 'app.py', oldText: 'return 7', newText: 'return 9' }],
    });
    assert.equal(result.outcome, 'inconclusive');
    assert.equal(result.budget.status, 'insufficient');
    assert.equal(result.budget.rounds, 5);
    assert.equal(result.budget.confirmationRuns, 5);
    assert.equal(result.winner, undefined);
    assert.equal(result.confirmation.status, 'inconclusive');
    assert.deepEqual(progress, []);
    const a = result.attempt.id;
    const trial = join(vault.dir(id), a);
    assert.equal(existsSync(join(trial, 'edit')), false);
    assert.equal(existsSync(join(trial, 'draft-edits.json')), true);
    assert.deepEqual((await engine.execute('status', { session: id })).budget, result.budget);
    const resume = result.actions.find(({ command, args }) => command === 'verify' && !args.budget);
    assert.deepEqual(resume.args, { session: id, attempt: a, runs: 5 });

    // Cancel at the first verification gate, before any project command.
    const cancelled = new AbortController();
    const manual = new Engine(
      root,
      (step) => {
        if (step === 'Checking patch scope') cancelled.abort();
      },
      cancelled.signal,
    );
    await assert.rejects(manual.execute(resume.command, resume.args), /Verification cancelled/);
    assert.equal(existsSync(join(trial, 'draft-edits.json')), false);
    assert.equal(readFileSync(join(trial, 'edit', 'app.py'), 'utf8'), original.replace('7', '9'));
    assert.equal(readFileSync(join(root, 'app.py'), 'utf8'), original);
    assert.equal(vault.load(id).confirmation.runs, 5);
  });
});
