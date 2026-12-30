import assert from 'node:assert/strict';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { editDraft, readDraftText } from '../dist/engine/draft.js';
import { excerpt } from '../dist/engine/draft-context.js';
import { guide } from '../dist/guidance.js';
import { mapMcpActions } from '../dist/mcp-routes.js';
import { Vault } from '../dist/workspace.js';

const change = (file, oldText, newText) => ({ file, oldText, newText });
function fixture(t) {
  const box = fs.mkdtempSync(join(tmpdir(), 'fa-draft-'));
  const root = join(box, 'project');
  fs.mkdirSync(root);
  t.after(() => {
    assert.equal(resolve(box, '..'), resolve(tmpdir()));
    fs.rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  const v = new Vault(root, join(box, 'store'));
  const a = { id: 'a1', focus: { file: 'a.py' }, additional: [{ focus: { file: 'b.py' } }] };
  const s = { root: v.root, id: v.reserve(), attempts: [a] };
  const base = join(v.dir(s.id), 'base');
  const draft = join(v.dir(s.id), a.id, 'edit');
  for (const dir of [root, base, draft]) {
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(join(dir, 'a.py'), '\uFEFF# π\r\nA\r\nB\r\n', { mode: 0o755 });
    fs.writeFileSync(join(dir, 'b.py'), 'aaa\n');
    fs.writeFileSync(join(dir, 'outside.py'), 'outside\n');
  }
  return {
    v,
    a,
    s,
    root,
    draft,
    base,
    read: (file) => readDraftText(v, s, a, file),
    edit: (...edits) => editDraft(v, s, a, edits),
  };
}

test('retries an unchanged or inconclusive draft without touching the project or the base', (t) => {
  const { a, root, draft, base, read, edit } = fixture(t);
  const old = read('a.py');
  const mode = fs.statSync(join(draft, 'a.py')).mode;
  fs.writeFileSync(join(root, 'a.py'), 'new user edit');
  a.result = { status: 'rejected', reason: 'unchanged in the trial copy' };
  edit(change('a.py', 'A\nB', 'C\nD'), change('b.py', 'aaa', '$&'), change('a.py', 'D', 'E\nF'));
  assert.equal(read('a.py'), '\uFEFF# π\r\nC\r\nE\r\nF\r\n');
  assert.equal(read('b.py'), '$&\n');
  assert.equal(fs.statSync(join(draft, 'a.py')).mode, mode);
  a.result = { status: 'inconclusive' };
  edit(change('a.py', '\nE\nF', ''), change('b.py', '$&', 'final'));
  assert.equal(read('a.py'), '\uFEFF# π\r\nC\r\n');
  assert.equal(read('b.py'), 'final\n');
  assert.equal(fs.readFileSync(join(base, 'a.py'), 'utf8'), old);
  assert.equal(fs.readFileSync(join(root, 'a.py'), 'utf8'), 'new user edit');
  assert.equal(fs.readFileSync(join(root, 'b.py'), 'utf8'), 'aaa\n');
});

test('rejects stale, ambiguous, empty, cancelling or oversized edits before writing any file', (t) => {
  const { draft, read, edit } = fixture(t);
  const before = read('a.py');
  const first = change('a.py', 'A', 'C');
  assert.throws(() => edit(first, change('b.py', 'aa', 'z')), /ambiguous/i);
  assert.throws(() => edit(first, change('b.py', 'absent', 'z')), /not found/);
  assert.throws(() => edit(first, change('b.py', '', 'z')), /oldText/);
  assert.throws(() => edit(first, change('a.py', 'C', 'A')), /cancel/);
  assert.throws(() => edit(first, change('b.py', 'aaa', '\0')), /UTF-8/);
  assert.throws(() => edit(first, change('b.py', 'aaa', 'π'.repeat(250000))), /500,000/);
  assert.throws(() => edit(...Array(65).fill(first)), /64/);
  assert.throws(() => edit(), /64/);
  assert.throws(() => edit(change('a.py', 'A\nB', 'A\r\nB')), /unchanged/);
  fs.writeFileSync(join(draft, 'b.py'), 'one\ntwo\none\r\ntwo');
  assert.throws(() => edit(first, change('b.py', 'one\ntwo', 'z')), /ambiguous/i);
  assert.equal(read('a.py'), before);
});

test('read and write use exactly the selected source paths, even with hostile metadata', (t) => {
  const { a, s, draft, read, edit } = fixture(t);
  const refuses = (file) => {
    assert.throws(() => read(file));
    assert.throws(() => edit(change(file, 'a', 'x')));
  };
  refuses('outside.py');
  for (const file of ['../b.py', 'x\\b.py', '.git/config', '.env', 'test/a.py', 'a.py:data']) {
    a.focus.file = file;
    refuses(file);
  }
  a.focus.file = 'a.py';
  a.id = '../../other';
  refuses('a.py');
  a.id = 'a1';
  s.attempts = [];
  refuses('a.py');
  s.attempts = [a];
  for (const data of [Buffer.from([0xff]), Buffer.from([0]), Buffer.alloc(2_000_001, 97)]) {
    fs.writeFileSync(join(draft, 'a.py'), data);
    refuses('a.py');
  }
});

test('applied, interrupted and successful trials can be inspected but cannot be edited', (t) => {
  const { a, s, read, edit } = fixture(t);
  const check = () => {
    assert.throws(() => edit(change('b.py', 'aaa', 'x')), /new draft/);
    assert.equal(read('b.py'), 'aaa\n');
  };
  s.delivery = { attempt: a.id };
  check();
  delete s.delivery;
  s.applied = a.id;
  check();
  delete s.applied;
  a.result = { status: 'keep' };
  check();
});

test('source excerpts keep the requested trial pinned, trim final CRLF and respect saved proof', async (t) => {
  const { v, a, s } = fixture(t);
  const view = async () =>
    mapMcpActions(
      guide({
        action: 'context',
        session: s.id,
        currentAttempt: 'a2',
        draftSource: await excerpt(v, s, a, '1:2'),
      }),
    );
  const draft = await view();
  assert.equal(draft.draftSource.text, '\uFEFF# π\r\nA');
  assert.equal(draft.draftSource.attempt, 'a1');
  assert.equal(draft.currentAttempt, 'a2');
  assert.equal(draft.actions[0].tool, 'fast_verify');
  assert.equal(draft.actions[1].args.lines, '3:3');
  assert.ok(draft.actions.every((item) => item.args.attempt === 'a1'));
  a.result = { status: 'keep' };
  const saved = await view();
  assert.equal(saved.draftSource.editable, false);
  assert.doesNotMatch(saved.summary, /fast_verify/);
  assert.equal(saved.actions[0].args.action, 'diff');
  assert.ok(saved.actions.every((item) => item.args.attempt === 'a1' && item.tool === 'fast_status'));
});

test('hard-linked files and a linked draft directory cannot expose the project', (t) => {
  const { root, draft, read, edit } = fixture(t);
  fs.unlinkSync(join(draft, 'b.py'));
  fs.linkSync(join(root, 'b.py'), join(draft, 'b.py'));
  assert.throws(() => read('b.py'), /unlinked/);
  assert.throws(() => edit(change('b.py', 'aaa', 'x')), /unlinked/);
  fs.renameSync(draft, draft + '-saved');
  fs.symlinkSync(root, draft, process.platform === 'win32' ? 'junction' : 'dir');
  assert.throws(() => read('a.py'), /linked/);
  assert.throws(() => edit(change('a.py', 'A', 'x')), /linked/);
  assert.equal(fs.readFileSync(join(root, 'b.py'), 'utf8'), 'aaa\n');
});

test('a late write failure rolls back the other trial file and cleans staged files', (t) => {
  const { draft, read, edit } = fixture(t);
  const before = read('a.py');
  const rename = fs.renameSync;
  const fail = t.mock.method(fs, 'renameSync', (from, to) => {
    if (to === join(draft, 'b.py')) throw new Error('test write failure');
    return rename(from, to);
  });
  syncBuiltinESMExports();
  try {
    assert.throws(() => edit(change('a.py', 'A', 'Z'), change('b.py', 'aaa', 'b')), /test write failure/);
  } finally {
    fail.mock.restore();
    syncBuiltinESMExports();
  }
  assert.equal(read('a.py'), before);
  assert.equal(read('b.py'), 'aaa\n');
  assert.deepEqual(fs.readdirSync(draft).sort(), ['a.py', 'b.py', 'outside.py']);
});
