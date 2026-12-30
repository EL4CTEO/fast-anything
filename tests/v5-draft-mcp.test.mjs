import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const initial = 'export function keys(xs) { return xs; }\n';
const filter = 'export function select(xs, keys) { return xs.filter(x=>keys.includes(x)); }\n';
async function setup(t, diagnose = false) {
  const box = mkdtempSync(join(tmpdir(), 'fa-mcp-draft-'));
  const root = join(box, 'repo'),
    home = join(box, 'private');
  mkdirSync(root);
  writeFileSync(join(root, 'keys.mjs'), initial);
  writeFileSync(join(root, 'select.mjs'), filter);
  writeFileSync(
    join(root, 'bench.mjs'),
    "import {keys} from './keys.mjs';import {select} from './select.mjs'; const xs=Array.from({length:8500},(_,i)=>i); console.log(select(xs,keys(xs.filter(x=>x%2===0))).length);",
  );
  const client = new Client({ name: 'trial-client', version: '1' });
  t.after(async () => {
    try {
      await client.close();
    } finally {
      rmSync(box, { recursive: true, force: true, maxRetries: 4 });
    }
  });
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [cli, 'mcp', '--cwd', root],
      env: { ...process.env, FAST_ANYTHING_HOME: home },
    }),
  );
  async function run(name, args = {}, fail = false) {
    const res = await client.callTool({ name, arguments: { compact: true, ...args } }, undefined, {
      timeout: 120000,
    });
    const body = JSON.parse(res.content[0].text);
    assert.equal(!!res.isError, fail, JSON.stringify(body).slice(0, 600));
    return body;
  }
  if (diagnose) return { run, root };
  const { session } = await run('fast_scan', { argv: [process.execPath, 'bench.mjs'], whole: true });
  const draft = await run('fast_prepare', {
    session,
    mode: 'native',
    focus: 'select.mjs',
    also: ['keys.mjs'],
  });
  return { run, root, draft, pins: { session, attempt: draft.currentAttempt } };
}

test('MCP can recover a wrong-copy edit and verify two files without client access to the trial', async (t) => {
  const { root, run, draft, pins } = await setup(t);
  assert.match(draft.summary, /oldText/);
  const drift = filter + '// project-only change\n';
  writeFileSync(join(root, 'select.mjs'), drift);
  const unchanged = await run('fast_verify', pins, true);
  assert.equal(unchanged.outcome, 'needs-edit');
  assert.equal(unchanged.workspace, draft.workspace);
  assert.deepEqual(unchanged.missingEdit, { file: 'select.mjs', projectChanged: true });
  for (const result of [
    unchanged,
    await run('fast_status', { session: pins.session }),
    await run('fast_status', { ...pins, action: 'diff' }),
  ]) {
    assert.equal(result.actions[0].tool, 'fast_status');
    assert.equal(result.actions[0].args.action, 'context');
    assert.equal(result.actions[0].args.attempt, pins.attempt);
  }
  const read = unchanged.actions[0];
  const lines = await run(read.tool, read.args);
  assert.equal(lines.draftSource.text, filter.trimEnd());
  assert.ok(!JSON.stringify(lines).includes('project-only'));
  const more = await run('fast_status', { ...pins, action: 'context', focus: 'keys.mjs', lines: '1:10' });
  assert.equal(more.draftSource.text, initial.trimEnd());
  const edits = [
    { file: 'select.mjs', oldText: 'keys.includes(x)', newText: 'keys.has(x)' },
    { file: 'keys.mjs', oldText: 'return xs;', newText: 'return new Set(xs);' },
  ];
  const result = await run('fast_verify', { ...lines.actions[0].args, edits, runs: 3, compact: false });
  assert.ok(result.attempt.result.timing, result.attempt.result.reason);
  assert.equal(result.attempt.result.observed.stdout, 'exact');
  assert.deepEqual(result.attempt.paths, ['keys.mjs', 'select.mjs']);
  const diff = await run('fast_status', { ...pins, action: 'diff', compact: false });
  assert.match(diff.diff, /keys\.has/);
  assert.match(diff.diff, /new Set/);
  assert.equal(readFileSync(join(root, 'select.mjs'), 'utf8'), drift);
  assert.equal(readFileSync(join(root, 'keys.mjs'), 'utf8'), initial);
});

