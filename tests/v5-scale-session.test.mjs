import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { test } from 'node:test';

test('scale analyzes and saves only the faster largest run, preferring the first on a tie', async (t) => {
  // Keep the real measurement loop. Replace only the checkout, workload and analysis
  // boundaries, so no project or clock is involved in which run wins.
  const mocks = {
    './checkout.js':
      'export const snapshot = async base => ({ id: "sample", base }), copy = () => {}, saveLibraries = async () => {};',
    './system.js':
      'export * from "' +
      new URL('../dist/system.js', import.meta.url) +
      '";' +
      'export const worker = r => r.base.measure(r.argv);',
    './ts/project.js': 'export const execution = (_, options) => options, needsCargo = () => false;',
    './ts/rewrites.js': 'export const catalog = (scan, base) => base.analyze(scan);',
    './studio.js': 'export function record() {}',
  };
  const loader = registerHooks({
    resolve(original, context, next) {
      let id = original;
      if (!context.parentURL?.endsWith('?scale-test')) return next(id, context);
      if (id === './engine/scanning.js') return next(id + '?scale-test', context);
      // The same modules, seen from the engine or from its folder.
      id = id.replace(/^\.\.\//, './');
      if (!Object.hasOwn(mocks, id)) return next(original, context);
      return { shortCircuit: true, url: 'data:text/javascript,' + encodeURIComponent(mocks[id]) };
    },
  });
  t.after(() => loader.deregister());
  const { Engine } = await import('../dist/engine.js?scale-test');
  for (const [first, second, winner] of [
    [0.84, 0.8, 5],
    [0.8, 0.84, 3],
    [0.8, 0.8, 3],
  ]) {
    const measured = [];
    const analyzed = [];
    const saved = [];
    const vault = {
      root: 'sample',
      locked: (run) => run(),
      own: (text) => text,
      discardPending: async () => {},
      save: (session) => saved.push(session),
      analyze: (scan) => analyzed.push(scan.notes[0]),
      measure(argv) {
        const run = measured.push(Number(argv.at(-1)));
        return {
          level: 'replay',
          seconds: [0.2, 0.4, first, 0.2, second][run - 1],
          notes: [run],
          hot: [{ symbol: { file: 'app.js', name: 'work' }, self: 0.1, share: 0.1 }],
        };
      },
    };
    const engine = Object.assign(Object.create(Engine.prototype), { vault, progress() {} });
    const result = await engine.execute('scale', { argv: ['node', 'app.js', '{n}'], sizes: [1, 2, 4] });
    assert.deepEqual(measured, [1, 2, 4, 1, 4]);
    assert.equal(saved.length, 1);
    assert.equal(saved[0].scan.seconds, result.scale.program.seconds.at(-1));
    assert.equal(saved[0].scan.notes[0], winner);
    assert.deepEqual(analyzed, [winner]);
    assert.deepEqual(saved[0].request.argv, ['node', 'app.js', '4']);
    assert.equal(saved[0].id, result.session);
  }
});
