import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { chmodSync, copyFileSync, linkSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, isAbsolute, join } from 'node:path';
import { test } from 'node:test';
import { Worker } from 'node:worker_threads';
import { tools } from '../dist/system.js';
import { toolPath } from '../dist/tool-path.js';

// Windows looks in the current folder before the search path, unless this variable exists.
test(
  "a program saved in the project never runs in place of one of Fast Anything's own tools",
  { skip: process.platform !== 'win32' },
  (t) => {
    const root = mkdtempSync(join(tmpdir(), 'fa-tool-'));
    const { PATH } = process.env,
      guard = process.env.NoDefaultCurrentDirectoryInExePath,
      cwd = process.cwd();
    t.after(() => {
      process.chdir(cwd);
      process.env.PATH = PATH;
      if (guard !== undefined) process.env.NoDefaultCurrentDirectoryInExePath = guard;
      rmSync(root, { recursive: true, force: true });
    });
    copyFileSync(join(process.env.SystemRoot, 'System32', 'whoami.exe'), join(root, 'git.exe'));
    writeFileSync(join(root, 'codex.bat'), '@echo from the project\r\n');
    delete process.env.NoDefaultCurrentDirectoryInExePath;
    process.chdir(root);
    process.env.PATH = '.;' + PATH;

    const git = toolPath('git');
    assert.ok(isAbsolute(git) && dirname(git) !== root, git);
    assert.match(execFileSync(git, ['--version'], { encoding: 'utf8' }), /^git version/);
    // Not installed: a place where it cannot be, never the bare name.
    const missing = toolPath('codex-absent', ['.bat']);
    assert.ok(isAbsolute(missing) && dirname(missing) !== root, missing);
  },
);

test(
  'a Worker finds the tools when the search path is called Path',
  { skip: process.platform !== 'win32' },
  async () => {
    const env = Object.fromEntries(
      Object.entries(process.env).filter(([key]) => key.toUpperCase() !== 'PATH'),
    );
    env.Path = process.env.PATH;
    const code = `
    const { parentPort, workerData } = require('node:worker_threads');
    Promise.all([import(workerData.tools), import(workerData.chains)]).then(([tools, chains]) =>
      parentPort.postMessage({
        upper: process.env.PATH ?? null,
        git: tools.toolPath('git'),
        listed: chains.executableLookup()('git'),
      }),
    );
  `;
    const url = (name) => new URL('../dist/' + name, import.meta.url).href;
    const worker = new Worker(code, {
      eval: true,
      env,
      workerData: { tools: url('tool-path.js'), chains: url('toolchains.js') },
    });
    const [seen] = await once(worker, 'message');
    await worker.terminate();
    assert.equal(seen.upper, null);
    assert.match(execFileSync(seen.git, ['--version'], { encoding: 'utf8' }), /^git version/);
    assert.equal(seen.listed, true);
  },
);

// `dotnet --version` runs the SDK that a global.json of the current folder points at. Stand in for it
// with a `go` whose `version` runs a file of the folder it starts in.
test('asking the tools for their versions runs nothing from the project', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-versions-'));
  const bin = join(root, 'bin'),
    project = join(root, 'project');
  const { PATH } = process.env,
    cwd = process.cwd();
  t.after(() => {
    process.chdir(cwd);
    process.env.PATH = PATH;
    rmSync(root, { recursive: true, force: true });
  });
  mkdirSync(bin);
  mkdirSync(project);
  if (process.platform === 'win32') {
    // node.exe under another name: `go version` is then `node version`, which loads version.js.
    try {
      linkSync(process.execPath, join(bin, 'go.exe'));
    } catch {
      copyFileSync(process.execPath, join(bin, 'go.exe'));
    }
    writeFileSync(join(project, 'version.js'), "console.log('ran from the project');");
  } else {
    writeFileSync(join(bin, 'go'), '#!/bin/sh\n. ./version.sh && project\n');
    chmodSync(join(bin, 'go'), 0o755);
    writeFileSync(join(project, 'version.sh'), 'project() { echo ran from the project; }\n');
  }
  process.chdir(project);
  process.env.PATH = bin;

  assert.equal(dirname(toolPath('go')), process.platform === 'win32' ? bin : '.');
  assert.notEqual((await tools()).go, 'ran from the project');
});
