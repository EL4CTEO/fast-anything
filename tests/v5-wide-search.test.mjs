import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { experiments, splitTrial, queueSplits, recombine } from '../dist/optimizer.js';
import { plan } from '../dist/planner.js';
import { missingReplay, symbolId } from '../dist/meta.js';
import { searchCoverage } from '../dist/engine/coverage.js';

const root = import.meta.dirname;
const entry = (i) => ({
  known: true,
  symbol: { file: 'lib/part' + i + '.ts', name: 'parse', line: 3 },
  share: (100 - i) / 2000,
  self: 100 - i,
  total: 100 - i,
  calls: 12,
  rewrites: [
    { id: 'lookup', title: 'Index values', strategy: 'algorithm', line: 4, reason: 'Repeated lookups' },
  ],
});
const profile = (n) => ({
  level: 'replay',
  hot: Array.from({ length: n }, (_, i) => entry(i)),
  notes: [],
  issues: [],
  ports: false,
});
const wide = { mode: 'native', deep: true, autonomous: true };
const build = (scan, o = wide) => experiments(scan, root, o, plan(scan, root, o));
const sites = ({ plan: p }) => [p.focus, ...(p.additional ?? []).map((h) => h.focus)].map(symbolId);

test('autonomous search can cover multiple groups of eight distinct replay targets', () => {
  const scan = profile(19);
  const before = structuredClone(scan);
  const queue = build(scan, { ...wide, limit: 3 });
  assert.deepEqual(
    queue.slice(0, 3).map((e) => sites(e).length),
    [8, 8, 3],
  );
  assert.deepEqual(
    queue.slice(0, 3).flatMap(sites),
    scan.hot.map((h) => symbolId(h.symbol)),
  );
  assert.equal(queue.length, 3 + 19);
  assert.deepEqual(scan, before);
  assert.deepEqual(
    build(scan, { ...wide, limit: 2 })
      .slice(0, 2)
      .flatMap(sites),
    scan.hot.slice(0, 16).map((h) => symbolId(h.symbol)),
  );
  const nine = build(profile(9));
  assert.deepEqual(
    nine.slice(0, 2).map((e) => sites(e).length),
    [8, 1],
  );
  assert.equal(nine[1].plan.focus.file, 'lib/part8.ts');
  assert.equal(nine.length, 10);
});

test('ordinary deep searches and explicit scopes stay bounded and stable', () => {
  const scan = profile(23);
  const original = build(scan, { mode: 'native', deep: true });
  assert.equal(original.length, 9);
  assert.deepEqual(
    sites(original[0]),
    scan.hot.slice(0, 8).map((h) => symbolId(h.symbol)),
  );
  const [a, b] = [scan.hot[16], scan.hot[3]].map((h) => symbolId(h.symbol));
  assert.deepEqual(build(scan, { ...wide, focus: a, also: [b] }).map(sites), [[a, b]]);
  assert.deepEqual(build(scan, { ...wide, focus: a }).map(sites), [[a]]);
  assert.equal(build(scan, { ...wide, bundle: true })[0].plan.additional.length, 2);
  assert.ok(build({ ...scan, level: 'workload' }).every((e) => !e.plan.additional?.length));
});

test('an automatic group skips ambiguous sources, unmeasured rows and colliding runtime mappings', () => {
  const scan = profile(14);
  const live = { file: 'dist/main.js', name: 'parse', line: 10 };
  scan.hot[0].runtime = live;
  scan.hot[1].runtime = { ...live, line: 22 };
  scan.hot.push({ ...scan.hot[2], symbol: { ...scan.hot[2].symbol, line: 70 } });
  Object.assign(scan.hot[4], { self: 0, share: 0, calls: 0 });
  scan.hot[5].symbol.file = 'tests/foo.spec.ts';
  const queue = build(scan);
  const first = sites(queue[0]);
  assert.equal(first.length, 8);
  assert.ok(!first.includes(symbolId(scan.hot[1].symbol)));
  for (const i of [2, 4, 5]) assert.ok(!queue.flatMap(sites).includes(symbolId(scan.hot[i].symbol)));
  assert.ok(queue.flatMap(sites).includes(symbolId(scan.hot[1].symbol)));
  for (const e of queue) {
    const liveIds = sites(e).map((id) => {
      const h = scan.hot.find((x) => symbolId(x.symbol) === id);
      return symbolId(h.runtime ?? h.symbol);
    });
    assert.equal(new Set(liveIds).size, liveIds.length);
  }
  assert.throws(
    () =>
      plan(scan, root, {
        mode: 'native',
        focus: symbolId(scan.hot[0].symbol),
        also: [symbolId(scan.hot[1].symbol)],
      }),
    /distinct runtime/i,
  );
});

