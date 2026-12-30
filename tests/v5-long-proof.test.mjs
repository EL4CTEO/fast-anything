import assert from 'node:assert/strict';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { test } from 'node:test';
import { Engine } from '../dist/engine.js';

test(
  'Windows builds both copies on short paths and saves the trial under its patch digest',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa-long-'));
    const root = join(box, 'app');
    mkdirSync(root);
    const previous = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(box, 'h'.repeat(Math.max(1, 96 - box.length)));
    t.after(() => {
      if (previous === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = previous;
      rmSync(box, { recursive: true, force: true, maxRetries: 5 });
    });

    // Model a linker with just enough room for both temporary names. Keep
    // the actual build location in each copy so a later rename is observable.
    writeFileSync(join(root, 'fast.toml'), '[checks]\nbuild = ["node", "build.cjs"]\n');
    writeFileSync(join(root, '.gitignore'), 'built-here.txt\n');
    writeFileSync(
      join(root, 'build.cjs'),
      'const dir = process.cwd();\n' +
        "const limit = require('node:path').dirname(dir).length + 14;\n" +
        "if (dir.length > limit) throw new Error('build path too long');\n" +
        "require('node:fs').writeFileSync('built-here.txt', dir);\n",
    );
    const original = 'console.log(21 * 2);\n';
    const edited = 'console.log(42);\n';
    writeFileSync(join(root, 'app.cjs'), original);
    let dir, control, builtIn, reference;
    const built = (copy) => readFileSync(join(copy, 'built-here.txt'), 'utf8');
    const engine = new Engine(root, (step) => {
      if (!dir || step !== 'Establishing clean output') return;
      const controls = readdirSync(dir).filter((entry) => /^c-[0-9a-f]{10}$/.test(entry));
      if (controls.length !== 1) return;
      control = join(dir, controls[0]);
      builtIn = built(control);
      reference = readFileSync(join(control, 'app.cjs'), 'utf8');
    });
    const { session } = await engine.execute('scan', { whole: true, argv: [process.execPath, 'app.cjs'] });
    const draft = await engine.execute('prepare', { session, mode: 'native', focus: 'app.cjs' });
    dir = join(engine.vault.dir(session), draft.attempt.id);
    writeFileSync(join(draft.workspace, 'app.cjs'), edited);
    const { attempt } = await engine.execute('verify', { session, attempt: draft.attempt.id, runs: 3 });
    assert.ok(attempt.patch, attempt.result.reason);
    const proof = join(dir, 'proof-' + attempt.patch.slice(0, 16));
    assert.ok(proof.length >= 150);
    assert.ok(attempt.files?.['app.cjs'], attempt.result.reason);
    assert.ok(control, attempt.result.reason);
    assert.equal(builtIn, control);
    assert.equal(reference, original);
    assert.equal(existsSync(control), false);
    const temporary = built(proof);
    assert.equal(dirname(temporary), dir);
    assert.match(basename(temporary), /^p-[0-9a-f]{10}$/);
    assert.equal(existsSync(temporary), false);
    assert.equal(readFileSync(join(proof, 'app.cjs'), 'utf8'), edited);
    assert.equal(readFileSync(join(draft.workspace, 'app.cjs'), 'utf8'), edited);
    assert.equal(readFileSync(join(root, 'app.cjs'), 'utf8'), original);
  },
);