test('MCP draft access requires exact IDs, selected files and bounded source ranges', async (t) => {
  const { run, pins } = await setup(t);
  const read = { ...pins, action: 'context', lines: '1:3' };
  const outside = await run('fast_status', { ...read, focus: 'bench.mjs' }, true);
  assert.equal(outside.code, 'invalid_input');
  assert.match(outside.hint, /fast_prepare/);
  for (const change of [
    { attempt: undefined },
    { session: undefined },
    { focus: '../select.mjs' },
    { lines: '1:101' },
    { lines: '2:1' },
    { lines: '99:100' },
  ])
    await run('fast_status', { ...read, ...change }, true);
  const edits = [{ file: 'select.mjs', oldText: 'keys.includes', newText: 'keys.has' }];
  const stale = await run('fast_verify', { ...pins, edits: [{ ...edits[0], oldText: 'absent' }] }, true);
  assert.equal(stale.code, 'invalid_input');
  assert.match(stale.hint, /fast_status with action "context"/);
  assert.doesNotMatch(stale.hint, /--/);
  for (const change of [
    { attempt: undefined },
    { session: undefined },
    { attempt: 'a99' },
    { edits: [...edits, { file: 'keys.mjs', oldText: 'missing', newText: 'bad' }] },
  ])
    await run('fast_verify', { ...pins, edits, ...change }, true);
  assert.equal((await run('fast_status', read)).draftSource.text, filter.trimEnd());
  const bad = await run(
    'fast_verify',
    {
      ...pins,
      edits: [
        { file: 'select.mjs', oldText: 'keys.includes(x)', newText: 'true' },
        { file: 'keys.mjs', oldText: 'return xs;', newText: 'return xs.slice();' },
      ],
      runs: 3,
    },
    true,
  );
  assert.equal(bad.attempt.result.status, 'rejected');
  assert.ok(!bad.winner);
  assert.equal(bad.attempt.result.timing, undefined);
});

test('diagnose once, then verify multi-file edits without losing source attribution or modifying the project', async (t) => {
  const { run, root } = await setup(t, true);
  const d = await run('fast_diagnose', { argv: [process.execPath, 'bench.mjs'], budget: 90 });
  assert.equal(d.action, 'diagnose');
  assert.equal(d.quick, true);
  assert.ok(d.session);
  assert.ok(d.seconds > 0);
  assert.ok(d.hot.length <= 3);
  assert.equal(d.level, 'replay');
  const next = d.actions.find((a) => a.tool === 'fast_verify');
  assert.ok(next.args.whole && next.args.budget > 0 && next.args.budget <= 90);
  const edits = [
    { file: 'keys.mjs', oldText: 'return xs;', newText: 'return new Set(xs);' },
    { file: 'select.mjs', oldText: 'keys.includes(x)', newText: 'keys.has(x)' },
  ];
  for (const file of ['bench.mjs', '../select.mjs', 'keys.mjs/../select.mjs']) {
    await run('fast_verify', { ...next.args, edits: [{ ...edits[0], file }] }, true);
  }
  const r = await run('fast_verify', { ...next.args, edits, runs: 3, compact: false });
  assert.equal(r.session, d.session);
  assert.equal(r.attempt.result.level, 'workload');
  assert.equal(r.attempt.result.observed.stdout, 'exact');
  assert.equal(r.attempt.result.timing.samples.base.length, 3);
  assert.deepEqual(r.attempt.paths.sort(), ['keys.mjs', 'select.mjs']);
  assert.equal(readFileSync(join(root, 'keys.mjs'), 'utf8'), initial);
  assert.equal(readFileSync(join(root, 'select.mjs'), 'utf8'), filter);
  const mismatch = await run(
    'fast_verify',
    {
      ...next.args,
      edits: [{ file: 'select.mjs', oldText: 'keys.includes(x)', newText: 'false' }],
      runs: 3,
    },
    true,
  );
  assert.notEqual(mismatch.winner, mismatch.attempt.id);
  assert.equal(mismatch.attempt.result.status, 'rejected');
  const status = await run('fast_status', { session: d.session, compact: false });
  assert.equal(status.scan.level, 'replay');
});
test('time-limited verification never claims a win and keeps a resumable session', async (t) => {
  const { run, root } = await setup(t, true);
  const d = await run('fast_diagnose', { argv: [process.execPath, 'bench.mjs'] });
  const result = await run('fast_verify', {
    session: d.session,
    whole: true,
    edits: [
      {
        file: 'keys.mjs',
        oldText: 'return xs;',
        newText: 'const end=Date.now()+2500; while(Date.now()<end){} return xs;',
      },
    ],
    budget: 1,
  });
  assert.equal(result.outcome, 'inconclusive');
  assert.equal(result.winner, undefined);
  const next = result.actions[result.coach.next];
  assert.equal(next.tool, 'fast_status');
  assert.equal(next.args.session, d.session);
  assert.equal(next.args.edits, undefined);
  const status = await run(next.tool, next.args);
  assert.equal(status.winner, undefined);
  assert.equal(readFileSync(join(root, 'keys.mjs'), 'utf8'), initial);
});

