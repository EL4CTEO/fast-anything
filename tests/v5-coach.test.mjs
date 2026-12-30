import { test } from 'node:test';
import assert from 'node:assert/strict';
import { catalog } from './actions.mjs';
import { guide } from '../dist/guidance.js';
import { coach } from '../dist/coach.js';
import { mapMcpActions, recovery, shortActions } from '../dist/mcp-routes.js';
import { shortAnswer } from '../dist/compact.js';
import { action } from '../dist/commands.js';
import { resumeOptions } from '../dist/optimizer.js';

const session = 's1';
test('large compact inventories retain the selected workspace, valid actions and exact omitted counts', () => {
  const packages = Array.from({ length: 200 }, (_, i) => ({
    dir: 'p' + i,
    name: 'p' + i,
    scripts: ['build'],
    benchmarks: i === 199 ? ['speed'] : [],
  }));
  const project = { packages, workloads: [], suggestion: { workspace: 'p199', script: 'speed' } };
  const show = () => shortActions(shortAnswer(mapMcpActions(guide({ action: 'inspect', project }))));
  const one = show();
  assert.equal(one.project.packages[0].dir, 'p199');
  assert.equal(one.project.omitted.packages, 188);
  assert.equal(one.actions[one.coach.next].args.workspace, 'p199');
  project.workloads = Array.from({ length: 60 }, (_, i) => 'work' + i);
  const many = show();
  assert.equal(many.coach.next, undefined);
  assert.equal(many.actions.length, 12);
  assert.equal(many.project.omitted.actions, 48);
  assert.equal(many.project.omitted.workloads, 48);
  assert.equal(project.packages[0].dir, 'p0');
  assert.equal(project.workloads.length, 60);
});
const focus = { file: 'lib.py', name: 'process', line: 9 };
const choice = { kind: 'local', available: true, strategy: 'algorithm', language: 'python' };
const trial = { id: 'a1', focus, choice };

test('resuming a file-filtered profile resolves only one unambiguous measured function', () => {
  const saved = { focus: focus.file };
  const hot = [{ known: true, symbol: focus }];
  const scan = { level: 'replay', hot };
  assert.equal(resumeOptions(saved, { session }, scan).focus, 'lib.py::process');
  assert.equal(resumeOptions(saved, { session, focus: focus.file }, scan).focus, focus.file);
  assert.equal(resumeOptions(saved, { session }, { ...scan, level: 'workload' }).focus, focus.file);
  assert.equal(resumeOptions(saved, { session }, { ...scan, hot: [...hot, ...hot] }).focus, focus.file);
  assert.equal(
    resumeOptions(saved, { session }, { ...scan, hot: [{ known: false, symbol: focus }] }).focus,
    focus.file,
  );
  assert.equal(saved.focus, focus.file);
});
const next = (v) => v.actions[v.coach.next];
const res = (action, attempt = trial, extra = {}) => ({
  action,
  session,
  attempt,
  currentAttempt: attempt.id,
  ...extra,
});

test('compact views retain fingerprints for current, previous and secondary patches', () => {
  const firstPatch = '1'.repeat(64);
  const secondPatch = '2'.repeat(64);
  const previous = { patch: firstPatch, result: { status: 'keep' } };
  const attempt = { ...trial, patch: secondPatch, previous: [previous] };
  const secondary = { ...trial, id: 'a2', patch: firstPatch };
  const response = shortAnswer(res('verify', attempt, { attempts: [attempt, secondary] }));
  assert.equal(response.attempt.patch, secondPatch);
  assert.equal(response.attempt.previous[0].patch, firstPatch);
  assert.equal(response.attempt.previous[0].samePatch, false);
  assert.equal(response.attempts[0].patch, secondPatch);
  assert.equal(response.attempts[1].patch, firstPatch);
});

