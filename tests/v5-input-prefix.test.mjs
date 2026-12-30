import assert from 'node:assert/strict';
import test from 'node:test';
import { diagnosis } from '../dist/diagnosis.js';
import { guide } from '../dist/guidance.js';
import { visibleScan } from '../dist/engine/state.js';
import { cacheable, focusContext, opportunity } from '../dist/insights.js';

const row = {
  symbol: { file: 'src/paths.js', name: 'directory', line: 9 },
  known: true,
  pure: true,
  sampled: true,
  calls: 900_000,
  distinct: null,
  self: 0.21,
  total: 0.21,
  share: 0.21,
  inputPrefix: { calls: 120_000, distinct: 5_120 },
};
const profile = {
  seconds: 1,
  level: 'replay',
  issues: [],
  notes: [],
  hot: [row],
  stdoutChecks: { baseline: true, census: true },
  links: {
    'src/paths.js::directory': {
      callers: [{ symbol: { file: 'src/results.js', name: 'describeItem', line: 23 }, seconds: 0.19 }],
      sites: [],
      callees: [],
      effects: [],
      io: [],
      patterns: [],
    },
  },
};

test('a bounded census gives an agent a measured caller without promising a cache hit', () => {
  const scan = visibleScan(profile);
  const measured = diagnosis({ session: 's1', scan }, 45);
  const hot = measured.hot[0];
  assert.equal(hot.calls, 900_000);
  assert.match(hot.evidence, /5,120 distinct inputs in first 120,000 calls/);
  assert.match(hot.experiment, /src\/results.js::describeItem/);
  assert.match(hot.experiment, /later/);
  assert.equal(cacheable(profile, row), false);
  assert.ok(!measured.actions.some((a) => a.tool === 'fast_optimize'));
  assert.deepEqual(scan.hot[0].inputPrefix, row.inputPrefix);
  const focus = focusContext(profile, 'directory');
  assert.equal(focus.measured.distinct, null);
  assert.ok(focus.constraints.some((x) => x.includes('only the first calls')));
});

test('partial counts cannot change automatic optimization eligibility or imply a whole-run estimate', () => {
  for (const [scan, h] of [
    [{ ...profile, quick: true }, row],
    [{ ...profile, stdoutChecks: { census: false } }, row],
    [profile, { ...row, distinct: 40_000 }],
    ...[
      undefined,
      { calls: 900_000, distinct: 1 },
      { calls: 12, distinct: 5 },
      { calls: 123, distinct: 0 },
      { calls: 100, distinct: 101 },
      { calls: 100.4, distinct: 5 },
      { calls: 200, distinct: NaN },
    ].map((inputPrefix) => [profile, { ...row, inputPrefix }]),
  ]) {
    const o = opportunity(scan, h);
    assert.doesNotMatch(o.evidence, /in first/);
    assert.doesNotMatch(o.suggestion, /Inputs repeat early/);
    assert.equal(cacheable(scan, h), cacheable(scan, { ...h, inputPrefix: undefined }));
  }
  const unique = opportunity(profile, { ...row, inputPrefix: { calls: 120_000, distinct: 119_000 } });
  assert.match(unique.evidence, /119,000 distinct inputs in first 120,000 calls/);
  assert.doesNotMatch(unique.suggestion, /Inputs repeat early/);
});

