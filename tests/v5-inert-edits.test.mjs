import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { join } from 'node:path';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';

test(
  'a comment-only candidate still faces the checks, but cannot win a timing lottery',
  { timeout: 120000 },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa-trivia-'));
    const root = join(box, 'project');
    mkdirSync(root);
    const old = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(box, 'home');
    t.after(() => {
      if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = old;
      rmSync(box, { recursive: true, force: true });
    });
    const source = 'export function answer() { return 42; }\n';
    writeFileSync(join(root, 'lib.mjs'), source);
    writeFileSync(join(root, 'bench.mjs'), "import {answer} from './lib.mjs'; console.log(answer());\n");
    writeFileSync(
      join(root, 'check.mjs'),
      "import {readFileSync} from 'node:fs'; if (readFileSync('lib.mjs','utf8').includes('broken')) throw Error('failed check');\n",
    );
    const engine = new Engine(root);
    const { session } = await engine.execute('scan', {
      whole: true,
      argv: ['node', 'bench.mjs'],
      test: ['node', 'check.mjs'],
    });
    const p = await engine.execute('prepare', { session, mode: 'native', focus: 'lib.mjs' });
    const request = { session, attempt: p.attempt.id };
    const verify = async (text, args = {}) => {
      writeFileSync(join(p.workspace, 'lib.mjs'), text);
      const v = await engine.execute('verify', { ...request, ...args });
      assert.equal(v.winner, undefined);
      return v.attempt.result;
    };
    const cosmetic = await verify(source + '// Notes about the public API.\n');
    assert.equal(cosmetic.status, 'inconclusive');
    assert.deepEqual(cosmetic.checks, ['test']);
    assert.equal(cosmetic.observed.stdout, 'exact');
    assert.match(cosmetic.reason, /no executable change/i);
    assert.equal(cosmetic.timing, undefined);
    await assert.rejects(
      engine.execute('apply', { session }),
      /No verified change to apply|is not the verified change/,
    );
    const broken = await verify(source + '// broken\n');
    assert.equal(broken.status, 'rejected');
    assert.match(broken.reason, /test failed/i);
    const different = await verify(source.replace('42', '41'));
    assert.equal(different.status, 'rejected');
    assert.match(different.reason, /output, state or exit status differs/i);
    const explicit = await verify(source + '// measure it explicitly\n', { runs: 3 });
    assert.equal(explicit.timing.samples.base.length, 3);
    assert.notEqual(explicit.status, 'keep');
    const real = await verify(source.replace('42', '40 + 2'), { runs: 3, gain: 0.99 });
    assert.equal(real.timing.samples.trial.length, 3);
  },
);
