import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runInNewContext } from 'node:vm';
import { createHash } from 'node:crypto';
import { report } from '../dist/report.js';

class Element {
  style = {};
  children = [];
  append(el) {
    this.children.push(el);
  }
  replaceChildren() {
    this.children = [];
  }
}
function checkChart(html) {
  const el = {
    stack: new Element(),
    samples: new Element(),
    up: new Element(),
    reset: new Element(),
    detail: new Element(),
  };
  const doc = { getElementById: (name) => el[name], createElement: () => new Element() };
  const [data, script] = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map((x) => x[1]);
  const digest = createHash('sha256').update(script).digest('base64');
  assert.ok(html.includes("script-src 'sha256-" + digest + "'"));
  el.samples.textContent = data;
  runInNewContext(script, { document: doc }, { timeout: 2000 });
  assert.ok(el.stack.children.length > 1);
  const first = el.stack.children[1].children[0];
  first.onclick();
  assert.equal(el.stack.children[0].children[0].textContent, first.textContent);
  el.up.onclick();
  assert.equal(el.stack.children[0].children[0].textContent, 'All samples');
  el.reset.onclick();
  assert.match(el.detail.textContent, /100\.0%/);
}
test('the offline report shows per-target checks and keeps the flame graph interactive', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'local-report '));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bad = '</script><img src=x onerror=alert(0)>';
  const focus = { name: 'rank', file: 'src/index.ts', line: 9 };
  const extra = {
    focus: { name: 'same', file: 'src/common.ts', line: 1 },
    runtime: { file: 'dist/common.js', name: 'same', line: 3 },
  };
  const counts = { recorded: 12, generated: 8, heldOut: 2, skipped: 0, caught: 2, mutants: 2 };
  const result = {
    status: 'keep',
    reason: 'OK',
    checks: ['typecheck', 'test'],
    writes: 0,
    timing: {
      before: 1,
      after: 0.5,
      speedup: 2,
      noise: 0.01,
      memoryRatio: 1,
      low: 1.9,
      high: 2.1,
      minGain: 0.03,
      samples: { base: [1], trial: [0.5], control: [1] },
    },
    replay: {
      ...counts,
      targets: [{ source: 'src/common.ts::same', runtime: 'dist/common.js::same', counts }],
    },
  };
  const input = {
    id: 's',
    root,
    created: '2026',
    scan: {
      level: 'replay',
      files: 2,
      symbols: 2,
      seconds: 1,
      command: bad,
      workload: 'test',
      hot: [{ symbol: focus, known: true, self: 0.3, total: 0.7, calls: 9, share: 0.3, pure: true }],
      quick: true,
      issues: [],
      flame: [
        [[bad, 'rank'], 1],
        [['lib'], 0.3],
      ],
    },
    attempts: [
      {
        id: 'a1',
        focus,
        additional: [extra],
        choice: { strategy: 'cache', reason: bad },
        result,
        previous: [{ result: { ...result, status: 'inconclusive', reason: bad } }],
      },
    ],
  };
  const file = report(input, root, 'a1');
  const doc = readFileSync(file, 'utf8');
  for (const text of [
    'Combined changes',
    'Where to look',
    'Quick scan',
    '30.0% self time',
    'src/common.ts::same',
    'dist/common.js::same',
    'Earlier check',
    'typecheck, test',
    '12 recorded calls',
  ])
    assert.ok(doc.includes(text), text);
  assert.ok(!doc.includes(bad));
  const exported = JSON.parse(readFileSync(join(root, 'report.json'), 'utf8'));
  assert.equal(exported.schema, 1);
  assert.equal(exported.opportunities[0].focus.name, 'rank');
  assert.equal(exported.quick, true);
  assert.match(readFileSync(join(root, 'PROOF.md'), 'utf8'), /src\/common.ts::same/);
  checkChart(doc);
});