test('plan, draft, source and verification stay pinned across the grouped and original catalogs', async (t) => {
  const check = await catalog(t);
  const plan = check({ action: 'plan', session, plan: { mode: 'native', focus, choices: [choice] } });
  assert.equal(next(plan).tool, 'fast_prepare');
  const prepared = res('prepare', trial, {
    workspace: 'private',
    brief: 'Scope\nEdit only lib.py in this checkout. Keep behavior.',
  });
  check(prepared);
  for (const legacy of [false, true]) {
    const draft = mapMcpActions(guide(prepared), legacy);
    assert.deepEqual(mapMcpActions(draft, legacy), draft);
    const small = shortActions(shortAnswer(draft));
    assert.equal(small.coach.skill, 'fast-optimize');
    assert.equal(small.coach.next, 1);
    assert.equal(next(small).tool, legacy ? 'fast_context' : 'fast_status');
    assert.equal(next(small).args.action, legacy ? undefined : 'context');
    assert.equal(next(small).args.attempt, trial.id);
    assert.equal(next(small).args.focus, focus.file);
    assert.equal(next(small).args.lines, '4:33');
    assert.equal(next(small).args.compact, true);
    assert.match(draft.next, /context/);
    const source = mapMcpActions(
      guide({
        action: 'context',
        session,
        currentAttempt: 'a2',
        draftSource: {
          file: focus.file,
          start: 4,
          end: 33,
          total: 45,
          attempt: 'a1',
          editable: true,
          text: 'original',
        },
      }),
      legacy,
    );
    assert.equal(source.coach.step, 'submit');
    assert.equal(source.next, undefined);
    assert.equal(next(source).tool, 'fast_verify');
    assert.deepEqual(next(source).args, { session, attempt: 'a1' });
  }
});

test('no automatic delivery, hidden mutation or blind retry from review and recovery', async (t) => {
  const check = await catalog(t);
  const kept = { ...trial, result: { status: 'keep', reason: 'passed' } };
  const winning = check(res('verify', kept, { winner: 'a1' }));
  assert.equal(next(winning).args.action, 'diff');
  assert.equal(next(winning).args.attempt, 'a1');
  for (const v of [
    check(res('diff', kept, { winner: 'a1', diff: '+ work' })),
    check({ action: 'status', session, delivery: { attempt: 'a1', operation: 'apply' } }),
    check({ action: 'status', session, applied: 'a1' }),
  ]) {
    assert.equal(v.coach.next, undefined);
    assert.equal(v.next, undefined);
  }
  const rejected = (result) =>
    check(
      res('verify', { ...trial, result: { status: 'rejected', reason: 'different stdout', ...result } }),
    );
  const wrong = rejected({});
  assert.equal(wrong.coach.step, 'revise');
  assert.equal(next(wrong).args.action, 'context');
  assert.equal(next(wrong).effect, 'read');
  const missing = check(
    res('verify', trial, { workspace: 'copy', missingEdit: { file: focus.file, projectChanged: true } }),
  );
  assert.equal(missing.coach.step, 'repair-copy');
  assert.equal(next(missing).args.attempt, trial.id);
  const slower = rejected({ timing: { samples: { base: [1, 1, 1] }, speedup: 0.7 } });
  assert.equal(next(slower).tool, 'fast_plan');
  assert.equal(next(slower).args.focus, 'lib.py::process');
  const cancelled = rejected({ status: 'inconclusive', reason: 'Verification cancelled. Resume.' });
  assert.equal(next(cancelled).args.attempt, trial.id);
  assert.equal(next(cancelled).args.edits, undefined);
});

test('an unrelated winner, a local keep, missing counters or expired budget never imply success', () => {
  const read = (outcome, fields) => coach({ action: 'verify', session, outcome, ...fields });
  assert.equal(
    read('inconclusive', { attempt: { ...trial, result: { status: 'keep' } } }).step,
    'eligibility',
  );
  assert.equal(
    read('rejected', {
      winner: 'a9',
      attempt: { ...trial, result: { status: 'rejected', reason: 'wrong output' } },
    }).step,
    'revise',
  );
  assert.equal(
    read('inconclusive', {
      attempt: {
        ...trial,
        result: { status: 'inconclusive', timing: { limits: { status: 'inconclusive' } } },
      },
    }).skill,
    'fast-resources',
  );
  assert.equal(read('inconclusive', { confirmation: { status: 'pending' } }).step, 'confirmation');
  assert.equal(
    read('needs-edit', { action: 'optimize', workspace: 'draft', search: { stop: 'budget' } }).step,
    'stop',
  );
  const limited = read('rejected', {
    attempt: { ...trial, result: { status: 'rejected', suite: { status: 'fail' } } },
  });
  assert.equal(limited.step, 'fix-checks');
  assert.equal(
    read('inconclusive', {
      attempt: {
        ...trial,
        result: { status: 'inconclusive', reason: 'no replayable calls were recorded' },
      },
    }).step,
    'coverage',
  );
});

