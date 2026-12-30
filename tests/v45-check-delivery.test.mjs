import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('../scripts/qa/check-delivery.mjs', import.meta.url));
const patch = '--- a/file.js\n+++ b/file.js\n@@ -1 +1 @@\n-const café = 1;\r\n+const café = 2;\r\n';
const digest = (data) => createHash('sha256').update(data).digest('hex');

function fixture(t) {
  const tmp = mkdtempSync(join(tmpdir(), 'fa check delivery '));
  t.after(() => rmSync(tmp, { recursive: true, force: true, maxRetries: 5 }));
  const saved = join(tmp, 'saved diff.json');
  const submitted = join(tmp, 'submitted patch.diff');
  const response = {
    schema: 1,
    action: 'diff',
    session: 'session-123',
    winner: 'a1',
    outcome: 'verified',
    attempt: { id: 'a1', implementation: 'custom', patch: digest(patch), result: { status: 'keep' } },
    diff: patch,
  };
  const record = (view = response) => writeFileSync(saved, JSON.stringify(view));
  record();
  writeFileSync(submitted, patch);
  const run = (savedFile = saved, submittedFile = submitted) => {
    const result = spawnSync(process.execPath, [script, savedFile, submittedFile], {
      encoding: 'utf8',
      windowsHide: true,
    });
    assert.ifError(result.error);
    return result;
  };
  const match = () => {
    const result = run();
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stderr, '');
    return JSON.parse(result.stdout);
  };
  const fail = (pattern, result = run()) => {
    assert.equal(result.status, 1, result.stdout);
    assert.equal(result.stdout, '');
    const error = JSON.parse(result.stderr);
    assert.match(error.reason, pattern);
    return error;
  };
  return { tmp, saved, submitted, response, record, match, fail, run };
}

test('reports the saved winner independently of exact patch identity', (t) => {
  const { match, saved, response } = fixture(t);
  writeFileSync(saved, '\uFEFF' + JSON.stringify(response));
  assert.deepEqual(match(), {
    identity: 'match',
    session: 'session-123',
    attempt: 'a1',
    implementation: 'custom',
    outcome: 'verified',
    verdict: 'keep',
    accepted: true,
    patchSha256: digest(patch),
  });
});

test('matching a rejected, inconclusive or unselected patch does not imply acceptance', (t) => {
  const { match, record, response } = fixture(t);
  for (const verdict of ['rejected', 'inconclusive', 'keep']) {
    const view = structuredClone(response);
    delete view.winner;
    view.outcome = verdict === 'keep' ? 'inconclusive' : verdict;
    view.attempt.result.status = verdict;
    record(view);
    const output = match();
    assert.equal(output.identity, 'match');
    assert.equal(output.verdict, verdict);
    assert.equal(output.accepted, false);
    assert.equal(output.outcome, view.outcome);
  }
});

test('a different edit or normalized line endings fail the raw-byte check', (t) => {
  const { fail, submitted } = fixture(t);
  for (const changed of [patch.replace('café = 2', 'café = 3'), patch.replaceAll('\r\n', '\n')]) {
    writeFileSync(submitted, changed);
    const error = fail(/submitted patch bytes do not match/);
    assert.equal(error.expectedSha256, digest(patch));
    assert.equal(error.submittedSha256, digest(changed));
  }
});

test('rejects altered JSON diff text even when the submitted bytes match it', (t) => {
  const { fail, record, response, submitted } = fixture(t);
  response.diff = patch.replace('café = 2', 'café = 3');
  writeFileSync(submitted, response.diff);
  record();
  fail(/saved diff text does not match attempt\.patch/);
});

test('reports missing evidence, unsupported input and an unverified draft', (t) => {
  const { fail, record, response, run, saved, submitted, tmp } = fixture(t);
  const absent = join(tmp, 'absent');
  fail(/submitted patch file is missing/, run(saved, absent));
  fail(/saved response file is missing/, run(absent, submitted));
  writeFileSync(saved, '{');
  fail(/valid UTF-8 JSON/);
  const cases = [
    [(v) => (v.action = 'verify'), /fast diff --json/],
    [(v) => delete v.attempt.result, /no completed verification result/],
    [(v) => delete v.attempt.patch, /missing a valid attempt\.patch/],
    [(v) => delete v.diff, /missing diff text/],
    [(v) => (v.draftChanged = true), /edits made after verification/],
    [(v) => (v.delivery = { operation: 'apply' }), /interrupted apply or undo/],
  ];
  for (const [change, reason] of cases) {
    const view = structuredClone(response);
    change(view);
    record(view);
    fail(reason);
  }
});