test('a missing replay target leaves the other measured edits together for a fresh trial', () => {
  const scan = profile(8);
  scan.hot[3].runtime = { file: 'dist/main.js', name: 'parse3', line: 18 };
  const [group, ...singles] = build(scan);
  const reason =
    'no replayable calls were recorded for dist/main.js::parse3. Choose a function exercised by the workload.';
  assert.deepEqual(missingReplay(group.plan, reason), scan.hot[3].symbol);
  const missed = 'inconclusive replay. Cases missed every planted bug for dist/main.js::parse3';
  assert.deepEqual(missingReplay(group.plan, missed), scan.hot[3].symbol);
  assert.equal(missingReplay(group.plan, missed + '0'), undefined);
  const incomplete = 'inconclusive replay. Could not complete any planted error checks for ';
  const mixed = 'inconclusive replay. No planted errors caught for ';
  const counts = '. Survived 1, incomplete checks 2';
  for (const [prefix, suffix] of [
    [incomplete, ''],
    [mixed, counts],
  ]) {
    const detail = prefix + 'dist/main.js::parse3';
    assert.deepEqual(missingReplay(group.plan, detail + suffix), scan.hot[3].symbol);
    assert.equal(missingReplay(group.plan, detail + '0' + suffix), undefined);
    assert.equal(missingReplay(group.plan, detail + suffix + ' extra'), undefined);
  }
  assert.equal(missingReplay(group.plan, mixed + 'dist/main.js::parse3'), undefined);
  assert.equal(missingReplay(group.plan, 'inconclusive replay. Cases missed every planted bug'), undefined);
  assert.equal(
    missingReplay(group.plan, 'no replayable calls were recorded for x.js::parse. Check.'),
    undefined,
  );
  assert.equal(missingReplay(group.plan, 'an unrelated issue'), undefined);
  const orig = structuredClone(group);
  for (const i of [0, 3, 7]) {
    const missing = scan.hot[i].symbol;
    const reduced = splitTrial(group, singles, [group], missing);
    assert.deepEqual(reduced.map(sites), [sites(group).filter((id) => id !== symbolId(missing))]);
    assert.deepEqual(splitTrial(group, singles, [group, ...reduced], missing), []);
    assert.deepEqual(group, orig);
  }
  assert.deepEqual(
    splitTrial(group, singles, [group]).map((e) => sites(e).length),
    [4, 4],
  );
});

test('a failed batch cannot spend the trial allocated to another measured group', () => {
  for (const n of [9, 13, 17]) {
    const [first, ...queue] = build(profile(n));
    const pending = queue.slice(0, Math.ceil(n / 8) - 1);
    const splits = splitTrial(first, queue, [first]);
    queueSplits(queue, splits);
    assert.deepEqual(queue.slice(0, pending.length + 2), [...pending, ...splits]);
    assert.equal(new Set([first, ...pending].flatMap(sites)).size, n);
  }
});

test('coverage counts distinct tried sources and completed replay across retries, never the draft', () => {
  const [a, b] = build(profile(13)).map((t) => t.plan);
  b.additional[0].focus.file = b.focus.file;
  b.additional[0].focus.name = 'other';
  const trial = (plan) => ({
    ...plan,
    implementation: 'builtin',
    result: {
      level: 'replay',
      replay: {
        targets: sites({ plan }).map((source) => ({
          source,
          runtime: 'dist/main.js',
          counts: { recorded: 2 },
        })),
      },
    },
  });
  const second = trial(b);
  second.result.replay.targets[1].counts.recorded = 0;
  const retry = trial(a);
  retry.previous = [{ result: retry.result }];
  delete retry.result;
  const draft = { implementation: 'custom', focus: { file: 'draft.js', name: 'custom' } };
  assert.deepEqual(searchCoverage([a, b, a], [retry, second, draft]), {
    plannedFunctions: 13,
    plannedFiles: 12,
    triedFunctions: 13,
    triedFiles: 12,
    replayedFunctions: 12,
  });
  assert.deepEqual(searchCoverage([a, b], [trial(a), trial(a), draft]), {
    plannedFunctions: 13,
    plannedFiles: 12,
    triedFunctions: 8,
    triedFiles: 8,
    replayedFunctions: 8,
  });
  assert.equal(searchCoverage([{ focus: { file: 'main.ts', name: '[workload]' } }], []), undefined);
});

test('recombination cannot target the same emitted function twice', () => {
  const [, ...singles] = build(profile(5));
  const attempts = singles.slice(0, 3).map(({ plan, choice }, i) => ({
    ...plan,
    choice,
    id: 'a' + i,
    implementation: 'builtin',
    runtime: { file: 'dist/index.js', name: i === 2 ? 'other' : 'same', line: 1 },
    result: { status: 'keep', timing: { low: 2 } },
  }));
  assert.equal(recombine(attempts.slice(0, 2), singles), undefined);
  assert.equal(recombine(attempts, singles).plan.additional.length, 1);
});
