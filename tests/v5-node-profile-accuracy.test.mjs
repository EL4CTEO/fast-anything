import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
import { pathToFileURL } from 'node:url';
import { transformSync } from 'esbuild';

const require = createRequire(new URL('../crates/fa-lang-node/rt/probe.cjs', import.meta.url));
const { relayout, encode } = require('./layout.cjs');
const wrap = require('./wrap.cjs');
const file = resolve('pipeline.ts');

test('blanking comments and literals preserves UTF-16 columns and newline positions', () => {
  const source = 'const x="😀";/*a\r\nb*/const z=/[ab]/; // end\r\nrun(x, z);';
  const expected = 'const x="  ";    \n   const z=/    /;        \nrun(x, z);';
  assert.equal(wrap.codeOnly(source), expected);
  assert.equal(wrap.codeOnly('let x="";run(x)'), 'let x="";run(x)');
  assert.equal(wrap.codeOnly('x="a\\'), 'x="  '); // a loader handed us an incomplete escape
});

test('a chained method and its callback get their own source line after tsx minifies whitespace', () => {
  const source = `export function pick(items: Record<string, number>) {
  return Object.entries(items)
    .filter(([key]) => key.startsWith('a'))
    .map(([, value]) => value)
    ?.join(',');
}`;
  const { code } = transformSync(source, {
    loader: 'ts',
    sourcefile: file,
    minifyWhitespace: true,
    sourcemap: 'inline',
    target: 'node22',
  });
  const laid = relayout(file, code, '', wrap);
  const rows = laid.text.split('\n');
  for (const [token, expected] of [
    ['entries(', 2],
    ['filter(', 3],
    ['map(', 4],
    ['join(', 5],
  ]) {
    const row = rows.findIndex((line) => line.includes(token));
    assert.ok(row >= 0, token);
    // V8 gives position ticks a line but no column. Both lookups must agree.
    assert.equal(laid.find(row + 1, rows[row].indexOf(token)), expected, token);
    assert.equal(laid.lines[row], expected, token);
  }
  const run = (text) => Function(text.replace('export ', '') + '\nreturn pick({a: 1, b: 2, aa: 3})')();
  assert.equal(run(laid.text), '1,3');
  assert.equal(run(laid.text), run(code));
});

test('a call after return keeps its column mapping but an ambiguous line cannot receive ticks', () => {
  const source = `export function pick(items: number[]) {
  return (
    getSlow(items)
  );
}`;
  const { code } = transformSync(source, {
    loader: 'ts',
    sourcefile: file,
    minifyWhitespace: true,
    sourcemap: 'inline',
    target: 'node22',
  });
  const laid = relayout(file, code, '', wrap);
  const rows = laid.text.split('\n');
  const row = rows.findIndex((line) => line.includes('return getSlow('));
  assert.ok(row >= 0);
  assert.equal(laid.find(row + 1, rows[row].indexOf('return')), 2);
  assert.equal(laid.find(row + 1, rows[row].indexOf('getSlow')), 3);
  assert.equal(laid.lines[row], 0);
  const pick = Function('getSlow', laid.text.replace('export ', '') + '\nreturn pick')((xs) => xs[0]);
  assert.equal(pick([42]), 42);
});

test('a mapping inside a literal, a decimal or the optional chain operator cannot split the token', () => {
  const body = 'const x=1.e3,y=.25,z="row.filter",re=/row.map/;return [x,y,z,re?.source];';
  const columns = [0, ...[...body.matchAll(/\.(?!source)|\?/g)].map((m) => m.index + 1)];
  const mappings = encode([columns.map((col, i) => [col, 0, i, 0])]);
  const map = JSON.stringify({ version: 3, sources: [file], names: [], mappings });
  const code =
    body + '\n//# sourceMappingURL=data:application/json;base64,' + Buffer.from(map).toString('base64');
  const laid = relayout(file, code, '', wrap);
  assert.ok(laid.text.startsWith(body));
  assert.deepEqual(Function(laid.text)(), Function(body)());
});

