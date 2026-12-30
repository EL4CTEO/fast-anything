import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';

test('a stable command does not make aliased clock or random reads cacheable', { timeout: 180000 }, (t) => {
  const box = mkdtempSync(join(tmpdir(), 'fa-clock-'));
  t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
  const cwd = join(box, 'project');
  mkdirSync(cwd);
  const run = (...args) => {
    const p = spawnSync(process.execPath, [resolve('dist/cli.js'), ...args], {
      cwd,
      env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') },
      encoding: 'utf8',
      windowsHide: true,
      timeout: 90000,
    });
    assert.equal(p.status, 0, p.stderr + p.stdout);
    return JSON.parse(p.stdout);
  };
  const bodies = {
    sample: 'const draw = Math.random; return score + draw();',
    stamp: 'const read = Date.now; return score + read();',
    fixed: 'return score + new Date(0).getTime();',
  };
  writeFileSync(
    join(cwd, 'readings.mjs'),
    Object.entries(bodies)
      .map(([name, body]) =>
        [
          'export function ' + name + '(x) {',
          '  let score = x;',
          '  for (let i = 1; i <= 75000; i++) score += Math.sqrt(i);',
          '  ' + body,
          '}',
        ].join('\n'),
      )
      .join('\n\n') + '\n',
  );
  writeFileSync(
    join(cwd, 'main.mjs'),
    [
      'import { sample, stamp, fixed } from "./readings.mjs";',
      'for (let i = 0; i < 500; i++) {',
      '  if (!Number.isFinite(sample(42) + stamp(42) + fixed(42))) throw Error("non-finite");',
      '}',
      'console.log("OK");',
    ].join('\n') + '\n',
  );
  const { scan, session } = run('scan', '--json', '--', process.execPath, 'main.mjs');
  assert.equal(scan.level, 'replay');
  assert.equal(scan.stdoutChecks.census, true);
  const results = {};
  for (const name of Object.keys(bodies)) {
    const hot = scan.hot.find((row) => row.symbol.name === name);
    assert.equal(hot?.calls, 500, name);
    assert.equal(hot.distinct, 1, name);
    const { plan } = run(
      'plan',
      '--json',
      '--session',
      session,
      '--native',
      '--focus',
      'readings.mjs::' + name,
    );
    assert.equal(plan.focus.name, name);
    results[name] = { pure: hot.pure, cache: plan.choices.some((c) => c.strategy === 'cache') };
  }
  assert.deepEqual(results, {
    sample: { pure: false, cache: false },
    stamp: { pure: false, cache: false },
    fixed: { pure: true, cache: true },
  });
});
