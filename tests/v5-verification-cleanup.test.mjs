import assert from 'node:assert/strict';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  watch,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { Engine } from '../dist/engine.js';

test(
  'cancelling verification releases its control and leaves the draft ready for a fresh comparison',
  { skip: process.platform !== 'win32' },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa-stop-'));
    const root = join(box, 'app');
    const before = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(box, 'home');
    t.after(() => {
      if (before === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = before;
      rmSync(box, { recursive: true, force: true, maxRetries: 5 });
    });
    mkdirSync(root);
    const original = 'console.log(21 * 2);\n';
    const edited = 'console.log(42);\n';
    writeFileSync(join(root, 'app.cjs'), original);
    const engine = new Engine(root);
    const { session } = await engine.execute('scan', { whole: true, argv: [process.execPath, 'app.cjs'] });
    const draft = await engine.execute('prepare', { session, mode: 'native', focus: 'app.cjs' });
    writeFileSync(join(draft.workspace, 'app.cjs'), edited);
    const options = { session, attempt: draft.attempt.id, runs: 3 };
    const state = engine.vault.dir(session);
    const dir = join(state, options.attempt);
    const old = 'control-1111111111';
    mkdirSync(join(dir, old));
    writeFileSync(join(dir, old, 'keep'), 'previous');
    const controls = () => readdirSync(dir).filter((entry) => /^(?:control|c)-[0-9a-f]{10}$/.test(entry));
    const stop = new AbortController();
    let active;
    const interrupted = new Engine(
      root,
      (step) => {
        if (step === 'Establishing clean output') {
          active = controls().find((name) => name !== old);
          stop.abort();
        }
      },
      stop.signal,
    );
    await assert.rejects(interrupted.execute('verify', options), /Verification cancelled/);
    assert.ok(active);
    assert.deepEqual(controls(), [old]);
    assert.deepEqual(
      readdirSync(dir).filter((entry) => /^(?:p|proof)-/.test(entry)),
      [],
    );
    assert.equal(readFileSync(join(state, 'base', 'app.cjs'), 'utf8'), original);
    assert.equal(readFileSync(join(draft.workspace, 'app.cjs'), 'utf8'), edited);
    const { attempt } = await engine.execute('verify', options);
    assert.equal(attempt.result.timing?.samples.control.length, 3, attempt.result.reason);
    assert.equal(attempt.previous.at(-1).result.status, 'inconclusive');
    assert.deepEqual(controls(), [old]);
    assert.equal(readFileSync(join(dir, old, 'keep'), 'utf8'), 'previous');
    assert.ok(existsSync(join(dir, 'change.patch')));
    assert.equal(readFileSync(join(root, 'app.cjs'), 'utf8'), original);
    await engine.execute('report', { session });

    // Interrupt a recheck while both checkout workers are active. The previous
    // proof must stay at the same path even for a retry of the identical patch.
    const proof = join(dir, 'proof-' + attempt.patch.slice(0, 16));
    const prior = readdirSync(dir);
    const cancel = new AbortController();
    const watcher = watch(dir, () => {
      const started = readdirSync(dir).filter(
        (entry) => /^(?:control|c|p)-/.test(entry) && !prior.includes(entry),
      );
      if (started.length === 2) cancel.abort();
    });
    try {
      const retry = new Engine(root, () => {}, cancel.signal);
      await assert.rejects(retry.execute('verify', options), /Verification cancelled/);
    } finally {
      watcher.close();
    }
    assert.ok(cancel.signal.aborted);
    assert.deepEqual(readdirSync(dir).sort(), prior.sort());
    assert.equal(readFileSync(join(proof, 'app.cjs'), 'utf8'), edited);
    assert.equal(readFileSync(join(draft.workspace, 'app.cjs'), 'utf8'), edited);
  },
);
