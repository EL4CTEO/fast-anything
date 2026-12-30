import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { compact } from '../dist/compact.js';

const baseline = 'a'.repeat(40),
  candidate = 'b'.repeat(40);
const secret = 'secret-token\n::error::[untrusted](https://invalid.example)';
const response = {
  schema: 1,
  action: 'investigate',
  summary: secret,
  regression: {
    status: 'regression',
    command: secret,
    subject: secret,
    files: [secret],
    summary: secret,
    workload: secret,
    baseline,
    candidate,
    slowdown: 0.05,
    culprit: candidate,
    range: { good: baseline, bad: candidate, commits: 1 },
    comparisons: [
      {
        candidate,
        status: 'regression',
        reason: secret,
        before: 1,
        after: 2,
        low: 0.9,
        high: 1.1,
        noise: 0.01,
        change: 1,
        samples: { base: [1, 1, 1], trial: [2, 2, 2], control: [1, 1, 1] },
      },
    ],
  },
};
function format(input, ...args) {
  return spawnSync(process.execPath, ['scripts/qa/guard-summary.mjs', ...args], {
    input,
    encoding: 'utf8',
    windowsHide: true,
    timeout: 10000,
  });
}

test('CI Markdown is identical for full stdin and compact file inputs and includes no free-form text', (t) => {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'regression-summary-'));
  t.after(() => {
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true });
  });
  const file = join(dir, 'guard report.json');
  writeFileSync(file, '\uFEFF' + JSON.stringify(compact(response)));
  const full = format(JSON.stringify(response)),
    small = format(undefined, file);
  assert.equal(full.status, 0, full.stderr);
  assert.equal(small.status, 0, small.stderr);
  assert.equal(full.stdout, small.stdout);
  assert.match(full.stdout, /REGRESSION/);
  assert.match(full.stdout, /\+90% to \+110%/);
  assert.match(full.stdout, /Likely introducing commit/);
  assert.doesNotMatch(full.stdout + full.stderr, /secret|::error::|untrusted|invalid\.example/i);
});

test('CI Markdown accepts a working-tree mismatch without any timed runs', () => {
  const r = format(
    JSON.stringify({
      schema: 1,
      action: 'guard',
      regression: {
        status: 'mismatch',
        baseline,
        candidate: 'WORKTREE',
        slowdown: 0.05,
        comparisons: [{ candidate: 'WORKTREE', status: 'mismatch', reason: secret }],
      },
    }),
  );
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /WORKTREE/);
  assert.match(r.stdout, /MISMATCH/);
  assert.doesNotMatch(r.stdout, /secret/);
});

test('CI Markdown rejects malformed, oversized and injected reports without leaking values', () => {
  const hostile = structuredClone(response);
  hostile.regression.comparisons[0].candidate = hostile.regression.candidate = secret;
  for (const input of [
    secret,
    JSON.stringify(hostile),
    JSON.stringify({ schema: 1, error: secret }),
    JSON.stringify(response) + ' '.repeat(1024 * 1024),
  ]) {
    const r = format(input);
    assert.equal(r.status, 1);
    assert.equal(r.stdout, '');
    assert.doesNotMatch(r.stderr, /secret|::error::|untrusted|invalid\.example/i);
  }
});
