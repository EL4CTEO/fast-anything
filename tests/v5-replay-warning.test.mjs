import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { stripVTControlCharacters } from 'node:util';
import { guide } from '../dist/guidance.js';
import { verificationReply } from '../dist/engine/state.js';
import { shortAnswer } from '../dist/compact.js';
import { report } from '../dist/report.js';
import { trial } from '../dist/views/trial.js';

const warning = 'Limited replay coverage. Caught 1 of 3 planted errors.';
function example(statuses = ['caught', 'survived', 'inconclusive']) {
  const counts = {
    recorded: 12,
    generated: 8,
    heldOut: 2,
    skipped: 0,
    caught: statuses.filter((s) => s === 'caught').length,
    mutants: statuses.length,
  };
  const mutations = statuses.map((status, i) => ({
    status,
    id: 'm' + i,
    kind: 'fixture-only',
    tried: 1,
    line: 9,
  }));
  const name = 'lib.py::parse';
  return {
    id: 'a1',
    focus: { file: 'lib.py', name: 'parse', line: 9 },
    choice: { kind: 'local', strategy: 'algorithm', language: 'python', reason: 'One pass' },
    result: {
      status: 'keep',
      level: 'replay',
      reason: 'Measured gain.',
      checks: ['test'],
      writes: 0,
      observed: { stdout: 'exact', files: 0, state: 0 },
      timing: {
        before: 2,
        after: 1,
        speedup: 2,
        low: 2,
        high: 2,
        noise: 0.005,
        minGain: 0.03,
        samples: { base: [2, 2, 2], control: [2, 2, 2], trial: [1, 1, 1] },
      },
      replay: { ...counts, targets: [{ source: name, runtime: name, counts: { ...counts, mutations } }] },
    },
  };
}
const verify = (attempt) => guide({ action: 'verify', session: 's1', winner: attempt.id, attempt });

test('a slower original after the trial warns separately from replay coverage', () => {
  for (const window of [1, 2]) {
    const a = example();
    a.result.timing.slowerAfterTrial = window;
    const before = structuredClone(a);
    const view = verify(a);
    assert.equal(view.outcome, 'verified');
    const compact = shortAnswer(view);
    assert.equal(compact.attempt.result.timing.slowerAfterTrial, window);
    for (const text of [view.summary, compact.summary, terminal(a)]) {
      assert.equal(text.split(warning).length, 2);
      assert.equal(text.split('Original runs after the trial were slower').length, 2);
      assert.match(text, /shared state/);
    }
    assert.deepEqual(a, before);
    const full = example(['caught', 'caught']);
    full.result.timing.slowerAfterTrial = window;
    assert.match(terminal(full), /2\/2 planted errors caught/);
    assert.match(terminal(full), /Original runs after/);
    delete full.result.replay;
    full.result.level = 'workload';
    assert.match(verify(full).summary, /Original runs after/);
    full.result.timing.slowerAfterTrial = 'untrusted text';
    assert.doesNotMatch(verify(full).summary, /Original runs after|untrusted text/);
  }
});

test('compact history distinguishes earlier patches and retains coverage, counters and disagreements', () => {
  const saved = example();
  const current = example(['caught', 'caught']);
  current.patch = 'a'.repeat(64);
  const first = saved.result.timing;
  first.recheck = { agrees: true, method: 'bootstrap', low: 2, high: 2 };
  first.resources = {
    memory: { unit: 'bytes', before: 600, after: 450, samples: { base: [600] } },
    gpu: null,
  };
  const other = structuredClone(saved.result);
  other.timing.recheck.agrees = false;
  current.previous = [
    { patch: 'b'.repeat(64), result: other },
    { result: saved.result },
    { patch: current.patch, result: saved.result },
  ];
  const view = verify(current);
  const before = structuredClone(view);
  const answer = JSON.parse(JSON.stringify(shortAnswer(view)));
  const history = answer.attempt.previous;
  assert.deepEqual(
    history.map((h) => h.samePatch),
    [false, undefined, true],
  );
  assert.deepEqual(history[0].timing.recheck, other.timing.recheck);
  assert.deepEqual(history[2].timing.recheck, { agrees: true });
  assert.equal(history[2].timing.resources.memory.after, 450);
  assert.equal(history[2].timing.runs, 3);
  assert.equal(history[2].warning, warning);
  assert.doesNotMatch(answer.summary, /Limited replay/);
  assert.doesNotMatch(JSON.stringify(history), /"gpu":null|"samples"|[ab]{64}/);
  assert.deepEqual(view, before);
});
const terminal = (a) => stripVTControlCharacters(trial(a, a.id, false)).replace(/\s+/g, ' ');

