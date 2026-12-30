import { test } from 'node:test';
import assert from 'node:assert/strict';
import { guide } from '../dist/guidance.js';
import { render } from '../dist/ui.js';
import { helpData } from '../dist/help.js';
import { options } from '../dist/model.js';
import { shortAnswer } from '../dist/compact.js';
import { mapMcpActions, shortActions } from '../dist/mcp-routes.js';

const file = 'src/bin/report.rs';
const symbol = { file, name: '[workload]', line: 1 };
const scan = {
  command: 'cargo run --release --quiet --bin report -- --bench',
  level: 'workload',
  hot: [{ symbol }],
  notes: [],
  issues: [],
};
const draft = { id: 'a1', focus: symbol, implementation: 'custom', choice: { strategy: 'algorithm' } };
const session = 's1';
const saved = {
  session,
  attempts: [draft],
  currentAttempt: draft.id,
  search: { tried: 0, available: 1, stop: 'needs-edit' },
};

test('CLI and MCP explain what whole skips before the first scan', () => {
  for (const hint of [
    options.shape.whole.description,
    ...['scan', 'go', 'optimize'].map((cmd) => helpData(cmd).flags.whole),
  ]) {
    assert.match(hint, /skip function timing and replay/i);
    assert.match(hint, /omit for profiling/i);
    assert.match(hint, /focus/i);
  }
  assert.match(helpData('optimize').title, /needs-edit/);
});

test('compact scans keep build time separate from command time and omit unknown build times', () => {
  const view = { action: 'scan', session, scan: { ...scan, seconds: 0.125, buildSeconds: 14.5 } };
  const answer = shortAnswer(guide(view));
  assert.equal(answer.scan.seconds, 0.125);
  assert.equal(answer.scan.buildSeconds, 14.5);
  const old = JSON.parse(JSON.stringify(shortAnswer(guide({ ...view, scan }))));
  assert.ok(!('buildSeconds' in old.scan));
});

test('a workload candidate never implies a function measurement, even with a rewrite', () => {
  for (const rewrites of [undefined, [{ id: 'example' }]]) {
    const view = guide({ action: 'scan', session, scan: { ...scan, hot: [{ symbol, rewrites }] } });
    assert.match(view.summary, /No function was timed/);
    assert.equal(view.actions[0].args.focus, file);
    assert.equal(view.actions[0].command, rewrites ? 'go' : 'plan');
  }
});

test('zero trials remain explicit in compact optimize and resumed status with an actionable draft', () => {
  for (const action of ['optimize', 'status']) {
    const view = guide({ action, ...saved, scan, workspace: 'a1/edit' });
    const answer = shortActions(shortAnswer(mapMcpActions(view)));
    assert.equal(answer.outcome, 'needs-edit');
    assert.match(answer.summary, /search tested no edits/);
    assert.match(answer.summary, /No function was timed/);
    assert.ok(answer.summary.includes(file));
    assert.equal(answer.workspace, 'a1/edit');
    assert.equal(answer.actions[0].tool, 'fast_verify');
    assert.deepEqual(answer.actions[0].args, { session, attempt: 'a1', compact: true });
  }
  const report = guide({ action: 'report', ...saved });
  assert.equal(report.outcome, 'needs-edit');
  assert.equal(report.actions[0].tool, 'fast_status');
  assert.match(report.summary, /No function was timed/);
});

test('a draft lists each path once and keeps every selected function in the same file', () => {
  const path = 'src/bootstrap.ts';
  const names = ['partition', 'distribution', 'interval', 'rankWeights'];
  const [focus, ...others] = names.map((name, i) => ({ file: path, name, line: i + 1 }));
  const attempt = { ...draft, focus, additional: others.map((focus) => ({ focus })), paths: [path] };
  const view = guide({ action: 'prepare', session, attempt });
  const reply = shortAnswer(mapMcpActions(view));
  for (const text of [view.summary, reply.summary, render(view)]) {
    assert.equal(text.split(path).length - 1, 1);
    assert.match(text, /4 selected functions/);
  }
  assert.deepEqual(
    [reply.attempt.focus, ...reply.attempt.additional.map((h) => h.focus)],
    [focus, ...others],
  );
  assert.deepEqual(reply.attempt.paths, [path]);
  assert.deepEqual(view.actions[0].args, { session, attempt: draft.id });
  const mixed = {
    ...attempt,
    additional: [{ focus: { ...focus, file: 'src/other.ts' } }, ...attempt.additional],
  };
  const status = guide({ action: 'status', session, attempts: [mixed] });
  assert.match(status.summary, /5 selected functions in src\/bootstrap\.ts, src\/other\.ts\./);
});

test('a whole-command draft counts application files separately from functions', () => {
  const attempt = { ...draft, additional: [{ focus: { ...symbol, file: 'src/lib.rs' } }] };
  const view = guide({ action: 'prepare', session, attempt });
  assert.match(view.summary, /these 2 files \(src\/bin\/report\.rs, src\/lib\.rs\)/);
  assert.doesNotMatch(view.summary, /selected functions/);
});

