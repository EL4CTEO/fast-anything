import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { join } from 'node:path';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';

const python = spawnSync('python', ['-I', '-c', 'import ast']).status === 0;

test(
  'both versions of a Python program load their modules the same way',
  { timeout: 300000, skip: !python && 'requires Python' },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa-bytecode-'));
    const root = join(box, 'project');
    mkdirSync(root);
    const old = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(box, 'home');
    process.env.FA_TEST_LOADED = join(box, 'loaded.txt');
    t.after(() => {
      if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = old;
      delete process.env.FA_TEST_LOADED;
      rmSync(box, { recursive: true, force: true, maxRetries: 4 });
    });
    // Compiling these takes longer than the work. Planted errors make the original's file a written one.
    const many = Array.from(
      { length: 3000 },
      (_, i) => `def f${i}(a, b=${i}):\n    return [a, b, {'k${i}': a}]\n`,
    ).join('\n');
    const work =
      'def work(n):\n    total = 0\n    for i in range(n):\n        total += i * i % 7\n    return total\n';
    writeFileSync(join(root, 'big.py'), many);
    writeFileSync(join(root, 'lib.py'), many + '\n' + work);
    writeFileSync(
      join(root, 'main.py'),
      [
        'import os, sys, big, lib',
        'print(lib.work(300000), lib.work(200000))',
        "with open(os.environ['FA_TEST_LOADED'], 'a') as f:",
        "    print('candidate' if '+ 0' in open('lib.py').read() else 'original',",
        '          all(os.path.exists(m.__spec__.cached) for m in (big, lib)), file=f)',
      ].join('\n') + '\n',
    );
    const engine = new Engine(root);
    const { session } = await engine.execute('scan', { argv: ['python', 'main.py'] });
    const p = await engine.execute('prepare', { session, focus: 'lib.py::work', strategy: 'algorithm' });
    const file = join(p.workspace, 'lib.py');
    writeFileSync(file, readFileSync(file, 'utf8').replace('i * i % 7', 'i * i % 7 + 0'));
    writeFileSync(process.env.FA_TEST_LOADED, '');
    const { attempt } = await engine.execute('verify', { session, attempt: p.attempt.id, runs: 3 });
    const { result } = attempt;
    assert.ok(result.timing, JSON.stringify(result).slice(0, 600));
    assert.notEqual(result.status, 'keep', 'an edit that does nothing won');
    // Compiling needs several times the memory of loading: the surest sign of a side that had to.
    const { base, trial, control } = result.timing.resources.resident.samples;
    const typical = (list) => [...list].sort((a, b) => a - b)[list.length >> 1];
    for (const side of [base, control])
      assert.ok(
        Math.abs(typical(side) / typical(trial) - 1) < 0.15,
        JSON.stringify({ base, trial, control }),
      );
    const lines = readFileSync(process.env.FA_TEST_LOADED, 'utf8').trim().split(/\r?\n/);
    for (const side of ['original', 'candidate'])
      assert.deepEqual(
        new Set(lines.filter((l) => l.startsWith(side))),
        new Set([side + ' True']),
        lines.join(),
      );
  },
);