test('a closing parenthesis inside a regex or nested template cannot start a new statement', () => {
  for (const [body, word] of [
    ['if(ok)/(x)y/.test(s);', 'y'],
    ['if(ok)/(x)return/.test(s);', 'return'],
    ['const s=`a${`(x)y`}`;', 'y'],
    ['const s=`a${`(x)return`}`;', 'return'],
  ]) {
    const mappings = encode([
      [
        [0, 0, 0, 0],
        [body.indexOf(word), 0, 1, 0],
      ],
    ]);
    const map = JSON.stringify({ version: 3, sources: [file], names: [], mappings });
    const code =
      body + '\n//# sourceMappingURL=data:application/json;base64,' + Buffer.from(map).toString('base64');
    const laid = relayout(file, code, '', wrap);
    assert.ok(laid.text.startsWith(body), body);
  }
});

test('a recovered frame moves function time but cannot manufacture source-line ticks', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'fa-node-lines-'));
  t.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  const script = join(root, 'work.cjs');
  writeFileSync(
    script,
    `function leaf(x) {
  return x + 1;
}
function mid(x) {
  const y = x * x;
  return leaf(y);
}
function top(x) {
  const y = x + 1;
  return mid(y);
}
`,
  );
  const frame = (id, name, line, children, positions) => ({
    id,
    children,
    callFrame: {
      functionName: name,
      url: pathToFileURL(script).href,
      lineNumber: line - 1,
      columnNumber: 0,
    },
    positionTicks: positions.map(([line, ticks]) => ({ line, ticks })),
  });
  // Replay one V8 sample stream through the real probe. Separate ticks on the same line
  // and unequal intervals are both common on optimized code.
  const profile = {
    nodes: [
      frame(1, '(root)', 1, [2], []),
      frame(
        2,
        'top',
        8,
        [3],
        [
          [9, 1],
          [10, 1],
          [10, 1],
        ],
      ),
      frame(
        3,
        'mid',
        4,
        [4],
        [
          [5, 2],
          [6, 2],
        ],
      ),
      frame(4, 'leaf', 1, [], [[2, 2]]),
    ],
    samples: [3, 2, 2, 3, 4, 3, 3, 4, 2],
    timeDeltas: [0, 1000, 2000, 3000, 4000, 5000, 6000, 7000, 8000],
  };
  const spec = join(root, 'spec.json');
  writeFileSync(spec, JSON.stringify({ root, out_dir: root, interval_s: 0.001, io: false }));
  const replay = `
    require('node:inspector').Session = class {
      connect() {}
      disconnect() {}
      post(method, callback) {
        if (method === 'Profiler.stop') callback(null, {profile: ${JSON.stringify(profile)}});
      }
    };
    require(${JSON.stringify(require.resolve('./probe.cjs'))});
  `;
  const run = spawnSync(process.execPath, ['-e', replay], {
    cwd: root,
    encoding: 'utf8',
    env: { ...process.env, FAST_PROBE_SPEC: spec },
  });
  assert.equal(run.status, 0, run.stderr);
  const report = JSON.parse(readFileSync(join(root, `probe-${run.pid}.json`), 'utf8'));
  assert.deepEqual(report.notes, []);
  const fn = (name) => report.functions.find((f) => f.name === name);
  // 5 ms go from top to mid and 10 ms from mid to leaf. Only 8 ms in mid and
  // 13 ms in leaf have actual line evidence. The worker adds calls separately.
  assert.deepEqual(
    ['top', 'mid', 'leaf'].map((name) => fn(name).self_s),
    [0.001, 0.013, 0.023],
  );
  assert.deepEqual(
    ['top', 'mid', 'leaf'].map((name) => fn(name).total_s),
    [0.037, 0.036, 0.023],
  );
  assert.deepEqual(fn('top').lines, [[9, 0.001]]);
  assert.deepEqual(fn('mid').lines, [[5, 0.008]]);
  assert.deepEqual(fn('leaf').lines, [[2, 0.013]]);
});
