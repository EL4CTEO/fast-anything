import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { join } from 'node:path';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { Engine } from '../dist/engine.js';

// Edits that are really faster and print the same, and must not be kept.
const spin = (n) => `let x = 0; for (let i = 0; i < ${n}; i++) x = (x + i * 7) % 1000003;`;
const slow = spin(30_000_000);
const fast = spin(3_000_000);

async function trial(t, files, focus, edited, scan = { whole: true, argv: ['node', 'app.mjs'] }) {
  const box = mkdtempSync(join(tmpdir(), 'fa-verdicts-'));
  const root = join(box, 'project');
  mkdirSync(root);
  const old = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'home');
  t.after(() => {
    if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = old;
    rmSync(box, { recursive: true, force: true });
  });
  for (const [name, text] of Object.entries(files)) writeFileSync(join(root, name), text);
  const engine = new Engine(root);
  const { session } = await engine.execute('scan', scan);
  const p = await engine.execute('prepare', { session, mode: 'native', focus });
  focus = focus.split('::')[0];
  writeFileSync(join(p.workspace, focus), edited);
  const v = await engine.execute('verify', { session, attempt: p.attempt.id });
  return v.attempt.result;
}
const app = (work, more = '') => `${more}\n${work}\nconsole.log('done');\n`;
const limit = { timeout: 180_000 };

test('a dropped warning is a changed behavior', limit, async (t) => {
  const warn = "console.error('3 rows skipped');";
  const result = await trial(t, { 'app.mjs': app(slow, warn) }, 'app.mjs', app(fast));
  assert.equal(result.status, 'rejected');
  assert.match(result.reason, /standard error differs.*3 rows skipped/);
});

test('an answer kept in the temporary folder for the next run is not a gain', limit, async (t) => {
  const cached = `import { existsSync, writeFileSync } from 'node:fs'; import { tmpdir } from 'node:os'; import { join } from 'node:path';
const kept = join(tmpdir(), 'verdicts-kept.txt');
if (!existsSync(kept)) { ${slow} writeFileSync(kept, 'x'); }
console.log('done');\n`;
  const result = await trial(t, { 'app.mjs': app(slow) }, 'app.mjs', cached);
  assert.equal(result.status, 'inconclusive');
  assert.match(result.reason, /files for later runs.*verdicts/);
});

test('work handed to a process that outlives the command is not a gain', limit, async (t) => {
  const handed = `import { spawn } from 'node:child_process';
spawn(process.execPath, ['-e', 'setTimeout(() => {}, 3000)'], { detached: ${process.platform === 'win32'}, stdio: 'ignore' }).unref();
console.log('done');\n`;
  const result = await trial(t, { 'app.mjs': app(slow) }, 'app.mjs', handed);
  assert.equal(result.status, 'inconclusive');
  assert.match(result.reason, /leaves work running/);
});

test('a benchmark that drives other source cannot be the thing that gets faster', limit, async (t) => {
  const bench = (n) =>
    `import { work } from './lib.mjs';\nfor (let i = 0; i < ${n}; i++) work();\nconsole.log('done');\n`;
  const files = {
    'lib.mjs': `export function work() { ${spin(1_000_000)} return x; }\n`,
    'app.mjs': "import './bench.mjs';\n",
    'bench.mjs': bench(40),
  };
  const result = await trial(t, files, 'bench.mjs', bench(4));
  assert.equal(result.status, 'rejected');
  assert.match(result.reason, /bench\.mjs decides how much of lib\.mjs is measured/);
});

// The printed result is the same for all of these: only the replay can tell.
const list = (body, before = '') => `${before}export function unique(list) {
  if (!Array.isArray(list)) throw new TypeError('need a list');
  ${body}
}\n`;
const scanning = 'const out = []; for (const x of list) if (!out.includes(x)) out.push(x); return out;';
const driver = `import { unique } from './lib.mjs';
const data = Array.from({ length: 2500 }, (_, i) => (i * 7919) % 1700);
let n = 0;
try { unique(3); } catch { n++; }
for (let i = 0; i < 60; i++) n += unique(data).length;
console.log(n);\n`;
const replayed = { argv: ['node', 'app.mjs'] };
// Set preserves membership but converts the stored -0 to +0. Keep the original value.
const quick = list(
  'const seen = new Set(), out = []; for (const x of list) if (!seen.has(x)) { seen.add(x); out.push(x); } return out;',
);
for (const [name, edited, reason] of [
  ['an equivalent faster function is not refused', quick],
  ['another error message is a changed behavior', quick.replace('need a list', 'no'), /Exception at \$/],
  [
    'one array shared by every caller is a changed behavior',
    list(
      'const key = list.join(); if (!kept.has(key)) kept.set(key, [...new Set(list)]); return kept.get(key);',
      'const kept = new Map();\n',
    ),
    /returns the same object again/,
  ],
])
  test(name, limit, async (t) => {
    const files = { 'lib.mjs': list(scanning), 'app.mjs': driver };
    const result = await trial(t, files, 'lib.mjs::unique', edited, replayed);
    // Timing may stay open on a busy machine. The replay may not object.
    if (!reason) {
      assert.equal(result.level, 'replay');
      return assert.notEqual(result.status, 'rejected', result.reason);
    }
    assert.equal(result.status, 'rejected');
    assert.match(result.reason, reason);
  });
