import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { isBuiltin } from 'node:module';

const probe = fileURLToPath(new URL('../crates/fa-lang-node/rt/probe.cjs', import.meta.url));

function collect(t, script) {
  const root = mkdtempSync(join(tmpdir(), 'fa-node-sql-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const spec = join(root, 'spec.json');
  writeFileSync(spec, JSON.stringify({ root, out_dir: root, mode: 'profile', io: true }));
  writeFileSync(
    join(root, 'app.cjs'),
    [
      "const {DatabaseSync} = require('node:sqlite');",
      "const db = new DatabaseSync(':memory:');",
      "const query = db.prepare('select ? as value');",
      script,
      'db.close();',
    ].join('\n'),
  );
  const child = spawnSync(process.execPath, ['--require', probe, 'app.cjs'], {
    cwd: root,
    env: { ...process.env, FAST_PROBE_SPEC: spec },
    encoding: 'utf8',
    windowsHide: true,
    timeout: 60000,
  });
  assert.equal(child.status, 0, child.stderr);
  const files = readdirSync(root).filter((name) => /^probe-.*\.json$/.test(name));
  assert.equal(files.length, 1);
  const report = JSON.parse(readFileSync(join(root, files[0]), 'utf8'));
  return report.io.filter((row) => row.kind === 'sql' && row.key.toLowerCase().includes('select'));
}
const options = { skip: isBuiltin('node:sqlite') ? false : 'needs node:sqlite' };

test('a saturated SQL key keeps an exact count until one more distinct value arrives', options, (t) => {
  for (const n of [4999, 5000, 5001]) {
    const rows = collect(t, 'for(let i=0;i<' + (n + 7) + ';i++) query.get(i%' + n + ');');
    assert.equal(rows.length, 1);
    assert.equal(rows[0].count, n + 7);
    assert.equal(rows[0].distinct, n <= 5000 ? n : null);
  }
});
test('two fully observed SQL sites count their own parameters', options, (t) => {
  const rows = collect(
    t,
    [
      'function first(){for(let i=0;i<5;i++)query.get(1)}',
      'function second(){for(let i=0;i<10;i++)query.get(i+10)}',
      'first(); second();',
    ].join('\n'),
  );
  assert.equal(rows.length, 2);
  const counts = rows.map(({ count, distinct }) => [count, distinct]).sort((a, b) => a[0] - b[0]);
  assert.deepEqual(counts, [
    [5, 1],
    [10, 10],
  ]);
});
test('a second SQL site discovered after sampling cannot inherit all parameters', options, (t) => {
  const rows = collect(
    t,
    [
      'function first(){for(let i=0;i<300;i++)query.get(1)}',
      'function second(){for(let i=0;i<1000;i++)query.get(i+10)}',
      'first(); second();',
    ].join('\n'),
  );
  assert.equal(rows.length, 2);
  assert.equal(
    rows.reduce((n, r) => n + r.count, 0),
    1300,
  );
  for (const row of rows) assert.equal(row.distinct, null);
});
