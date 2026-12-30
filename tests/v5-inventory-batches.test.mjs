import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { inspect, recheck } from '../dist/size/inventory.js';

test('build metadata batches preserve order, partial batches, directories and mutation detection', async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-inventory-'));
  t.after(() => rmSync(root, { force: true, recursive: true }));
  const file = (name) => join(root, 'dist', name);
  mkdirSync(file('nested'), { recursive: true });
  const expected = [];
  for (let i = 0; i < 53; ++i) {
    const name = (i % 3 ? '' : 'nested/') + i + '.js';
    writeFileSync(file(name), Buffer.alloc(i));
    expected.push('dist/' + name);
  }
  const state = await inspect(root, 'dist', () => {});
  assert.equal(state.directories, 2);
  assert.equal(state.total, 1378);
  assert.deepEqual(
    state.entries.map((item) => item.file),
    expected.sort(),
  );
  await recheck(root, state);
  writeFileSync(file('50.js'), 'changed');
  await assert.rejects(recheck(root, state), /changed/);
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    inspect(root, 'dist', () => {}, controller.signal),
    /abort/i,
  );
  const outside = join(root, 'outside');
  mkdirSync(outside);
  symlinkSync(outside, file('link'), process.platform === 'win32' ? 'junction' : 'dir');
  await assert.rejects(
    inspect(root, 'dist', () => {}),
    /link or special/,
  );
});
