import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runInNewContext } from 'node:vm';
import { studio } from '../dist/studio.js';

const draft = {
  id: 'a1',
  focus: { file: 'main.rs', name: '[workload]', line: 1 },
  choice: { language: 'rust', kind: 'local', strategy: 'algorithm' },
  implementation: 'custom',
};

function render(t, attempts, tried) {
  const home = mkdtempSync(join(tmpdir(), 'fa-studio-counts-'));
  t.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 4 }));
  const session = {
    id: 's1',
    created: new Date().toISOString(),
    request: {},
    currentAttempt: draft.id,
    search: { goal: 'speed', elapsed: 2, budget: 90, tried, stop: 'needs-edit' },
    scan: { hot: [], level: 'workload', files: 1, seconds: 0.2 },
    attempts,
  };
  const page = studio({ home, root: home, list: () => ['s1'], load: () => session, dir: () => home });
  const html = readFileSync(page.path, 'utf8');
  const data = html.match(/<script type="application\/json" id="data">([\s\S]*?)<\/script>/)[1];
  const script = html.match(/<script>([\s\S]*?)<\/script>/)[1];
  // Exercise the generated offline script, including selection of a pinned draft.
  const text = [];
  const element = () => ({
    value: '',
    style: {},
    children: [],
    append(child) {
      this.children.push(child);
    },
    replaceChildren() {
      this.children = [];
    },
    setAttribute() {},
    get selectedOptions() {
      return this.children.filter((c) => c.value === this.value);
    },
    set textContent(value) {
      text.push(String(value));
    },
  });
  const nodes = new Map([['data', { textContent: data }]]);
  const document = {
    createElement: element,
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, element());
      return nodes.get(id);
    },
  };
  runInNewContext(script, { document }, { timeout: 3000 });
  return { item: JSON.parse(data).items[0], text: text.join('\n') };
}

test('Studio distinguishes a prepared copy from a search that ran no trials', (t) => {
  const { item, text } = render(t, [draft], 0);
  assert.equal(item.search.tried, 0);
  assert.match(text, /Trial results\n0\n/);
  assert.match(text, /1 unverified draft/);
  assert.match(text, /Search · speed · 0 trials/);
  assert.match(text, /This draft has no verification result/);
  assert.doesNotMatch(text, /Showing \d+ of|Trial comparison/);
});

test('Studio counts the full session separately from a later search and bounded history', (t) => {
  const trials = Array.from({ length: 90 }, (_, i) => ({
    ...draft,
    id: 'a' + (i + 2),
    result: { status: 'rejected', reason: 'Output differs.' },
  }));
  const { item, text } = render(t, [draft, ...trials], 1);
  assert.equal(item.trials.length, 81);
  assert.equal(item.trials.at(-1).id, draft.id);
  assert.match(text, /Trial results\n90\n/);
  assert.match(text, /Search · speed · 1 trial ·/);
  assert.match(text, /Showing 81 of 91 saved entries/);
  assert.match(text, /This draft has no verification result/);
});

test('Studio leaves the trial count unknown for older searches without a counter', (t) => {
  const { text } = render(t, [draft], undefined);
  assert.doesNotMatch(text, /Search · speed · (?:undefined|0) trials/);
});

test('Studio labels a saved resource reading outside the current goal as observed only', (t) => {
  const timing = {
    goal: 'memory',
    before: 2,
    after: 1,
    speedup: 2,
    low: 1.8,
    high: 2.2,
    noise: 0.02,
    resources: { memory: { unit: 'bytes', before: 160, after: 80, saving: 0.5 } },
  };
  const saved = { ...draft, result: { status: 'keep', reason: 'passed under the earlier goal', timing } };
  const { item, text } = render(t, [saved], 0);
  assert.equal(item.winner, undefined);
  assert.match(text, /Trial results\n1\n/);
  assert.match(text, /observed only/);
  assert.doesNotMatch(text, /\nverified\n/);
});