for (const whole of [true, false]) {
  test('an edit error retains confirmation for a ' + (whole ? 'new' : 'prepared') + ' trial', async (t) => {
    const { root, run, pins } = await setup(t);
    const failed = await run(
      'fast_verify',
      {
        ...(whole ? { session: pins.session, whole: true } : pins),
        confirm: true,
        runs: 3,
        edits: [{ file: 'keys.mjs', oldText: 'missing text', newText: 'x' }],
      },
      true,
    );
    assert.match(JSON.stringify(failed), /oldText/);
    const saved = await run('fast_status', { session: pins.session, compact: false });
    assert.equal(saved.confirmation.status, 'inconclusive');
    assert.equal(saved.confirmation.runs, 3);
    assert.equal(saved.winner, undefined);
    if (!whole) return;
    assert.notEqual(saved.currentAttempt, pins.attempt);
    const retry = await run(
      'fast_verify',
      {
        session: pins.session,
        attempt: saved.currentAttempt,
        edits: [{ file: '.\\keys.mjs', oldText: 'return xs;', newText: 'return [];' }],
        compact: false,
      },
      true,
    );
    assert.equal(retry.attempt.result.status, 'rejected');
    assert.equal(retry.confirmation.status, 'no-winner');
    assert.equal(retry.winner, undefined);
    assert.equal(readFileSync(join(root, 'keys.mjs'), 'utf8'), initial);
  });
}

test('a direct MCP verification can require fresh confirmation without launching a search', async (t) => {
  const { root, run } = await setup(t, true);
  const { session } = await run('fast_diagnose', { argv: [process.execPath, 'bench.mjs'], budget: 90 });
  const wrong = await run(
    'fast_verify',
    {
      session,
      confirm: true,
      whole: true,
      runs: 3,
      edits: [{ file: 'keys.mjs', oldText: 'return xs;', newText: 'return [];' }],
      compact: false,
    },
    true,
  );
  assert.equal(wrong.attempt.result.status, 'rejected');
  assert.equal(wrong.confirmation.status, 'no-winner');
  assert.equal(wrong.winner, undefined);
  assert.equal(wrong.search, undefined);
  // A second direct trial cannot waive the session's policy.
  const retry = await run('fast_verify', {
    session,
    confirm: false,
    whole: true,
    runs: 3,
    edits: [
      { file: 'select.mjs', oldText: 'keys.includes(x)', newText: 'keys.has(x)' },
      { file: 'keys.mjs', oldText: 'return xs;', newText: 'return new Set(xs);' },
    ],
    compact: false,
  });
  assert.equal(retry.attempt.result.observed.stdout, 'exact');
  assert.equal(retry.confirmation.runs, 3);
  assert.equal(retry.search, undefined);
  const status = await run('fast_status', { session, compact: false });
  assert.deepEqual(status.confirmation, retry.confirmation);
  assert.equal(status.winner, retry.winner);
  if (retry.winner) {
    assert.equal(retry.confirmation.status, 'passed');
    assert.equal(retry.winner, retry.attempt.id);
    const previous = retry.attempt.previous.at(-1);
    assert.equal(previous.patch, retry.attempt.patch);
    assert.equal(previous.result.status, 'keep');
    assert.notEqual(previous.result.timing.paired.orderSeed, retry.attempt.result.timing.paired.orderSeed);
  } else {
    assert.ok(['no-winner', 'inconclusive', 'rejected'].includes(retry.confirmation.status));
  }
  assert.equal(readFileSync(join(root, 'keys.mjs'), 'utf8'), initial);
});

test('diagnosis budgets keep explicit scope and distinguish workload-only evidence', async () => {
  const { verificationRuns, profileOptions, diagnosis } = await import('../dist/diagnosis.js');
  const scan = { seconds: 4, runs: 11, buildSeconds: 1 };
  assert.equal(verificationRuns(scan, 15), 3);
  assert.equal(verificationRuns(scan, 300), 11);
  assert.equal(profileOptions({ argv: ['python', '-B', 'a.py'] }, 45).quick, true);
  assert.equal(profileOptions({ argv: ['cargo', 'run'] }, 45).quick, undefined);
  assert.equal(profileOptions({ argv: ['node', '--import', 'tsx', 'bench.mjs'] }, 45).quick, undefined);
  const simple = {
    session: 's1',
    action: 'scan',
    scan: { level: 'workload', hot: [], notes: [], seconds: 1, stdoutChecks: { baseline: false } },
  };
  const d = diagnosis(simple, 120);
  assert.equal(d.outcome, 'inconclusive');
  assert.deepEqual(d.hot, []);
  assert.deepEqual(d.actions, []);
});
