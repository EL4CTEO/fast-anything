import { test } from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { runInNewContext } from 'node:vm';
import { fileURLToPath } from 'node:url';

// Exercise the real probe with a known V8 profile, without sampling a live process.
const probe = new URL('../crates/fa-lang-node/rt/probe.cjs', import.meta.url);
const require = createRequire(probe);
const code = readFileSync(probe, 'utf8');
const root = dirname(fileURLToPath(import.meta.url));
const url = resolve(root, 'bench.js');
const frame = (functionName) => ({ functionName, url, lineNumber: 0, columnNumber: 0 });

function report(samples, source = 'unique(n);', line = 1) {
  const profile = {
    nodes: [
      { id: 1, callFrame: frame('(root)'), children: [2] },
      { id: 2, callFrame: frame(''), children: [3], positionTicks: [{ line, ticks: 2 }] },
      { id: 3, callFrame: frame('unique') },
    ],
    samples,
    timeDeltas: samples.map((_, i) => (i ? 1000 : 12500)),
  };
  class Session {
    connect() {}
    post(method, callback) {
      if (method === 'Profiler.stop') callback(null, { profile });
    }
    disconnect() {}
  }
  let result;
  const spec = { root, out_dir: root, io: false, interval_s: 0.00025 };
  const fs = {
    existsSync: () => false,
    readFileSync: (file) => (file === 'spec' ? JSON.stringify(spec) : source),
    statSync: () => ({ size: source.length, isFile: () => true }),
    writeFileSync: (_, data) => (result = JSON.parse(data)),
    renameSync() {},
  };
  const app = Object.assign(new EventEmitter(), {
    pid: 42,
    env: { FAST_PROBE_SPEC: 'spec' },
    hrtime: process.hrtime,
    versions: process.versions,
    argv: ['node', url],
  });
  const mocks = {
    'node:fs': fs,
    'node:module': {},
    'node:inspector': { Session },
    './wrap.cjs': { ...require('./wrap.cjs'), installRewriter() {} },
  };
  runInNewContext('(function () {' + code + '\n})();', {
    require: (id) => mocks[id] ?? require(id),
    process: app,
    __dirname: dirname(fileURLToPath(probe)),
  });
  app.emit('exit');
  assert.deepEqual(result.notes, []);
  return result;
}

test('the requested sampling interval is never reported as a measurement', () => {
  assert.equal(report([]).interval_s, 0);
  assert.equal(report(Array(20).fill(3)).interval_s, 0);
  assert.equal(report(Array(21).fill(3)).interval_s, 0.001);
});

test('call names in comments, strings and regular expressions do not move V8 samples', () => {
  const ticks = [3, 2, 2, 3];
  const unique = (source, line) =>
    report(ticks, source, line).functions.find((f) => f.name === 'unique').self_s;
  const own = unique('checksum(n);');
  const moved = unique('unique(n);');
  assert.equal(moved - own, 0.002);
  assert.equal(unique('log(n); // unique(n)'), own);
  assert.equal(unique('/* disabled\nunique(n); */ log(n);', 2), own);
  assert.equal(unique('log("unique(n)");'), own);
  assert.equal(unique('const re = /unique(n)/;'), own);
  assert.equal(unique('unique`text`;'), moved);
  assert.equal(unique('/* comment */ unique(n);'), moved);
});
