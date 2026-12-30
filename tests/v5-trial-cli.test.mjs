import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { action, forProject } from '../dist/commands.js';
import { helpData } from '../dist/help.js';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const pins = { session: 'missing-1', attempt: 'a1' };
const edits = [{ file: 'main.py', oldText: 'x = 2 + 2\n', newText: 'x = 4\n' }];

function isolatedCli(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa trial flags '));
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  const cwd = join(box, 'project');
  mkdirSync(cwd);
  return (...args) => {
    const r = spawnSync(process.execPath, [cli, '--json', ...args], {
      cwd,
      windowsHide: true,
      encoding: 'utf8',
      env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'state') },
    });
    assert.equal(r.status, 1, r.stderr + r.stdout);
    return JSON.parse(r.stdout);
  };
}

test('trial actions preserve session and attempt pins even when the session is latest', (t) => {
  const run = isolatedCli(t);
  const read = action('context', 'Read', { ...pins, focus: 'main.py', lines: '4:103' });
  const verify = action('verify', 'Check', { ...pins, edits });
  const view = forProject({ actions: [read, verify] }, process.cwd(), false, false, pins.session);
  assert.ok(view.actions[0].argv.includes('--session'));
  assert.deepEqual(JSON.parse(verify.argv.at(-1)), edits);
  // Both argument lists should pass the real CLI and schema before the missing-session lookup.
  for (const step of [read, verify]) {
    const result = run(...step.argv.slice(1));
    assert.equal(result.code, 'session_missing', result.error.message);
  }
});

test('whole-command edits take a pinned session instead of a prepared attempt', (t) => {
  const run = isolatedCli(t);
  const flags = ['--whole', '--confirm', '--edits', JSON.stringify(edits)];
  const result = run('verify', '--session', pins.session, ...flags);
  assert.equal(result.code, 'session_missing', result.error.message);
  for (const extra of [[], ['--session', pins.session, '--attempt', 'a1']]) {
    const invalid = run('verify', ...extra, ...flags);
    assert.equal(invalid.code, 'invalid_input');
    assert.match(invalid.error.message, /--edits|whole-command/);
  }
});

test('trial flags refuse unpinned sessions, unrelated commands and malformed edit JSON', (t) => {
  const run = isolatedCli(t);
  for (const args of [
    ['verify', '--session', 's1', '--edits', JSON.stringify(edits)],
    ['context', '--attempt', 'a1', '--lines', '1:2'],
    ['context', '--edits', JSON.stringify(edits)],
    ['verify', '--lines', '1:2'],
  ]) {
    const result = run(...args);
    assert.equal(result.code, 'invalid_input');
    assert.match(result.error.message, args.includes('--edits') ? /--edits/ : /--lines/);
  }
  const bad = run('verify', '--session', 's1', '--attempt', 'a1', '--edits', 'PRIVATE_SOURCE...');
  assert.match(bad.error.message, /--edits.*JSON/);
  assert.doesNotMatch(JSON.stringify(bad), /PRIVATE_SOURCE/);
});

test('human and machine help distinguish reading from editing a trial', () => {
  const context = helpData('context');
  const verify = helpData('verify');
  assert.match(context.flags['lines START:END'], /100 lines/);
  assert.match(verify.flags['edits JSON'], /oldText, newText/);
  assert.equal(verify.flags['lines START:END'], undefined);
  assert.equal(context.flags['edits JSON'], undefined);
  assert.match(context.usage, /--lines/);
  assert.match(verify.usage, /--edits/);
});