test('a draft after attempted edits does not erase the earlier trials', () => {
  const view = guide({
    action: 'optimize',
    ...saved,
    attempts: [{ ...draft, focus: { file, name: 'compute', line: 42 } }],
    search: { ...saved.search, tried: 1 },
    workspace: 'a1/edit',
  });
  assert.equal(view.outcome, 'needs-edit');
  assert.match(view.summary, /Unverified draft/);
  assert.doesNotMatch(view.summary, /tested no edits|No function was timed/);
});

test('diff preserves verification failures and never treats them as a fresh draft', () => {
  for (const [status, reason] of [
    ['rejected', 'Outputs differ.'],
    ['inconclusive', 'The timing interval overlaps the threshold.'],
    ['inconclusive', 'No replayable calls were recorded for the selected function.'],
  ]) {
    const attempt = { ...draft, result: { status, reason } };
    const view = guide({ action: 'diff', session, attempt });
    assert.equal(view.outcome, status);
    assert.equal(view.summary, reason);
    assert.equal(view.actions[0].tool, 'fast_report');
    assert.ok(!view.actions.some((a) => a.command === 'apply'));
    if (reason.includes('replayable')) assert.ok(!view.actions.some((a) => a.command === 'verify'));
    const revised = guide({ action: 'diff', session, attempt, draftChanged: true });
    assert.equal(revised.outcome, 'needs-edit');
    assert.equal(revised.actions[0].command, 'verify');
  }
});

test('an inconclusive replay before timing keeps its cause and the selected attempt', () => {
  const detail =
    'The original did not repeat its answers in planted bug order for src/bootstrap.ts::interval';
  const result = { status: 'inconclusive', reason: 'inconclusive replay. ' + detail };
  const attempt = { ...draft, result };
  for (const action of ['status', 'report', 'diff', 'verify']) {
    const view = guide({
      action,
      session,
      currentAttempt: attempt.id,
      ...(action === 'diff' || action === 'verify'
        ? { attempt }
        : { attempts: [attempt, { ...draft, id: 'a2' }] }),
    });
    const answer = shortActions(shortAnswer(mapMcpActions(view)));
    assert.equal(answer.outcome, 'inconclusive');
    assert.match(answer.summary, /Replay.*inconclusive.*No comparison timing/);
    assert.ok(answer.summary.includes(detail));
    assert.deepEqual(answer.actions[0].args, { session, attempt: attempt.id, compact: true });
    assert.equal(answer.actions[0].tool, 'fast_verify');
    assert.match(answer.actions[0].title, /after.*replay/i);
    assert.ok(answer.actions.every((a) => ['fast_verify', 'fast_report'].includes(a.tool)));
  }
});

test('a replay that cannot start in isolation suggests workload discovery instead of a blind retry', () => {
  const reason =
    'inconclusive replay. The original cannot run on its own, so scan with --whole to compare the entire command.';
  const attempt = { ...draft, result: { status: 'inconclusive', reason } };
  const view = guide({ action: 'report', session, attempts: [attempt] });
  assert.match(view.summary, /No comparison timing.*cannot run on its own/);
  assert.deepEqual(
    view.actions.map((a) => a.tool),
    ['fast_inspect'],
  );
  assert.deepEqual(view.actions[0].args, {});
  const changed = guide({ action: 'diff', session, attempt, draftChanged: true });
  assert.equal(changed.outcome, 'needs-edit');
  const interrupted = guide({
    action: 'report',
    session,
    attempts: [attempt],
    delivery: { operation: 'apply', attempt: attempt.id },
  });
  assert.equal(interrupted.actions[0].tool, 'fast_undo');
});

test('a cancelled check resumes the same draft from status, report or diff', () => {
  const reason = 'Verification cancelled. The edited copy is available for another check.';
  const attempt = { ...draft, result: { status: 'inconclusive', reason } };
  for (const action of ['status', 'report', 'diff']) {
    const view = guide({
      action,
      session,
      currentAttempt: attempt.id,
      ...(action === 'diff' ? { attempt } : { attempts: [attempt, { ...draft, id: 'a2' }] }),
    });
    assert.equal(view.outcome, 'inconclusive');
    assert.equal(view.summary, reason);
    assert.equal(view.actions[0].tool, 'fast_verify');
    assert.deepEqual(view.actions[0].args, { session, attempt: attempt.id });
  }
});

test('diff separates a local keep from the confirmed session winner', () => {
  const view = { action: 'diff', session, attempt: { ...draft, result: { status: 'keep' } } };
  const confirmation = { status: 'rejected', attempt: draft.id, reason: 'Output changed.' };
  const failed = guide({ ...view, confirmation });
  assert.equal(failed.outcome, 'rejected');
  assert.match(failed.summary, /Output changed/);
  const other = guide({ ...view, winner: 'a2' });
  assert.equal(other.outcome, 'inconclusive');
  assert.equal(other.actions[0].command, 'diff');
  assert.equal(other.actions[0].args.attempt, 'a2');
  const winner = guide({ ...view, winner: draft.id });
  assert.equal(winner.outcome, 'verified');
  assert.equal(winner.actions[0].command, 'apply');
  assert.equal(guide({ ...view, attempt: draft }).outcome, 'needs-edit');
});
