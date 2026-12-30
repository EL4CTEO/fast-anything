import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { test } from 'node:test';
import { launchEditor } from '../dist/system.js';

const windows = process.platform === 'win32';

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'fa editor '));
  const project = join(root, 'project');
  mkdirSync(project);
  const original = process.env.PATH;
  t.after(() => {
    process.env.PATH = original;
    rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  });
  // An unrelated file with the same name in the edited copy must never win.
  writeFileSync(join(project, basename(process.execPath)), '');
  const run = (program) =>
    launchEditor(program, project, 'process.stdout.write("editor ran")', join(root, 'logs'));
  return { root, run };
}

test('a custom editor can be selected by absolute path outside PATH', async (t) => {
  const { root, run } = fixture(t);
  process.env.PATH = root;
  assert.equal(await run(process.execPath), 'editor ran');
});

test(
  'an editor named with .exe comes from PATH, without adding a suffix',
  { skip: !windows },
  async (t) => {
    const { run } = fixture(t);
    process.env.PATH = '.;' + dirname(process.execPath);
    assert.equal(await run(basename(process.execPath)), 'editor ran');
  },
);

test('custom Windows editors reject relative paths and batch files', { skip: !windows }, async (t) => {
  const { root, run } = fixture(t);
  for (const program of [
    '.\\editor.exe',
    '\\editor.exe',
    'C:editor.exe',
    'editor.bat',
    join(root, 'editor.cmd'),
  ])
    await assert.rejects(async () => run(program), /--agent/);
});
