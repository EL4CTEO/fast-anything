import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';

for (const [runtime, engine] of [
  [process.execPath, 'V8'],
  [process.env.FA_BUN ?? 'bun', 'JavaScriptCore'],
]) {
  test('labels unattributed CPU frames for ' + engine, (t) => {
    const check = spawnSync(runtime, ['--version']);
    if (check.error?.code === 'ENOENT' && engine === 'JavaScriptCore') return t.skip('Bun unavailable');
    assert.equal(check.status, 0);
    const dir = mkdtempSync(join(tmpdir(), 'fa-profile-engine-'));
    t.after(() => rmSync(dir, { force: true, recursive: true }));
    const out = join(dir, 'output.json');
    const job = join(dir, 'job.json');
    const entry = join(dir, 'program.js');
    writeFileSync(entry, 'void 0;\n');
    writeFileSync(job, JSON.stringify({ root: dir, dir, entry, out }));
    writeFileSync(
      join(dir, 'run.cpuprofile'),
      JSON.stringify({
        startTime: 0,
        endTime: 1000,
        samples: [1],
        timeDeltas: [1000],
        nodes: [
          {
            id: 1,
            children: [],
            callFrame: { url: '', functionName: 'native', lineNumber: -1, columnNumber: -1 },
          },
        ],
      }),
    );
    const result = spawnSync(runtime, [resolve('crates/fa-profiles/src/node/runner.mjs'), 'profile', job], {
      encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    assert.ok(
      JSON.parse(readFileSync(out, 'utf8'))
        .notes.join(' ')
        .includes(engine + ' / native 100%'),
    );
  });
}