test('a verified replay warns once about limited coverage without changing eligibility or the worker result', () => {
  const a = example();
  const before = structuredClone(a);
  const view = verify(a);
  assert.equal(view.outcome, 'verified');
  assert.equal(view.winner, a.id);
  for (const text of [view.summary, shortAnswer(view).summary, terminal(a)]) {
    assert.equal(text.split(warning).length, 2);
    assert.doesNotMatch(text, /fixture-only|1\/3 planted/);
  }
  assert.deepEqual(a, before);
  const full = example(['caught', 'caught']);
  const winner = { ...full, id: 'a2' };
  const status = guide({ action: 'status', session: 's1', winner: winner.id, attempts: [winner, a] });
  assert.doesNotMatch(status.summary, /Limited replay/);
  assert.match(terminal(full), /2\/2 planted errors caught/);
  for (const trial of [full, example([])]) assert.doesNotMatch(verify(trial).summary, /planted errors/);
});

test('a slower keep preserves the earlier winner and its replay coverage in verify replies', () => {
  const winner = example();
  const attempt = { ...example(['caught']), id: 'a2' };
  attempt.result.timing.speedup = 1.25;
  const session = { attempts: [winner, attempt] };
  const input = { action: 'verify', session: 's1', winner: winner.id, attempt };
  const view = guide(verificationReply(session, input));
  for (const reply of [view, shortAnswer(view)]) {
    assert.equal(reply.attempt.id, attempt.id);
    assert.equal(reply.winner, winner.id);
    assert.equal(reply.actions[0].args.attempt, winner.id);
    assert.match(reply.summary, /2\.00×/);
    assert.equal(reply.summary.split(warning).length, 2);
  }
  assert.equal(shortAnswer(view).attempts[0].replay.caught, 1);
  assert.equal(verificationReply(session, { ...input, winner: attempt.id }).attempts, undefined);
  assert.equal(verificationReply(session, { ...input, winner: undefined }).attempts, undefined);
  attempt.result.status = 'inconclusive';
  assert.equal(verificationReply(session, input).attempts, undefined);
});

test('applied results keep the warning attached to the delivered trial', () => {
  const thin = example();
  const full = { ...example(['caught', 'caught']), id: 'a2' };
  for (const action of ['apply', 'status', 'report', 'optimize']) {
    const view = guide({
      action,
      session: 's1',
      applied: thin.id,
      winner: thin.id,
      ...(action === 'apply' ? { attempt: thin } : { attempts: [thin, full] }),
    });
    assert.equal(view.outcome, 'applied');
    for (const text of [view.summary, shortAnswer(view).summary]) {
      assert.equal(text.split(warning).length, 2);
      assert.doesNotMatch(text, /unchanged/);
    }
  }
  const status = guide({ action: 'status', applied: full.id, attempts: [thin, full] });
  assert.doesNotMatch(status.summary, /Limited replay/);
});

test('multi-target summaries use aggregate counts, never infer a miss from a failed trial', () => {
  const a = example(['caught', 'survived']);
  const p = a.result.replay;
  const name = 'lib.py::format';
  a.additional = [{ focus: { file: 'lib.py', name: 'format', line: 20 } }];
  const other = example(['caught', 'inconclusive']).result.replay.targets[0].counts;
  p.targets.push({ source: name, runtime: name, counts: other });
  for (const key of ['caught', 'mutants', 'recorded', 'generated', 'heldOut']) p[key] += other[key];
  for (const action of ['status', 'report', 'optimize']) {
    const view = guide({ action, session: 's1', attempts: [a], winner: a.id });
    assert.match(shortAnswer(view).summary, /Limited replay coverage\. Caught 2 of 4 planted errors\./);
  }
  a.result.status = 'inconclusive';
  a.result.reason = 'Replay interrupted.';
  delete a.result.timing;
  const failed = guide({ action: 'verify', session: 's1', attempt: a });
  assert.equal(failed.summary, a.result.reason);
  assert.doesNotMatch(terminal(a), /Limited replay/);
});

test('report surfaces partial coverage once even with a warning already in the worker reason', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-replay-report-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const a = example();
  a.result.reason += ' ' + warning;
  const session = {
    id: 's1',
    root,
    created: '2026',
    attempts: [a],
    scan: {
      command: 'python bench.py',
      workload: 'adhoc',
      level: 'replay',
      seconds: 2,
      files: 1,
      symbols: 1,
      hot: [],
      issues: [],
      flame: [],
    },
  };
  const html = readFileSync(report(session, root, a.id), 'utf8');
  const json = JSON.parse(readFileSync(join(root, 'report.json'), 'utf8'));
  assert.equal(json.winner, a.id);
  assert.deepEqual(json.warnings, [warning]);
  assert.equal(json.attempts[0].result.reason, a.result.reason);
  for (const text of [html, readFileSync(join(root, 'PROOF.md'), 'utf8')])
    assert.equal(text.split(warning).length, 2);

  a.result.timing.slowerAfterTrial = 2;
  const updated = readFileSync(report(session, root, a.id), 'utf8');
  const saved = JSON.parse(readFileSync(join(root, 'report.json'), 'utf8'));
  for (const text of [updated, saved.warnings.join(' '), readFileSync(join(root, 'PROOF.md'), 'utf8')]) {
    assert.equal(text.split(warning).length, 2);
    assert.equal(text.split('Original runs after the trial were slower').length, 2);
  }
});
