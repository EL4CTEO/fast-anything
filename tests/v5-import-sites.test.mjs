import { test } from 'node:test';
import assert from 'node:assert/strict';
import { linkSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { shortAnswer } from '../dist/compact.js';
import { diagnosis } from '../dist/diagnosis.js';
import { visibleScan } from '../dist/engine/state.js';
import { guide } from '../dist/guidance.js';

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-imports-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const base = join(dir, 'base');
  mkdirSync(base);
  return base;
}

const frame = (file, overrides = {}) => ({
  symbol: { file, line: 1, name: '<module>' },
  sampled: true,
  known: false,
  self: 0,
  share: 0,
  total: 0.3,
  charged: 0.3,
  lines: [[1, 0.03]],
  ...overrides,
});
const profile = (hot) => ({
  level: 'replay',
  command: 'python bench.py',
  seconds: 1,
  profileSeconds: 10,
  interval: 0.01,
  issues: [],
  notes: [],
  hot,
});

test('diagnosis reveals buried module lines separately from callable targets and edits', (t) => {
  const base = fixture(t);
  writeFileSync(join(base, 'optional.py'), 'from heavy.utils import (\n    helper,\n)\n');
  writeFileSync(join(base, 'parent.py'), 'import optional\n');
  const rows = Array.from({ length: 20 }, (_, i) => frame('other' + i + '.py', { lines: [] }));
  rows.push(frame('parent.py', { total: 1, charged: 0.01, lines: [[1, 0.1]] }), frame('optional.py'));
  const saved = profile(rows);
  const view = (root) => guide({ action: 'scan', session: 's1', scan: visibleScan(saved, root) });
  const before = diagnosis(view(), 60);
  const after = diagnosis(view(base), 60);
  const sites = [{ file: 'optional.py', line: 1, module: 'heavy.utils', inclusiveShare: 0.03 }];
  assert.deepEqual(after.importSites, sites);
  assert.deepEqual(shortAnswer(view(base)).scan.importSites, sites);
  assert.deepEqual(after.hot, before.hot);
  assert.deepEqual(after.actions, before.actions);
  assert.equal(saved.importSites, undefined);
  assert.equal(before.importSites, undefined);
});

test('a site needs a measured Python module, enough samples and consistent output', (t) => {
  const base = fixture(t);
  writeFileSync(join(base, 'app.py'), 'import engine\n');
  writeFileSync(join(base, 'app.js'), 'import engine\n');
  const row = frame('app.py');
  for (const data of [
    { level: 'workload' },
    { level: 'profile' },
    { profileSeconds: undefined },
    { interval: 0 },
    { interval: undefined },
    { interval: 0.04 },
    { stdoutChecks: { profile: false } },
    { hot: [frame('app.js')] },
    ...[
      { sampled: false },
      { charged: undefined },
      { lines: [] },
      { lines: [[2, 0.03]] },
      { lines: [[1, 0.009]] },
      { lines: [[1, 0.6]] },
      { lines: [[0, 0.03]] },
      { symbol: { file: 'app.py', line: 1, name: 'work' } },
    ].map((extra) => ({ hot: [{ ...row, ...extra }] })),
  ]) {
    assert.equal(visibleScan({ ...profile([row]), ...data }, base).importSites, undefined);
  }
});

test('skip protected paths, non-imports and unsafe source text', (t) => {
  const base = fixture(t);
  const hot = [];
  for (const name of ['bench.py', 'test_main.py', 'conftest.py', '../outside.py']) {
    writeFileSync(join(base, name), 'import secret');
    hot.push(frame(name));
  }
  hot.push(frame(join(base, '../outside.py')));
  for (const line of [
    '# import x',
    'print("import x")',
    'import x; act()',
    'from lib import x; act()',
    'import x\0',
  ]) {
    const file = 'f' + hot.length + '.py';
    writeFileSync(join(base, file), line);
    hot.push(frame(file));
  }
  assert.equal(visibleScan(profile(hot), base).importSites, undefined);
});

test('ignore a hard link to an external module', (t) => {
  const base = fixture(t);
  const outside = join(base, '../outside.py');
  writeFileSync(outside, 'import secret');
  try {
    linkSync(outside, join(base, 'linked.py'));
  } catch (error) {
    if (['EPERM', 'EACCES', 'ENOTSUP'].includes(error.code)) return t.skip('Hard links unavailable');
    throw error;
  }
  assert.equal(visibleScan(profile([frame('linked.py')]), base).importSites, undefined);
});

test('only three distinct modules survive, excluding aliases, comments and repeated samples', (t) => {
  const base = fixture(t);
  writeFileSync(
    join(base, 'src.py'),
    'import net as alias # private\nimport net\nimport os\nimport io\nimport sys\n',
  );
  const hot = [
    frame('src.py', {
      charged: 1,
      total: 1,
      lines: [
        [1, 0.03],
        [2, 0.025],
        [3, 0.02],
        [4, 0.015],
        [5, 0.01],
      ],
    }),
  ];
  const sites = visibleScan(profile(hot), base).importSites;
  assert.deepEqual(
    sites.map((s) => s.module),
    ['net', 'os', 'io'],
  );
  assert.doesNotMatch(JSON.stringify(sites), /private|alias/);
});
