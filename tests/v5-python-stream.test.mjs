import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { catalogPython, transformPython } from '../dist/python/index.js';
import { forGoal } from '../dist/planner.js';

const root = mkdtempSync(join(tmpdir(), 'fa-stream-'));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const symbol = { file: 'lib.py', name: 'work', line: 1 };
async function offered(source) {
  writeFileSync(join(root, 'lib.py'), source);
  const scan = { hot: [{ symbol, sampled: true, known: true, self: 1, calls: 6 }] };
  await catalogPython(scan, root);
  return scan;
}
const run = (source, script) =>
  execFileSync(python, ['-I', '-S', '-X', 'utf8', '-'], {
    input: source + '\n' + script,
    encoding: 'utf8',
    timeout: 20000,
  });

const body = (line, before = '') =>
  `def work(n):\n    rows = [str(i) * 3 for i in range(n)]\n    parts = [len(r) for r in rows]\n${before}    return ${line}\n`;

check('a list that is read once by one call is no longer built', async () => {
  const lines = {
    'sum([p * 2 for p in parts])': 'sum(p * 2 for p in parts)',
    'sum([p * 2 for p in parts], 5)': 'sum((p * 2 for p in parts), 5)',
    'sum([p % 3 for p in parts if p > 3],)': 'sum((p % 3 for p in parts if p > 3),)',
    'sum([7 // (p - 6) for p in parts])': 'sum(7 // (p - 6) for p in parts)',
    'max([len(r) for r in rows])': 'max(len(r) for r in rows)',
    "min([r.strip('1') for r in rows])": "min(r.strip('1') for r in rows)",
    "any([r == '333' for r in rows])": "any(r == '333' for r in rows)",
    'all([p > 2 and p < 9 for p in parts])': 'all(p > 2 and p < 9 for p in parts)',
    'sum([i for i in range(n)])': 'sum(i for i in range(n))',
  };
  for (const [line, expected] of Object.entries(lines)) {
    const source = body(line);
    const scan = await offered(source);
    assert.equal(scan.hot[0].rewrites, undefined, 'only for the memory goal');
    assert.equal(forGoal(scan, 'speed'), scan);
    const [rule] = forGoal(scan, 'memory').hot[0].rewrites ?? [];
    assert.equal(rule?.id, 'python-stream', line);
    const edited = await transformPython(source, symbol, rule);
    assert.equal(edited, body(expected));
    const script =
      "for n in [0, 1, 5, 120, -3, 2.5, 'x']:\n    try:\n        print(repr(work(n)))\n    except Exception as e:\n        print(type(e).__name__, e)\n";
    assert.equal(run(edited, script), run(source, script), line);
  }
});

check('the list stays where building it first can be noticed', async () => {
  const refused = [
    // Stops early: a later value that fails would no longer be reached.
    body('any([7 // (p - 6) for p in parts])'),
    body("all([r.index('9') for r in rows])"),
    // Unknown values: the addition itself could run code or fail first.
    'def work(rows):\n    return sum([r * 2 for r in rows])\n',
    'def work(rows):\n    return max([r.price for r in rows])\n',
    body('sum([seen(p) for p in parts])'),
    body('sum([p * 0.5 for p in parts])'),
    body("sum([r for r in rows], '')"),
    body('sum([p for p in parts], n)'),
    body('max([p for p in parts], default=0)'),
    body('max([p if p else None for p in parts])'),
    // Somebody else can put other things in the list.
    body('sum([p for p in parts])', '    change(parts)\n'),
    body('sum([p for p in parts])', '    other = parts\n    other.append(None)\n'),
    body('sum([p for p in parts])', '    parts[0] = None\n'),
    body('sum([p for p in parts])', "    parts.append('a')\n"),
    body('sum([p for p in parts])', '    parts.extend(n)\n'),
    body('sum([p for p in parts])', '    parts, rows = n, n\n'),
    body(
      'sum([p for p in parts])',
      '    def inner():\n        nonlocal parts\n        parts = n\n    inner()\n',
    ),
    body('sum([p for p in parts])') + 'def sum(x):\n    return x\n',
    body('sum([(q := p) for p in parts])'),
  ];
  for (const source of refused) assert.equal((await offered(source)).hot[0].lean, undefined, source);
});

check('short-circuit consumers cannot skip errors or partially consume a generator', async () => {
  const cases = [
    [
      '    if n: limit = 2\n    return any([i == 0 or i > limit for i in range(2)])',
      'UnboundLocalError',
      'True',
    ],
    [
      '    if n: limit = 2\n    return all([i > 0 and i > limit for i in range(2)])',
      'UnboundLocalError',
      'False',
    ],
    ['    return any([x for x in (4 // (i - 1) for i in range(3))])', 'ZeroDivisionError', 'True'],
    [
      '    gen = (4 // (i - 1) for i in range(3))\n    return any([x for x in gen])',
      'ZeroDivisionError',
      'True',
    ],
    [
      '    gen = (i for i in range(3))\n    seen = any([x for x in gen])\n    return seen, sum(gen)',
      '(True, 0)',
      '(True, 2)',
    ],
    [
      '    gen = (i for i in range(3))\n    seen = all([x for x in gen])\n    return seen, sum(gen)',
      '(False, 0)',
      '(False, 3)',
    ],
  ];
  const probe = 'try: print(work(0))\nexcept Exception as e: print(type(e).__name__)';
  for (const [body, original, skipped] of cases) {
    const source = 'def work(n):\n' + body + '\n';
    const lazy = source.replace('([', '(').replace('])', ')');
    assert.equal(run(source, probe).trim(), original);
    assert.equal(run(lazy, probe).trim(), skipped);
    assert.equal((await offered(source)).hot[0].lean, undefined, source);
  }
  const source = 'def work(n):\n    limit = 2\n    return any([i > limit for i in range(n)])\n';
  const edited = await transformPython(source, symbol, { id: 'python-stream', line: 3 });
  assert.ok(edited);
  const calls = 'for n in (0, 1, 3, 10): print(work(n))';
  assert.equal(run(edited, calls), run(source, calls));
});
