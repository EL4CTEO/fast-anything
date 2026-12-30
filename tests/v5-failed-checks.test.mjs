import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { join } from 'node:path';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';
import { failureLine } from '../dist/views/format.js';

test('a check that fails without the edit does not reject the edit', { timeout: 120000 }, async (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa-checks-'));
  const root = join(box, 'project');
  const broken = join(box, 'broken');
  mkdirSync(root);
  const old = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'home');
  t.after(() => {
    if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = old;
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  writeFileSync(join(root, 'lib.mjs'), 'export const answer = () => 42;\n');
  writeFileSync(join(root, 'bench.mjs'), "import {answer} from './lib.mjs'; console.log(answer());\n");
  writeFileSync(
    join(root, 'check.mjs'),
    "import {existsSync} from 'node:fs'; if (existsSync(" +
      JSON.stringify(broken) +
      ")) { console.error('Compiling app\\nerror: disk is full'); process.exit(1); }\n",
  );
  const engine = new Engine(root);
  const { session } = await engine.execute('scan', {
    whole: true,
    argv: ['node', 'bench.mjs'],
    test: ['node', 'check.mjs'],
  });
  const p = await engine.execute('prepare', { session, mode: 'native', focus: 'lib.mjs' });
  writeFileSync(join(p.workspace, 'lib.mjs'), 'export const answer = () => 40 + 2;\n');
  writeFileSync(broken, '');
  const { result } = (await engine.execute('verify', { session, attempt: p.attempt.id })).attempt;
  assert.equal(result.status, 'inconclusive');
  assert.match(result.reason, /without the edit, test failed\. /);
  assert.match(failureLine(result.reason), /test failed\. error: disk is full$/);
});

test('a failed build shows the line with the error', () => {
  const built = (text) => failureLine('build failed. ' + text);
  assert.equal(
    built('Compiling app v0.1.0\nerror: linking with `link.exe` failed: exit code: 1104\n  |'),
    'build failed. error: linking with `link.exe` failed: exit code: 1104',
  );
  assert.equal(
    built('> tsc\nsrc/a.ts(3,1): error TS2304: no name'),
    'build failed. src/a.ts(3,1): error TS2304: no name',
  );
  assert.equal(built('error[E0433]: first\nerror: second'), 'build failed. error[E0433]: first');
  assert.equal(built('make: nothing\nto do'), 'build failed. make: nothing');
  assert.equal(failureLine('slower than baseline\nerror: x'), 'slower than baseline');
});