test('two helpers beyond the top three identify one caller file without exposing arguments', () => {
  const stats = profile.links['src/paths.js::directory'];
  const helpers = ['label', 'basename', 'dirname'].map((name, i) => ({
    ...row,
    symbol: { ...row.symbol, name },
    share: 0.04 - 0.005 * i,
    inputPrefix: { ...row.inputPrefix, secret: 'private value' },
  }));
  const large = ['sort', 'read', 'format'].map((name) => ({
    ...row,
    symbol: { ...row.symbol, name },
    share: 0.22,
    inputPrefix: undefined,
  }));
  const links = Object.fromEntries(
    helpers.map(({ symbol }, i) => [
      'src/paths.js::' + symbol.name,
      {
        ...stats,
        callers: [{ seconds: 0.03, symbol: { file: 'src/items.js', name: 'get' + i, line: 42 + i } }],
      },
    ]),
  );
  const scan = visibleScan({ ...profile, hot: [...large, ...helpers, helpers[0]], links });
  const d = diagnosis({ session: 's2', scan }, 50);
  assert.equal(d.hot.length, 3);
  assert.ok(d.hot.every((h) => !h.evidence.includes('in first')));
  assert.equal(d.repeatedInputs.file, 'src/items.js');
  assert.deepEqual(
    d.repeatedInputs.sites.map((s) => s.callee),
    ['label', 'basename'],
  );
  assert.deepEqual(d.repeatedInputs.sites[0], {
    caller: 'get0',
    line: 42,
    callee: 'label',
    selfShare: 0.04,
    firstCalls: 120000,
    estimatedDistinct: 5120,
  });
  assert.match(d.summary, /later inputs, state and memory/);
  assert.doesNotMatch(JSON.stringify(d), /private value/);
  assert.deepEqual(
    d.actions.map((a) => a.tool),
    ['fast_verify'],
  );
  assert.equal(
    diagnosis({ session: 's2', scan, execution: { test: ['node', 'src/items.js'] } }, 50).repeatedInputs,
    undefined,
  );
});

test('caller hints require measured, unblocked work and are recalculated from source evidence', () => {
  const facts = profile.links['src/paths.js::directory'];
  const link = (change) => ({ links: { 'src/paths.js::directory': { ...facts, ...change } } });
  const data = visibleScan(profile);
  assert.ok(data.repeatedInputs);
  for (const change of [
    { links: undefined },
    { quick: true },
    { callReplay: { target: row.symbol } },
    { profileArgv: ['node', 'src/results.js'] },
    { stdoutChecks: { profile: false } },
    { hot: [{ ...row, share: 0.011 }] },
    { hot: [{ ...row, sampled: false }] },
    { hot: [{ ...row, inputPrefix: { calls: 4000, distinct: 3999 } }] },
    { issues: [{ kind: 'repeated-call', blockers: ['mutable'], targets: [row.symbol] }] },
    link({ effects: ['reads-global'] }),
    link({ io: [{ count: 3, seconds: 0.01, kind: 'file' }] }),
    link({ callers: [{ ...facts.callers[0], seconds: 0 }] }),
    link({ callers: [{ symbol: row.symbol, seconds: 0.1 }] }),
  ]) {
    assert.equal(
      visibleScan({ ...profile, repeatedInputs: data.repeatedInputs, ...change }).repeatedInputs,
      undefined,
    );
  }
});

test('call counts survive effects, but neither a prefix nor full counts justify removing calls', () => {
  const key = 'src/paths.js::directory';
  const base = profile.links[key];
  const blocked = { kind: 'repeated-call', blockers: ['mutable'], targets: [row.symbol] };
  for (const [details, hot = {}, issues = []] of [
    ...['nondeterministic', 'reads-global', 'writes-global', 'reads-instance', 'mutates-input'].map(
      (kind) => [{ effects: [kind] }],
    ),
    ...['file-read', 'file-write', 'http', 'sql'].map((kind) => [
      { io: [{ kind, count: 40, seconds: 0.1, line: 9 }] },
    ]),
    [{}, { pure: false }],
    [{}, {}, [blocked]],
    [{}, { waits: [{ command: 'helper', seconds: 0.1, count: 30 }] }],
  ]) {
    for (const distinct of [null, 1]) {
      const h = { ...row, ...hot, distinct, lines: [[9, 0.2]] };
      const data = { ...profile, hot: [h], issues, links: { [key]: { ...base, ...details } } };
      const scan = visibleScan(data);
      const result = diagnosis({ session: 'fixed', scan }, 60);
      const lead = result.hot[0];
      assert.equal(cacheable(data, h), false);
      assert.equal(result.repeatedInputs, undefined);
      assert.equal(lead.calls, h.calls);
      assert.match(lead.evidence, distinct ? /distinct argument/ : /distinct inputs in first/);
      assert.match(lead.experiment, /describeItem/);
      assert.match(lead.check, /number and order/);
      assert.doesNotMatch(
        lead.experiment,
        /computing once|avoid repeated|less often|reuse|memo|cache|skip/i,
      );
    }
  }
  assert.equal(cacheable(profile, { ...row, distinct: 1 }), true);
  assert.match(opportunity(profile, row).suggestion, /computing once/);
});

