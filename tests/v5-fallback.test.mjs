import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

const temp = mkdtempSync(join(tmpdir(), 'FA fallback è-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
const { Engine } = await import('../dist/engine.js');
const { render } = await import('../dist/ui.js');
const { guide } = await import('../dist/guidance.js');
const { plain } = await import('../dist/terminal.js');

const project = (files) => {
  const root = mkdtempSync(join(temp, 'p-'));
  writeFileSync(join(root, 'package.json'), '{"name":"p","type":"module","private":true}');
  for (const [name, text] of Object.entries(files)) writeFileSync(join(root, name), text);
  return new Engine(root);
};

test('a function that takes a callback is judged on the whole command', { timeout: 300000 }, async () => {
  const engine = project({
    'walk.js': `export function walk(tokens, visit) {
  let values = [];
  for (const token of tokens) {
    values = values.concat(visit(token));
  }
  return values;
}
`,
    'bench.js': `import { walk } from './walk.js';
const tokens = Array.from({ length: 24000 }, (_, i) => i);
let sum = 0;
for (const value of walk(tokens, (x) => [x, x * 2])) sum += value;
console.log(sum);
`,
  });
  const scanned = await engine.execute('scan', { argv: ['node', 'bench.js'] });
  const view = await engine.execute('go', {
    session: scanned.session,
    focus: 'walk.js::walk',
    mode: 'native',
    limit: 1,
  });
  const result = view.attempts[0].result;
  assert.equal(result.status, 'keep', result.reason);
  assert.equal(result.level, 'workload');
  assert.match(result.fallback, /^No call of walk\.js::walk could be replayed/);
  assert.ok(result.timing.speedup > 2, String(result.timing.speedup));
  assert.match(plain(render(guide(view), true)), /the\s+entire\s+command\s+was\s+compared/);
});

test(
  'a command that fails while its calls are counted keeps its profile',
  { timeout: 200000 },
  async () => {
    const engine = project({
      'app.js': `export function work(n) {
  let s = 0;
  for (let i = 0; i < n; i++) s = (s * 31 + i) % 1000003;
  return s; // SAME TEXT
}
`,
      'bench.js': `import { work } from './app.js';
if (!String(work).includes('SAME TEXT')) process.exit(3);
let s = 0;
// Give the sampled function enough work to dominate a cold V8 startup on Windows.
for (let i = 0; i < 120; i++) s += work(2_000_000 + i);
console.log(s);
`,
    });
    const { scan } = await engine.execute('scan', { argv: ['node', 'bench.js'] });
    assert.equal(scan.hot[0].symbol.name, 'work');
    assert.ok(scan.hot[0].share > 0.4, 'work share ' + scan.hot[0].share);
    assert.equal(scan.stdoutChecks?.profile, true);
    assert.equal(scan.hot[0].calls, null);
    assert.equal(scan.hot[0].distinct, null);
    assert.ok(
      scan.notes.some((note) => note.startsWith('Calls were not counted')),
      scan.notes.join('\n'),
    );
  },
);

test('a search opens no empty copy for a port nobody asked for', { timeout: 200000 }, async () => {
  const engine = project({
    'mem.py': `def report(n):
    rows = [str(i) * 3 for i in range(n)]
    longest = 0
    for row in rows:
        longest = max(longest, len(row))
    return longest


for _ in range(4):
    print(report(400000))
`,
  });
  const view = await engine.execute('optimize', { argv: ['python', 'mem.py'], budget: 90 });
  assert.ok(view.attempts.length >= 1);
  assert.deepEqual(
    view.attempts.filter((a) => a.choice.kind === 'port' && !a.result),
    [],
  );
});
