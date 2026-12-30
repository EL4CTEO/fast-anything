import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';

test('only explicit agent budgets share a deadline across scan and verification', async (t) => {
  const { Engine } = await import('../dist/engine.js');
  const engine = new Engine(process.cwd());
  let deadline;
  t.mock.method(Engine.prototype, 'perform', function (action) {
    deadline = this.budgetDeadline;
    return { action, outcome: 'inconclusive', summary: 'Stopped before checkout.' };
  });
  for (const command of ['go', 'optimize', 'verify']) {
    const start = performance.now();
    await engine.execute(command, { budget: 40 });
    assert.ok(deadline >= start + 40_000 && deadline <= performance.now() + 40_000);
    await engine.execute(command);
    assert.equal(deadline, undefined);
  }
});

test('a missing replay cannot turn a benchmark driver into a whole-command candidate', async () => {
  // Exercise the real decision path without creating checkouts or depending on benchmark timing.
  const entry = new URL('../dist/engine/verification.js', import.meta.url).href;
  const mocks = new Map([
    [
      '../system.js',
      `export const atomic = () => {}, nonce = () => 'trial', hash = () => 'digest',
        errorText = e => e.message;
      export async function worker({ whole, runs, runLimit }) {
        if (!whole) throw Error('no replayable calls were recorded');
        return { status: 'inconclusive', reason: 'whole command reached', runs, runLimit };
      }`,
    ],
    ['../checkout.js', 'export const copy = () => {};'],
    ['../limits.js', 'export const enforceLimits = () => {}, needsGraphics = () => false;'],
    [
      'node:fs',
      `export const existsSync = () => false, readFileSync = () => 'source',
        statSync = () => ({isFile: () => true}), lstatSync = () => ({ino: 0n, isDirectory: () => true}),
        mkdirSync = () => {}, renameSync = () => {};`,
    ],
    [
      '../workspace.js',
      `import {join as safe} from 'node:path'; export {safe};
       export class MissingEdit extends Error {}
       export const git = () => {}, sealCopy = () => {}, writeCommit = () => {}, releaseLibraries = () => {};`,
    ],
    [
      '../languages.js',
      `export const measuredBy = (_, file) => file === 'bench.mjs' ? 'lib.mjs' : undefined,
        projectFiles = () => {};`,
    ],
    ['../planner.js', 'export const targets = () => [];'],
    ['../regression/python.js', 'export const isolatedPython = async () => true;'],
  ]);
  const hooks = registerHooks({
    resolve(specifier, context, next) {
      if (context.parentURL !== entry || !mocks.has(specifier)) return next(specifier, context);
      return {
        shortCircuit: true,
        url: 'data:text/javascript,' + encodeURIComponent(mocks.get(specifier)),
      };
    },
  });
  try {
    const { verify } = await import(entry);
    async function trial(file, whole, remaining, runs, saved) {
      const attempt = { id: 'a1', focus: { file, name: 'measure' }, choice: { kind: 'local' } };
      const host = {
        budgetDeadline: remaining === undefined ? undefined : performance.now() + 1000 * remaining,
        progress() {},
        vault: { dir: () => 'session', save() {}, patch: () => ({ patch: 'edit', paths: [file] }) },
      };
      const scan = {
        level: whole ? 'workload' : 'replay',
        notes: [],
        seconds: 2,
        buildSeconds: 3,
        runs: 9,
      };
      await verify(host, { id: 's1', request: { whole, runs: saved }, scan }, attempt, { runs });
      return attempt.result;
    }
    const explicit = await trial('bench.mjs', true);
    assert.equal(explicit.status, 'rejected');
    assert.match(explicit.reason, /bench\.mjs decides how much of lib\.mjs is measured/);
    assert.deepEqual(await trial('bench.mjs', false), explicit);
    const allowed = await trial('lib.mjs', false);
    assert.equal(allowed.level, 'workload');
    assert.equal(allowed.reason, 'whole command reached');
    assert.equal(allowed.runs, undefined);
    assert.equal(allowed.runLimit, undefined);
    const automatic = await trial('lib.mjs', true, 35);
    assert.equal(automatic.runs, undefined);
    assert.equal(automatic.runLimit, 3);
    for (const [requested, expected] of [
      [11, 11],
      [undefined, 8],
    ]) {
      const fixed = await trial('lib.mjs', true, 35, requested, 8);
      assert.equal(fixed.runs, expected);
      assert.equal(fixed.runLimit, undefined);
    }
    assert.equal((await trial('lib.mjs', true, 1500)).runLimit, 100);
    // At 66 seconds, six whole rounds fit. A failed replay no longer needs a recorder.
    assert.equal((await trial('lib.mjs', false, 66)).runLimit, 6);
  } finally {
    hooks.deregister();
  }
});