test('a measured edge and loop remain visible when a stateful caller cannot skip invocations', () => {
  const key = 'src/paths.js::directory';
  const h = { ...row, total: 0.8, lines: [[17, 0.65]] };
  const child = { file: 'draw.js', name: 'draw', line: 3 };
  const facts = {
    ...profile.links[key],
    effects: ['nondeterministic'],
    sites: [{ line: 17, name: 'draw', target: 'draw.js::draw', loopDepth: 2 }],
    callees: [{ seconds: 0.5, symbol: child }],
  };
  const data = { ...profile, hot: [h], links: { [key]: facts } };
  const o = opportunity(data, h);
  assert.equal(o.operation.calleeShare, 0.5);
  assert.equal(o.operation.site.line, 17);
  assert.equal(o.operation.experiment, o.suggestion);
  assert.doesNotMatch(o.suggestion, /skip|avoid repeated|computing once|less often/i);
  assert.match(o.operation.validation, /order/);

  // An unrelated local rewrite does not make the nested draw() calls disposable.
  const rewrite = {
    id: 'loop-assign',
    strategy: 'memory',
    line: 12,
    title: 'Reuse a local buffer',
    reason: 'Write into the local buffer in one pass.',
  };
  const withRewrite = { ...h, rewrites: [rewrite] };
  const scan = visibleScan({ ...data, hot: [withRewrite] });
  const lead = diagnosis({ session: 'fixed', scan }, 120).hot[0];
  assert.equal(lead.experiment, rewrite.reason);
  assert.match(lead.check, /number and order/);
  assert.equal(scan.opportunities[0].operation.site.line, 17);
});

test('scan and diagnosis keep the measured effect guard after dropping private graph details', () => {
  const key = 'src/paths.js::directory';
  const only = { line: 17, name: 'self.read_doc', loopDepth: 1 };
  const facts = { ...profile.links[key], effects: ['reads-instance'], sites: [only] };
  const source = { ...row, lines: [[17, 0.18]] };
  const data = { ...profile, hot: [source], links: { [key]: facts } };
  const scan = visibleScan(data);
  assert.equal(scan.links, undefined);
  const view = guide({ action: 'scan', session: 'fixed', scan });
  assert.doesNotMatch(view.summary, /computing once|avoid repeated|less often|reuse|memo|cache|skip/i);
  assert.match(view.summary, /self\.read_doc/);
  const result = diagnosis(view, 60);
  assert.match(result.hot[0].experiment, /self\.read_doc/);
  assert.match(result.hot[0].check, /number and order/);
  assert.ok(!result.summary.includes(result.hot[0].experiment));
  assert.doesNotMatch(result.summary, /computing once|avoid repeated|less often/i);

  const second = { ...only, name: 'normalize' };
  const mixed = visibleScan({ ...data, links: { [key]: { ...facts, sites: [only, second] } } });
  const lead = diagnosis(guide({ action: 'scan', session: 'fixed', scan: mixed }), 60).hot[0];
  assert.match(lead.experiment, /separately/);
  assert.doesNotMatch(lead.experiment, /skip|avoid|less often/i);
});

test('diagnosis never removes a unique warning or a merely similar suggestion', () => {
  const scan = visibleScan(profile);
  const view = guide({ action: 'scan', session: 'fixed', scan });
  const summary = 'Only partial capture. Do not edit the entry point.';
  delete scan.repeatedInputs;
  assert.equal(diagnosis({ ...view, summary }, 50).summary, summary);
});
