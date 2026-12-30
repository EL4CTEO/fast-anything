import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { compareScans, compareSessions, pickSessions } from '../dist/compare.js';
import { folded, speedscope, writeProfile } from '../dist/profile.js';
import { Engine } from '../dist/engine.js';
import { compact } from '../dist/compact.js';
import { guide } from '../dist/guidance.js';
import { render } from '../dist/ui.js';

const cli = resolve('dist/cli.js');
const temp = mkdtempSync(join(tmpdir(), 'FA compare-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));

// A saved session with only the fields compare reads. times maps a function name to self seconds.
function saved(id, seconds, times, extra = {}) {
  const { scan, ...rest } = extra;
  return {
    id,
    created: '2026-12-' + id.slice(-2) + 'T10:00:00.000Z',
    engine: '5.0.0',
    request: { argv: ['node', 'bench.mjs'] },
    ...rest,
    scan: {
      command: 'node bench.mjs',
      workload: 'adhoc',
      level: 'replay',
      quick: false,
      seconds,
      flame: [],
      hot: Object.entries(times).map(([name, self]) => ({
        symbol: { file: 'a.js', name, line: 1 },
        self,
        total: self,
        known: true,
      })),
      ...scan,
    },
  };
}
// The same session with the stacks a real scan saves: single samples of one millisecond. Compare
// reads the size of one sample from them. times are seconds, so 3 means 3000 samples.
const sampled = (id, seconds, times, extra = {}) =>
  saved(id, seconds, times, {
    ...extra,
    scan: { flame: Array.from({ length: 12 }, () => [['(tick)'], 0.001]), ...extra.scan },
  });
// The newest session comes first, as in Vault.list().
function store(...sessions) {
  return {
    list: () => sessions.map((s) => s.id),
    load(id) {
      const found = sessions.find((s) => s.id === id);
      if (!found)
        throw Object.assign(new Error('ENOENT: no such file, open session.json'), { code: 'ENOENT' });
      return found;
    },
  };
}
const row = (c, name) => c.functions.find((f) => f.id === 'a.js::' + name);

test('functions are matched by ID and classified with both thresholds', () => {
  const before = sampled('day-01', 10, {
    slow: 3,
    fast: 2,
    old: 0.5,
    steady: 4,
    small: 0.05,
    caller: 0,
  });
  const after = sampled('day-02', 12, {
    slow: 4,
    fast: 1,
    fresh: 0.5,
    steady: 4.15,
    small: 0.1,
    caller: 0,
  });
  const c = compareScans(before, after);
  assert.deepEqual(c.before, { session: 'day-01', when: before.created, seconds: 10 });
  assert.deepEqual(c.after, { session: 'day-02', when: after.created, seconds: 12 });
  assert.deepEqual(c.command, ['node', 'bench.mjs']);
  // One clean run each is below the floor for stating a change of the total (see v5-compare-evidence).
  assert.deepEqual(c.total, { ratio: 1.2, delta: 2, verdict: 'unclear' });
  assert.equal(c.profiled.before, 9.55);
  assert.equal(c.profiled.after, 9.75);
  assert.equal(c.comparable, true);
  // Moved functions first, largest change first. Equal changes keep a stable order by ID.
  assert.deepEqual(
    c.functions.map((f) => [f.id.slice(6), f.change, f.delta]),
    [
      ['fast', 'faster', -1],
      ['slow', 'slower', 1],
      ['fresh', 'new', 0.5],
      ['old', 'gone', -0.5],
      // 0.15 s clears 1% of the run (0.12 s) but not 5% of the function (0.2075 s).
      ['steady', 'same', 0.15],
      // The function doubled, yet 0.05 s is under 1% of the run.
      ['small', 'same', 0.05],
    ],
  );
  const fresh = row(c, 'fresh');
  assert.deepEqual([fresh.before, fresh.after, fresh.delta, fresh.change], [0, 0.5, 0.5, 'new']);
  // Nothing of it was there to grow with the run, so all of it lies beyond.
  assert.equal(fresh.beyond, 0.5);
  // The run grew 2.1%. The function reads 4.15 s where growing with it would give about 4.08 s.
  assert.ok(Math.abs(row(c, 'steady').beyond - 0.0662) < 1e-3);
  assert.deepEqual([row(c, 'old').before, row(c, 'old').after, row(c, 'old').change], [0.5, 0, 'gone']);
  assert.equal(row(c, 'caller'), undefined);
  assert.equal(c.focus, 'a.js::slow');
  assert.equal(c.workload, undefined);
  assert.deepEqual(c.notes, [
    '2 functions moved less than this comparison can tell apart.',
    'The total moved +20.0%. That is not called faster or slower: the machine alone can move one clean run that much, and the named functions do not account for it.',
    'One scan each is not a proof. Use guard for a verified comparison.',
  ]);
});

test('seconds alone do not make a function slower or faster', () => {
  const before = sampled('day-01', 10, { a: 3, b: 2, c: 1 });
  // Every function takes 30% longer: a busier machine, not a code change.
  const busy = sampled('day-02', 13, { a: 3.9, b: 2.6, c: 1.3 });
  const c = compareScans(before, busy);
  assert.deepEqual(
    c.functions.map((f) => [f.id.slice(6), f.change]),
    [
      ['a', 'same'],
      ['b', 'same'],
      ['c', 'same'],
    ],
  );
  assert.equal(c.focus, undefined);
  assert.ok(
    c.notes.some((note) =>
      /but no function moved by more than its samples allow\. That is not called faster or slower/.test(
        note,
      ),
    ),
  );
  // One function that grew more than the run did is called slower.
  const real = compareScans(before, sampled('day-02', 12, { a: 5, b: 2, c: 1 }));
  assert.deepEqual(
    real.functions.map((f) => [f.id.slice(6), f.change]),
    [
      ['a', 'slower'],
      ['b', 'same'],
      ['c', 'same'],
    ],
  );
  assert.equal(real.focus, 'a.js::a');
  assert.ok(!real.notes.some((note) => /but no function moved/.test(note)));
  // A function that is the whole run cannot grow beyond it. The total shows that change.
  const solo = compareScans(sampled('day-01', 5, { work: 5 }), sampled('day-02', 10, { work: 10 }));
  assert.equal(row(solo, 'work').change, 'same');
  assert.equal(row(solo, 'work').beyond, 0);
  // Seconds up by less than the run's growth is not a move against the others either.
  const crowded = compareScans(
    sampled('day-01', 10, { a: 4, b: 4 }),
    sampled('day-02', 14, { a: 4.6, b: 9 }),
  );
  assert.deepEqual(
    crowded.functions.map((f) => [f.id.slice(6), f.change]),
    [
      ['b', 'slower'],
      ['a', 'same'],
    ],
  );
  // The clean runs and the profiled runs of unchanged code can disagree. Say so.
  const disturbed = compareScans(sampled('day-01', 1, { a: 3 }), sampled('day-02', 1.9, { a: 3.03 }));
  assert.ok(
    disturbed.notes.some((note) =>
      /clean runs differ by \+90\.0% but the profiled runs by \+1\.0%/.test(note),
    ),
  );
});

test('a total that moved with no function named says how to see more, once, and only for single scans', () => {
  const hint =
    /To see more, scan each side two more times and add the scans up: compare BEFORE1,BEFORE2,BEFORE3 AFTER1,AFTER2,AFTER3\./;
  const before = sampled('day-01', 10, { a: 3, b: 2, c: 1 });
  const busy = sampled('day-02', 13, { a: 3.9, b: 2.6, c: 1.3 });
  const one = compareScans(before, busy);
  assert.equal(one.notes.filter((note) => hint.test(note)).length, 1);
  assert.match(
    one.notes.find((note) => hint.test(note)),
    /^The total moved \+30\.0% but no function moved/,
  );
  // Scans already added up: the advice would be a repeat.
  const many = compareScans(
    [before, sampled('day-03', 10, { a: 3, b: 2, c: 1 })],
    [busy, sampled('day-04', 13, { a: 3.9, b: 2.6, c: 1.3 })],
  );
  assert.ok(!many.notes.some((note) => hint.test(note)));
  // A function named: more scans do not decide whether it accounts for the total.
  const named = compareScans(before, sampled('day-02', 13, { a: 5, b: 2, c: 1 }));
  assert.ok(!named.notes.some((note) => hint.test(note)));
  // A total that did not move by 5%: nothing to see.
  assert.ok(
    !compareScans(before, sampled('day-02', 10.2, { a: 3, b: 2, c: 1 })).notes.some((note) =>
      hint.test(note),
    ),
  );
  // No function times at all: the advice about samples does not apply.
  const bare = (id, clean) => saved(id, clean, {}, { scan: { level: 'workload' } });
  assert.ok(!compareScans(bare('day-01', 1), bare('day-02', 3)).notes.some((note) => hint.test(note)));
});

test('at most 15 functions are returned and repeated IDs add up', () => {
  const many = (scale) =>
    Object.fromEntries(Array.from({ length: 20 }, (_, i) => ['f' + i, (i + 1) * scale]));
  const c = compareScans(sampled('day-01', 100, many(1)), sampled('day-02', 300, many(3)));
  assert.equal(c.functions.length, 15);
  assert.equal(c.functions[0].id, 'a.js::f19');
  assert.ok(c.functions.every((f, i, all) => !i || Math.abs(all[i - 1].delta) >= Math.abs(f.delta)));
  const twice = sampled('day-02', 10, { work: 1, other: 9 });
  twice.scan.hot.push({ ...twice.scan.hot[0], self: 2 });
  const merged = compareScans(sampled('day-01', 10, { work: 1, other: 9 }), twice);
  const work = row(merged, 'work');
  assert.deepEqual([work.before, work.after, work.delta, work.change], [1, 3, 2, 'slower']);
  // context needs exactly one function for an ID, so no focus is offered here.
  assert.equal(merged.focus, undefined);
});

test('notes flag modes, engine versions, missing function times and totals inside one run', () => {
  const before = sampled('day-01', 10, { work: 5 });
  const quick = compareScans(before, sampled('day-02', 10.2, { work: 5 }, { scan: { quick: true } }));
  assert.equal(quick.comparable, false);
  assert.match(quick.notes.join('\n'), /different modes \(full replay and quick replay\)/);
  // A total 2% apart is not stated, and no longer promised to be shown at 5%: one run each cannot.
  assert.equal(quick.total.verdict, 'unclear');
  assert.doesNotMatch(quick.notes.join('\n'), /less than one run per side can show/);
  assert.match(quick.notes.at(-1), /not a proof\. Use guard/);
  const engine = compareScans(before, sampled('day-02', 20, { work: 5 }, { engine: '4.0.0' }));
  assert.equal(engine.comparable, true);
  assert.match(engine.notes.join('\n'), /Engine versions differ \(5\.0\.0 and 4\.0\.0\)/);
  assert.equal(engine.total.verdict, 'unclear');
  assert.match(engine.notes.join('\n'), /not called faster or slower/);
  const whole = compareScans(before, sampled('day-02', 20, {}, { scan: { level: 'workload' } }));
  assert.deepEqual(whole.functions, []);
  assert.match(whole.notes.join('\n'), /no function times\. Only the totals are compared/);
  const swapped = compareScans(sampled('day-02', 10, { work: 5 }), before);
  assert.match(swapped.notes[0], /BEFORE is newer/);
  // A fast.toml workload has no argv. The command text is split and the name kept for guard.
  const named = { request: {}, scan: { workload: 'catalog', command: 'python app.py' } };
  const c = compareScans(
    sampled('day-01', 1, { work: 0.5 }, named),
    sampled('day-02', 1, { work: 0.5 }, named),
  );
  assert.deepEqual([c.command, c.workload], [['python', 'app.py'], 'catalog']);
});

test('different commands are refused unless forced', () => {
  const before = sampled('day-01', 10, { work: 5 });
  const other = sampled('day-02', 10, { work: 5 }, { scan: { command: 'node other.mjs' } });
  assert.throws(
    () => compareScans(before, other),
    /different commands · node bench\.mjs · node other\.mjs\. Use --force/,
  );
  const forced = compareScans(before, other, true);
  assert.equal(forced.comparable, false);
  assert.match(forced.notes[0], /different commands\. Compared because of --force/);
  const all = store(other, before);
  assert.throws(() => compareSessions(all, {}), /No two saved scans measured the same command/);
  assert.throws(() => compareSessions(all, { before: 'day-01', after: 'day-02' }), /different commands/);
  assert.throws(() => compareSessions(all, { before: 'day-01' }), /No session to compare with day-01/);
  assert.equal(compareSessions(all, { force: true }).after.session, 'day-02');
  assert.equal(compareSessions(all, { after: 'day-01', force: true }).after.session, 'day-02');
});

test('equal command text cannot hide different arguments or profile commands', () => {
  // The worker quotes a multi-word argument for display. Two arguments with
  // literal quote characters can produce the same display text.
  const command = 'node bench.mjs "first second"';
  const one = ['node', 'bench.mjs', 'first second'];
  const two = ['node', 'bench.mjs', '"first', 'second"'];
  const run = (id, argv) => sampled(id, 1, { work: 1 }, { request: { argv }, scan: { command } });
  const a = run('day-01', one);
  const b = run('day-02', [...one]);
  // Package scripts save their resolved arguments on execution, not request.
  const other = { ...run('day-03', two), request: {}, execution: { argv: two } };
  assert.throws(() => compareScans(a, other), /different commands.*arguments.*--force/);
  const forced = compareScans(a, other, true);
  assert.equal(forced.comparable, false);
  assert.deepEqual(forced.command, two);
  const sessions = store(other, b, a);
  assert.equal(compareSessions(sessions, {}).after.session, b.id);
  assert.equal(compareSessions(sessions, { before: a.id }).after.session, b.id);
  assert.throws(
    () => compareSessions(sessions, { before: a.id + ',' + b.id, after: other.id }),
    /different commands/,
  );

  // The clean workload can stay the same while an external profile changes.
  a.scan.profileArgv = ['@json', 'first.json'];
  b.scan.profileArgv = ['@json', 'other.json'];
  assert.throws(() => compareScans(a, b), /different commands.*profile.*--force/);
  assert.equal(compareScans(a, b, true).comparable, false);
});

test('sessions are chosen by recency and command, and too few sessions are refused', async () => {
  assert.throws(() => pickSessions(store(), {}), /No session yet\. Compare needs two saved scans/);
  const first = sampled('day-01', 10, { work: 5 });
  assert.throws(() => pickSessions(store(first), {}), /Only one scan is saved/);
  const second = sampled('day-02', 11, { work: 5 });
  const third = sampled('day-03', 12, { work: 5 });
  const other = sampled('day-04', 1, { work: 1 }, { scan: { command: 'node other.mjs' } });
  const all = store(other, third, second, first);
  const latest = pickSessions(all, {});
  assert.deepEqual([latest.before.id, latest.after.id], ['day-02', 'day-03']);
  assert.deepEqual(latest.notes, ['Skipped 1 newer session of other commands.']);
  assert.deepEqual(compareSessions(all, {}).notes.slice(0, 1), latest.notes);
  // One ID is paired with the most recent other scan of that command, older first.
  for (const [given, before, after] of [
    ['day-01', 'day-01', 'day-03'],
    ['day-03', 'day-02', 'day-03'],
  ])
    for (const key of ['before', 'after']) {
      const pair = pickSessions(all, { [key]: given });
      assert.deepEqual([pair.before.id, pair.after.id], [before, after]);
    }
  const exact = pickSessions(all, { before: 'day-03', after: 'day-01' });
  assert.deepEqual([exact.before.id, exact.after.id], ['day-03', 'day-01']);
  assert.throws(() => pickSessions(all, { before: 'nope' }), /No session nope in this project/);
  assert.throws(() => pickSessions(all, { before: 'day-01', after: 'nope' }), /No session nope/);
  assert.throws(
    () => pickSessions(all, { before: 'day-01', after: 'day-01' }),
    /^Error: BEFORE and AFTER are both day-01\. Choose two different sessions to compare\.$/,
  );
  assert.throws(() => compareSessions(all, { session: 'day-01' }), /reads saved scans only/);
  // An unreadable session does not hide the readable ones behind it.
  const broken = pickSessions({ ...all, list: () => ['day-09', ...all.list()] }, {});
  assert.deepEqual([broken.after.id, broken.notes], ['day-03', latest.notes]);
  const root = join(temp, 'empty');
  mkdirSync(root);
  await assert.rejects(new Engine(root).execute('compare'), /No session yet/);
  await assert.rejects(new Engine(root).execute('status', { force: true }), /--force with compare/);
  await assert.rejects(new Engine(root).execute('status', { profile: 'folded' }), /--profile with report/);
});

test('guidance, compact output and the terminal follow the comparison', () => {
  const before = sampled('day-01', 10, { slow: 3, fast: 2, old: 0.5, steady: 4 });
  // The run grew by 40% in the clean run and by 34% in the profile, and slow grew by 4 s of it.
  // That is beyond what one run each can show on its own, so the total is stated.
  const after = sampled('day-02', 14, { slow: 7, fast: 1, fresh: 0.5, steady: 4.2 });
  const view = guide({ action: 'compare', compare: compareScans(before, after) });
  assert.equal(view.outcome, 'measured');
  assert.equal(view.summary, 'Total 10.00 s → 14.00 s · 40.0% slower · a sign from the scans, not a proof');
  assert.deepEqual(
    view.actions.map((a) => [a.command, a.effect, a.args]),
    [
      ['context', 'read', { session: 'day-02', focus: 'a.js::slow' }],
      ['guard', 'run', { argv: ['node', 'bench.mjs'] }],
    ],
  );
  assert.deepEqual(
    compact(view).compare.functions.map((f) => f.change),
    ['slower', 'faster', 'new', 'gone'],
  );
  const text = render(view);
  assert.match(text, /Total 10\.00 s → 14\.00 s · 40\.0% slower/);
  assert.match(render(view, true), /Sampled {2}\d+ before · \d+ after · one sample is about 1\.0 ms/);
  assert.match(text, /Before {3}day-01 {3}2026-12-01 10:00 UTC/);
  const order = ['Slower', 'a.js::slow', '+4.00 s', 'Faster', 'a.js::fast', '-1.00 s', 'New', 'Gone'];
  assert.deepEqual(
    order.map((word) => text.indexOf(word)).toSorted((a, b) => a - b),
    order.map((word) => text.indexOf(word)),
  );
  assert.ok(!text.includes('a.js::steady') && text.indexOf('Slower') > 0);
  assert.match(text, /not a proof/);
  assert.match(render(view, true), /Too close to tell apart[^]*a\.js::steady/);
  // A faster total still points to guard for the verified answer. Nothing got slower to explain.
  const faster = guide({
    action: 'compare',
    compare: compareScans(
      sampled('day-01', 10, { work: 5, rest: 5 }),
      sampled('day-02', 7, { work: 2, rest: 5 }),
    ),
  });
  assert.match(faster.summary, /^Total 10\.00 s → 7\.00 s · 30\.0% faster · .*not a proof$/);
  assert.deepEqual(
    faster.actions.map((a) => [a.command, a.title]),
    [['guard', 'Verify the change with repeated runs']],
  );
  assert.match(render(faster), /Faster[^]*a\.js::work/);
  const still = guide({
    action: 'compare',
    compare: compareScans(sampled('day-01', 10, { work: 5 }), sampled('day-02', 10, { work: 5 })),
  });
  assert.match(still.summary, /^Total 10\.00 s → 10\.00 s · no change$/);
  assert.match(render(still, true), /1 function moved less than this comparison can tell apart\./);
  // Seconds moved with the whole run are never under Slower, and the total is not called slower.
  const busy = guide({
    action: 'compare',
    compare: compareScans(
      sampled('day-01', 10, { a: 3, b: 2, c: 1 }),
      sampled('day-02', 13, { a: 3.9, b: 2.6, c: 1.3 }, { idle: 1.3 }),
    ),
  });
  const shown = render(busy);
  assert.ok(!shown.includes('Slower  /') && !shown.includes('Moved with the whole run'));
  assert.match(shown, /Total 10\.00 s → 13\.00 s · \+30\.0%, cannot tell/);
  assert.match(render(busy, true), /3 functions moved less than this comparison can tell apart\./);
  assert.match(shown, /the machine alone can move one clean run that much/);
  assert.deepEqual(compact(busy).compare.functions, []);
  assert.deepEqual(
    busy.actions.map((a) => a.command),
    ['guard'],
  );
});

const flame = [
  [['main', 'parse', 'read'], 0.5],
  [['main', 'parse'], 0.25],
  [['main', 'render;x'], 0.125],
  // A repeated stack is merged. Empty stacks and zero weights are dropped.
  [['main', 'parse', 'read'], 0.5],
  [[], 0.1],
  [['idle'], 0],
];

test('folded stacks hold one line per stack with whole microseconds', () => {
  assert.equal(folded(flame), 'main;parse;read 1000000\nmain;parse 250000\nmain;render:x 125000\n');
  assert.equal(folded([]), '');
});

test('odd frame names stay on one line and the export files have fixed names', () => {
  const odd = [
    [['a\nb', 'c;d\u2028e', 'f\u0007g', ' ', '../../x'], 1],
    [['inf'], Infinity],
    [['nan'], Number.NaN],
  ];
  assert.equal(folded(odd), 'a:b;c:d:e;fg;(unknown);../../x 1000000\n');
  const dir = join(temp, 'export');
  const session = { id: '../../evil', scan: { command: 'run ../..', flame: odd } };
  for (const [format, name] of [
    ['folded', 'profile.folded'],
    ['speedscope', 'profile.speedscope.json'],
  ]) {
    const written = writeProfile(session, dir, format);
    assert.equal(written.path, join(dir, name));
    assert.deepEqual([written.format, written.stacks, written.seconds], [format, 1, 1]);
    assert.ok(readFileSync(written.path, 'utf8').length > 0);
  }
  // A stack under half a microsecond has no folded line, so it is not counted or written.
  const tiny = { id: 'day-01', scan: { command: 'run', flame: [[['x'], 1e-7]] } };
  assert.throws(() => writeProfile(tiny, dir, 'folded'), /Nothing to export/);
  assert.equal(writeProfile(tiny, dir, 'speedscope').stacks, 1);
});

test('the speedscope file has the fields its schema requires', () => {
  const file = speedscope(flame, 'node bench.mjs');
  assert.equal(file.$schema, 'https://www.speedscope.app/file-format-schema.json');
  assert.deepEqual(file.shared.frames, [
    { name: 'main' },
    { name: 'parse' },
    { name: 'read' },
    { name: 'render:x' },
  ]);
  assert.equal(file.profiles.length, 1);
  const [profile] = file.profiles;
  assert.deepEqual(Object.keys(profile).sort(), [
    'endValue',
    'name',
    'samples',
    'startValue',
    'type',
    'unit',
    'weights',
  ]);
  assert.deepEqual(
    [profile.type, profile.name, profile.unit, profile.startValue, profile.endValue],
    ['sampled', 'node bench.mjs', 'seconds', 0, 1.375],
  );
  // Each sample lists frame indexes from the root to the leaf, one weight per sample.
  assert.deepEqual(profile.samples, [
    [0, 1, 2],
    [0, 1],
    [0, 3],
  ]);
  assert.deepEqual(profile.weights, [1, 0.25, 0.125]);
  assert.ok(profile.samples.flat().every((i) => Number.isInteger(i) && i < file.shared.frames.length));
  assert.equal(file.activeProfileIndex, 0);
  assert.throws(
    () => writeProfile(saved('day-01', 1, { work: 1 }), temp, 'folded'),
    /Nothing to export\. The scan in day-01 saved no stack samples/,
  );
});

test('two quick scans of one example are compared and exported', { timeout: 90000 }, async (t) => {
  const root = join(temp, 'python');
  cpSync(resolve('examples', 'python'), root, { recursive: true });
  const engine = new Engine(root);
  const first = await engine.execute('scan', { quick: true });
  const second = await engine.execute('scan', { quick: true });
  const view = await engine.execute('compare');
  const c = view.compare;
  assert.equal(view.action, 'compare');
  assert.deepEqual([c.before.session, c.after.session], [first.session, second.session]);
  assert.deepEqual([c.before.seconds, c.after.seconds], [first.scan.seconds, second.scan.seconds]);
  assert.deepEqual(c.command, ['python', 'app.py']);
  assert.equal(c.workload, 'catalog');
  assert.equal(c.total.ratio, second.scan.seconds / first.scan.seconds);
  assert.equal(c.comparable, true);
  assert.match(c.notes.at(-1), /not a proof\. Use guard/);
  const unique = c.functions.find((f) => f.id === 'catalog.py::unique');
  assert.ok(unique.before > 0 && unique.after > 0, JSON.stringify(c.functions));
  // The same code scanned twice: no function is named and the total is not stated.
  assert.ok(
    c.functions.every((f) => f.change === 'same'),
    JSON.stringify(c.functions),
  );
  assert.equal(c.total.verdict, 'unclear');
  // Either ID alone finds the other scan and keeps the order of the clock.
  for (const before of [first.session, second.session])
    assert.deepEqual((await engine.execute('compare', { before })).compare, c);
  await assert.rejects(engine.execute('compare', { before: 'missing' }), /No session missing/);

  const run = (...args) =>
    spawnSync(process.execPath, [cli, ...args, '--cwd', root], { encoding: 'utf8', windowsHide: true });
  const shown = run('compare', first.session, second.session);
  assert.equal(shown.status, 0, shown.stderr);
  assert.match(shown.stdout, /Total [\d.]+ m?s → [\d.]+ m?s · /);
  assert.ok(shown.stdout.includes(first.session) && shown.stdout.includes(second.session));
  assert.deepEqual(JSON.parse(run('compare', '--json').stdout).compare, c);
  const extra = run('compare', 'a', 'b', 'c');
  assert.equal(extra.status, 1);
  assert.match(
    extra.stderr,
    /× compare takes at most two session IDs, BEFORE and AFTER\. Join the scans of one side with commas\.\n\s+Run fast compare --help/,
  );

  const client = new Client({ name: 'compare-test', version: '1' });
  t.after(() => client.close());
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [cli, 'mcp', '--cwd', root],
      env: process.env,
    }),
  );
  const tools = (await client.listTools()).tools;
  const status = tools.find((tool) => tool.name === 'fast_status');
  assert.ok(status.inputSchema.properties.action.enum.includes('compare'));
  // compare is an action of fast_status. It has no tool of its own, hidden or listed.
  assert.ok(!tools.some((tool) => tool.name === 'fast_compare'));
  const call = (name, args) => client.callTool({ name, arguments: args });
  const direct = await call('fast_compare', {}).catch((error) => error);
  assert.ok(direct instanceof Error || direct.isError === true);
  const reply = await call('fast_status', { action: 'compare', after: second.session });
  assert.equal(reply.isError, false, JSON.stringify(reply.content));
  assert.deepEqual(reply.structuredContent.compare, c);
  for (const next of reply.structuredContent.actions)
    assert.equal(next.tool, next.command === 'context' ? 'fast_status' : 'fast_guard');

  // The same saved stacks leave the tool in both formats, next to the report.
  const exported = await call('fast_report', { session: second.session, profile: 'speedscope' });
  assert.equal(exported.isError, false, JSON.stringify(exported.content));
  const { profile, report } = exported.structuredContent;
  assert.equal(profile.format, 'speedscope');
  assert.equal(join(profile.path, '..'), join(report, '..'));
  const file = JSON.parse(readFileSync(profile.path, 'utf8'));
  assert.equal(file.$schema, 'https://www.speedscope.app/file-format-schema.json');
  assert.equal(file.profiles[0].samples.length, profile.stacks);
  assert.equal(file.profiles[0].weights.length, profile.stacks);
  assert.ok(file.shared.frames.some((frame) => frame.name === 'unique'));
  const text = run('report', '--session', second.session, '--profile', 'folded');
  assert.equal(text.status, 0, text.stderr);
  assert.match(text.stdout, /Profile .*profile\.folded/);
  const lines = readFileSync(join(profile.path, '..', 'profile.folded'), 'utf8')
    .trimEnd()
    .split('\n');
  assert.ok(lines.length > 0 && lines.length <= profile.stacks);
  assert.ok(lines.every((line) => /^[^\n]+ [1-9]\d*$/.test(line)));
  assert.ok(lines.some((line) => /(^|;)unique \d+$/.test(line)));
  assert.ok(existsSync(report));
});