test('a report follows actual fallback coverage and rechecks a supplied winner', (ctx) => {
  const root = mkdtempSync(join(tmpdir(), 'fallback-report '));
  ctx.after(() => rmSync(root, { recursive: true, force: true }));
  const trial = {
    id: 'a1',
    focus: { file: 'walk.js', name: 'walk', line: 1 },
    choice: { kind: 'local', strategy: 'algorithm', reason: 'Walk once' },
    result: {
      status: 'keep',
      reason: 'Faster',
      level: 'workload',
      fallback: 'No single call could be replayed.',
      replay: null,
      observed: { stdout: 'exact', files: 0, state: 0 },
      timing: {
        before: 2,
        after: 1,
        speedup: 2,
        low: 2,
        high: 2,
        noise: 0.005,
        minGain: 0.03,
        samples: { base: [2, 2, 2], control: [2, 2, 2], trial: [1, 1, 1] },
      },
    },
  };
  const session = {
    id: 'fallback',
    root,
    created: '2026',
    attempts: [trial],
    scan: {
      command: 'node demo',
      workload: 'adhoc',
      level: 'replay',
      seconds: 2,
      files: 1,
      symbols: 2,
      hot: [],
      issues: [],
      flame: [],
    },
  };
  const doc = readFileSync(report(session, root, 'a1'), 'utf8');
  assert.match(doc, /Verified gain/);
  for (const text of [doc, readFileSync(join(root, 'PROOF.md'), 'utf8')]) {
    assert.match(text, /No per-call replay or write trace/);
    assert.match(text, /No single call could be replayed/);
    assert.doesNotMatch(text, /Function replay and whole-workload verification/);
  }
  trial.result.observed.stdout = 'ignored';
  const stale = readFileSync(report(session, root, 'a1'), 'utf8');
  assert.doesNotMatch(stale, /Verified gain|Ready for review|saved per run/);
  assert.match(readFileSync(join(root, 'PROOF.md'), 'utf8'), /No verified winner/);
  assert.equal(JSON.parse(readFileSync(join(root, 'report.json'), 'utf8')).winner, undefined);
});

test('an inconclusive trial retains its evidence, ratio and threshold without claiming a win', (ctx) => {
  const root = mkdtempSync(join(tmpdir(), 'timing-report '));
  ctx.after(() => rmSync(root, { recursive: true, force: true }));
  const trial = {
    id: 'a1',
    focus: { file: 'src/normal.ts', name: 'parseStyle', line: 9 },
    choice: { strategy: 'algorithm', language: 'typescript', reason: 'Preserve nested delimiters' },
    result: {
      status: 'inconclusive',
      reason: 'gain did not clear noise and minimum gain',
      timing: {
        before: 0.388,
        after: 0.346,
        noise: 0.07362,
        minGain: 0.03,
        speedup: 1.12,
        low: 1.0627,
        high: 1.196,
        memoryRatio: 0.99,
        samples: { base: [0.39, 0.388, 0.38], control: [0.4, 0.4, 0.4], trial: [0.35, 0.346, 0.32] },
      },
      replay: { recorded: 22, heldOut: 4, generated: 8, skipped: 0, caught: 3, mutants: 3 },
      writes: 0,
      checks: ['test'],
      observed: { stdout: 'exact', files: 0, state: 0 },
    },
  };
  const session = {
    id: 'uncertain',
    created: '2026',
    root,
    attempts: [trial],
    scan: {
      command: 'node demo',
      workload: 'adhoc',
      level: 'replay',
      seconds: 0.41,
      files: 1,
      symbols: 2,
      hot: [],
      issues: [],
      flame: [],
    },
  };
  const content = readFileSync(report(session, root, 'a1'), 'utf8');
  for (const word of [
    '<h1>parseStyle</h1>',
    'Inconclusive',
    'Patch withheld',
    'no verified winner',
    '30 calls checked',
    '0.99× original',
    '1.063×',
    '&gt; 1.074×',
    'Control',
    '388.0 ms',
    '346.0 ms',
    'Custom command',
    'Standard output exact',
  ])
    assert.ok(content.includes(word), word);
  assert.doesNotMatch(
    content,
    /Verified gain|saved per run|Ready for review|No verified trial|href="#flames"/,
  );
  assert.equal(content.match(/<i title=/g)?.length, 9);
  assert.equal(
    content.match(/role="img" aria-label="(Original|Control|Candidate), 3 measurements/g)?.length,
    3,
  );
  const exported = JSON.parse(readFileSync(join(root, 'report.json'), 'utf8'));
  assert.equal(exported.winner, undefined);
  assert.equal(exported.featured, 'a1');
  const proof = readFileSync(join(root, 'PROOF.md'), 'utf8');
  assert.match(proof, /No verified winner/);
  assert.match(proof, /threshold 1\.074×/);
  session.attempts = [];
  const empty = readFileSync(report(session, root), 'utf8');
  assert.doesNotMatch(empty, /href="#trials"|href="#change"|<i title=|Patch withheld/);
});