test('vague requests do not arbitrarily pick a workload or a port', () => {
  const choose = (names) =>
    coach({ action: 'inspect', actions: names.map((workload) => action('scan', 'Measure', { workload })) });
  assert.equal(choose([]).next, undefined);
  assert.equal(choose(['a']).next, 0);
  assert.equal(choose(['a', 'b']).next, undefined);
  assert.equal(coach({ action: 'plan', plan: { mode: 'port', choices: [choice] } }).step, 'decide');
  const scan = { level: 'workload', hot: [{ symbol: focus }] };
  assert.equal(coach({ action: 'scan', scan }).step, 'locate');
  assert.equal(coach({ action: 'scan', scan, execution: { prebuilt: true } }).step, 'rebuild');
  assert.equal(coach({ action: 'status', scan: { ...scan, prebuilt: true } }).step, 'rebuild');
  assert.equal(
    coach({ action: 'scan', scan: { ...scan, stdoutChecks: { profile: false } } }).step,
    'stabilize',
  );
  for (const k of ['leaks', 'size', 'resources', 'service', 'noise'])
    assert.equal(coach({ action: k, [k]: {} }).skill, 'fast-resources');
});

test('a filtered action never shifts a recommendation to the wrong tool', () => {
  const v = {
    action: 'status',
    session,
    scan: { hot: [{}] },
    actions: [action('noise', 'Noise', { session }), action('context', 'Explain', { session })],
  };
  const modern = mapMcpActions(v);
  const legacy = mapMcpActions(v, true);
  assert.equal(modern.coach.next, 1);
  assert.equal(legacy.coach.next, 0);
  assert.equal(next(legacy).tool, 'fast_context');
  assert.equal(next(modern).args.action, 'context');
});

test('recovery carries no command, source, edits or untrusted paths', () => {
  const input = { session, argv: ['DO_NOT_RETURN'], edits: [{ oldText: 'DO_NOT_RETURN' }] };
  const r = recovery('invalid_input', 'verify', input, false);
  assert.deepEqual(r.actions[0].args, { session, compact: true });
  assert.equal(r.actions[0].effect, 'read');
  assert.equal(recovery('session_missing', 'plan', input, true).actions[0].tool, 'fast_history');
  assert.equal(recovery('invalid_input', 'verify', { session: '../escape' }, false).actions, undefined);
  assert.equal(recovery('operation_failed', 'apply', input, false).actions, undefined);
});

test('compact review preserves warnings, coverage and caps, full evidence remains available', () => {
  const result = {
    status: 'keep',
    reason: 'passed',
    level: 'replay',
    observed: { stdout: 'exact' },
    timing: {
      goal: 'cpu',
      limits: { status: 'pass' },
      samples: { base: [2, 2, 2] },
      resources: {
        cpu: { before: 2, after: 1, samples: {} },
        memory: { before: 4, after: 5, samples: {} },
      },
    },
  };
  const full = res('diff', { ...trial, result }, { diff: '+ patch', winner: 'a1', outcome: 'verified' });
  const audit = shortAnswer(full).attempt.result;
  assert.equal(audit.timing.resources.cpu.after, 1);
  assert.equal(audit.timing.resources.memory, undefined);
  assert.equal(full.attempt.result.timing.resources.memory.after, 5);
  assert.equal(audit.timing.limits.status, 'pass');
  assert.equal(audit.observed.stdout, 'exact');
  assert.equal(audit.level, 'replay');
  assert.equal(audit.timing.runs, 3);
  assert.equal(
    shortAnswer({ ...full, outcome: 'rejected' }).attempt.result.timing.resources.memory.after,
    5,
  );
});
