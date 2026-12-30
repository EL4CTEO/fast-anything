import assert from 'node:assert/strict';
import test from 'node:test';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ignoredFile } from '../dist/ignored.js';
import { Vault } from '../dist/workspace.js';
import { problem } from '../dist/problems.js';

test('a file that only the project has is named when a command cannot find it', (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa ignored '));
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  const root = join(box, 'project');
  const base = join(box, 'base');
  for (const dir of [join(root, 'src'), join(root, 'venv', 'site-packages'), base])
    mkdirSync(dir, { recursive: true });
  execFileSync('git', ['init', '-q'], { cwd: root });
  writeFileSync(join(root, '.gitignore'), '_version.py\ndata.json\nvenv/\n');
  writeFileSync(join(root, 'src', '_version.py'), '');
  writeFileSync(join(root, 'data.json'), '{}');
  writeFileSync(join(root, 'new.json'), '{}');
  writeFileSync(join(root, 'venv', 'site-packages', 'click.py'), '');
  const find = (message) => ignoredFile(message, root, base)?.file;

  assert.equal(find("ModuleNotFoundError: No module named '_version'"), 'src/_version.py');
  assert.equal(find("FileNotFoundError: No such file or directory: 'data.json'"), 'data.json');
  assert.equal(find("ENOENT: no such file, open '" + join(base, 'data.json') + "'"), 'data.json');
  assert.equal(find('stat ' + join(base, 'data.json') + ': file not found'), 'data.json', 'not quoted');
  assert.equal(find("No such file or directory: 'new.json'"), undefined, 'Git does not ignore it');
  assert.equal(find("No such file or directory: 'gone.json'"), undefined, 'the project lacks it too');
  assert.equal(find("No such file or directory: '../../x.json'"), undefined, 'outside the project');
  assert.equal(find("ModuleNotFoundError: No module named 'click'"), undefined, 'an installed package');
  assert.equal(find("ValueError: bad value 'data.json'"), undefined, 'nothing was missing');

  const said = problem(
    new Error(
      "baseline failed. ModuleNotFoundError: No module named '_version'\n" +
        'src/_version.py is in your project, but Git ignores it, so the private copy does not have it.',
    ),
  );
  assert.equal(said.code, 'file_ignored');
  assert.match(said.hint, /track it in Git/);
});

test('a project with a submodule is copied without it', async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa submodule '));
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  const root = join(box, 'project');
  const inner = join(root, 'extra');
  mkdirSync(inner, { recursive: true });
  const git = (cwd, ...args) =>
    execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t.invalid', ...args], { cwd });
  writeFileSync(join(inner, 'helper.py'), 'x = 1\n');
  git(inner, 'init', '-q');
  git(inner, 'add', '-A');
  git(inner, 'commit', '-qm', 'inner');
  writeFileSync(join(root, 'app.py'), 'print(1)\n');
  git(root, 'init', '-q');
  git(root, 'add', '-A');
  assert.match(git(root, 'ls-files', '--stage').toString(), /^160000 .*extra$/m);

  const said = [];
  const copy = await new Vault(root, join(box, 'home')).snapshot((message) => said.push(message));
  assert.ok(existsSync(join(copy.base, 'app.py')));
  assert.ok(!existsSync(join(copy.base, 'extra', 'helper.py')));
  assert.ok(said.includes('Skipping submodules · 1'), said.join());
  assert.deepEqual(
    ignoredFile("FileNotFoundError: No such file or directory: 'extra/helper.py'", root, copy.base),
    { file: 'extra/helper.py', submodule: true },
  );
});
