import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  readFileSync,
  readdirSync,
  writeFileSync,
  mkdirSync,
  rmSync,
  mkdtempSync,
  symlinkSync,
  existsSync,
} from 'node:fs';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { Engine } from '../dist/engine.js';
import { withoutTexts } from '../dist/engine/state.js';
import { issueTitle, subject, symbolId } from '../dist/meta.js';
import { Vault, git, commit } from '../dist/workspace.js';
import { snapshot } from '../dist/checkout.js';
import { packedSnapshot } from '../dist/snapshot.js';
import {
  focusContext,
  nothingToEdit,
  opportunity,
  overshadowing,
  priorities,
  usedLibraries,
} from '../dist/insights.js';
import { LiveProgress } from '../dist/progress.js';
import { columns, plain, sampleBar, location } from '../dist/terminal.js';
import { plan } from '../dist/planner.js';
import { guide } from '../dist/guidance.js';
import { render } from '../dist/ui.js';
import { attribution, median, summarize } from '../scripts/qa/corpus/measure.mjs';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

const temp = mkdtempSync(join(tmpdir(), 'FA evidence è-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
const create = (name) => {
  const dir = join(temp, name);
  mkdirSync(dir);
  return dir;
};
const hot = (name, share, other = {}) => ({
  symbol: { file: 'src/shop.ts', name, line: 12 },
  self: share,
  share,
  total: share,
  calls: null,
  distinct: null,
  known: true,
  pure: true,
  ...other,
});
const scan = (hot, issues = []) => ({
  level: 'replay',
  hot,
  issues,
  ports: false,
  gain: 0.03,
  seconds: 1,
  command: 'node app.mjs',
  notes: [],
  files: 3,
  symbols: 20,
});
const issue = (h, kind, share, strategies) => ({
  title: 'observation',
  kind,
  share,
  strategies,
  targets: [h.symbol],
  evidence: [],
  portable: false,
});
const rewrite = { strategy: 'algorithm', title: 'index', id: 'index', line: 9, reason: 'Index once' };
const facts = {
  effects: [],
  patterns: [],
  sites: [],
  imports: [],
  callers: [],
  callees: [],
  io: [],
  allocation: null,
};

test('a function answers for the library calls it makes', () => {
  const plain = hot('plain', 0.1),
    caller = hot('caller', 0.02, { charged: 0.3, total: 0.3 });
  const data = scan([plain, caller]);
  assert.equal(priorities(data)[0], caller);
  const insight = opportunity(data, caller);
  assert.equal(insight.share, 0.3);
  assert.equal(insight.selfShare, 0.02);
  assert.match(insight.evidence, /30.0% with the library calls it makes/);
  assert.doesNotMatch(opportunity(data, plain).evidence, /library calls/);
});

test('a function that waits for one outside call gets advice on that call, not on its loops', () => {
  const load = hot('load', 0.3);
  const data = {
    ...scan([load]),
    links: { [symbolId(load.symbol)]: { ...facts, patterns: [{ kind: 'nested-loop', line: 30 }] } },
  };
  assert.match(opportunity(data, load).suggestion, /Index repeated lookups/);
  data.notes = ['main.load spends 97% of its time in os.ReadFile'];
  data.issues = [issue(load, 'nested-loop', 0.3, ['algorithm'])];
  const insight = opportunity(data, load);
  assert.equal(insight.kind, 'hot-compute');
  assert.equal(
    insight.suggestion,
    'Check whether load can call os.ReadFile less often or keep its result.',
  );
  assert.match(insight.evidence, /97% of it in os\.ReadFile/);
  assert.doesNotMatch(insight.evidence, /nested loop/);
  // Two functions with one name: the note does not say which of them it means.
  data.hot.push(hot('load', 0.1, { symbol: { file: 'src/other.ts', name: 'load', line: 3 } }));
  assert.match(opportunity(data, load).suggestion, /Index repeated lookups/);
});

test('advice starts at the line that takes the time', () => {
  const work = hot('work', 0.1, {
    total: 0.6,
    lines: [
      [41, 0.5],
      [33, 0.05],
    ],
  });
  const data = scan([work]);
  const at = (patterns, sites = []) => {
    data.links = { [symbolId(work.symbol)]: { ...facts, patterns, sites } };
    return opportunity(data, work);
  };
  assert.match(at([]).suggestion, /^Start at line 41, 50\.0% of the run\./);
  const call = { line: 41, name: 'overlaps', target: null, loopDepth: 2, awaited: false };
  assert.match(at([], [call]).suggestion, /Check whether overlaps can run less often inside the loop/);
  assert.deepEqual(at([], [call]).lines[0], { line: 41, share: 0.5, call: 'overlaps', loopDepth: 2 });
  // Two calls on one line: neither is blamed.
  assert.equal(at([], [call, { ...call, name: 'price' }]).lines[0].call, undefined);
  // A slow pattern on a line without samples is not what is slow. One on the hot line is, wherever it is listed.
  assert.equal(at([{ kind: 'sort-in-loop', line: 12 }]).kind, 'hot-compute');
  const two = [
    { kind: 'sort-in-loop', line: 33 },
    { kind: 'linear-search-in-loop', line: 41 },
  ];
  assert.equal(at(two).kind, 'linear-search-in-loop');
  // Without lines, or with too few to go by, the pattern is still told.
  work.lines = [[33, 0.05]];
  assert.equal(at([{ kind: 'sort-in-loop', line: 12 }]).kind, 'sort-in-loop');
  delete work.lines;
  assert.equal(at([{ kind: 'sort-in-loop', line: 12 }]).kind, 'sort-in-loop');
});

test('advice says what the hot line does where the map knows it', () => {
  const work = hot('work', 0.1, { total: 0.6, lines: [[41, 0.5]] });
  const data = scan([work]);
  const site = (name, more = {}) => ({
    line: 41,
    name,
    target: null,
    loopDepth: 0,
    awaited: false,
    ...more,
  });
  const said = (sites, file = 'src/work.ts', io = []) => {
    work.symbol = { ...work.symbol, file };
    data.links = { [symbolId(work.symbol)]: { ...facts, patterns: [], sites, io } };
    return opportunity(data, work).suggestion;
  };
  const start = 'Start at line 41, 50.0% of the run. ';
  assert.equal(
    said([site('one.query_row', { loopDepth: 1 }), site('r.get')], 'src/main.rs'),
    start +
      'It runs a database query on every pass of a loop. Ask for many rows in one query, or keep an answer that repeats.',
  );
  assert.equal(
    said([site('os.ReadFile')], 'meta.go'),
    start +
      'It works with files each time it runs. Do it once and keep the result, or handle many files at once.',
  );
  for (const [names, file, words] of [
    [['regexp.MustCompile'], 'a.go', /compiles a regular expression/],
    [['json.dumps'], 'a.py', /converts data/],
    [['open'], 'a.py', /works with files/],
    [['os.stat', 'os.path.lexists'], 'a.py', /works with files/],
    [['subprocess.run'], 'a.py', /starts a program/],
    [['fetch'], 'a.ts', /makes a web request/],
    [['rows.toSorted'], 'a.ts', /It sorts/],
    [['fmt.Fprintf'], 'a.go', /builds text from a format/],
    [['array.map', 'join'], 'a.ts', /builds a new list/],
    [['make'], 'a.go', /allocates new memory/],
  ])
    assert.match(
      said(
        names.map((n) => site(n)),
        file,
      ),
      words,
      names[0],
    );
  // What was measured there counts whatever the call is called.
  const io = [{ kind: 'sql', line: 41, count: 900, seconds: 0.2, distinct: 900 }];
  assert.match(said([site('load')], 'a.ts', io), /runs a database query/);
  for (const [sites, file] of [
    // A function of the project is not what its name says.
    [[site('sorted', { target: 'src/work.ts::sorted' })], 'a.py'],
    // Its own time is where the line goes, not the list built around it.
    [[site('array.map'), site('price', { target: 'a.ts::price' })], 'a.ts'],
    // The same name means something else in another language.
    [[site('open')], 'a.ts'],
    [[site('make')], 'a.py'],
    [[site('this.queryRowHeight')], 'a.ts'],
    [[site('os.replace')], 'a.go'],
    [[site('pool.fetch')], 'a.ts'],
  ])
    assert.doesNotMatch(said(sites, file), / It (runs|reads|sorts|builds|allocates) /, file);
  assert.match(said([]), /Check how often it runs and whether each pass is needed/);
});

test('a cost that is larger than every function is told first', () => {
  const work = hot('work', 0.12);
  const data = scan(
    [work],
    [issue({ symbol: { file: 'a.py', name: '<module>', line: 1 } }, 'slow-startup', 0.45, [])],
  );
  data.issues[0].title = '603ms spent loading libraries before any work starts';
  data.issues[0].locations = [
    { file: 'a.py', line: 3, end_line: 3, note: 'loads `heavy` (300ms) at start-up' },
  ];
  data.account = [
    { kind: 'loading', share: 0.45 },
    { kind: 'outside', share: 0.3 },
    { kind: 'project', share: 0.24 },
    { kind: 'collector', share: 0.01 },
  ];
  const view = guide({
    action: 'scan',
    session: 's',
    scan: { ...data, opportunities: [opportunity(data, work)] },
  });
  assert.match(
    view.summary,
    /^Loading modules takes 45% of the run, more than any function\..* Start with work\./,
  );
  const text = render(view);
  assert.match(text, /The whole run[\s\S]*45\.0% +Loading modules[\s\S]*24\.0% +Your functions/);
  assert.doesNotMatch(text, /Garbage/);
  assert.match(text, /603ms spent loading[\s\S]*a\.py:3 +loads heavy[\s\S]*First place to look/);
  data.account = [
    { kind: 'project', share: 0.9 },
    { kind: 'loading', share: 0.1 },
  ];
  assert.match(guide({ action: 'scan', session: 's', scan: data }).summary, /^Start with work\./);
});

test('a startup-heavy scan keeps a small function in context without making it the first recommendation', () => {
  const data = scan([hot('report', 0.008)]);
  data.account = [{ kind: 'loading', share: 0.7 }];
  const view = guide({ action: 'scan', session: 's', scan: data });
  assert.match(view.summary, /^Loading modules takes 70%/);
  assert.doesNotMatch(view.summary, /Start with report/);
  assert.ok(view.actions.some((a) => a.command === 'context' && a.args.focus === 'src/shop.ts::report'));
  data.gain = 0.005;
  assert.match(guide({ action: 'scan', session: 's', scan: data }).summary, /Start with report/);
});

test('a library that takes more than any function is named with its caller', () => {
  const lead = { symbol: { file: 'a.py', name: 'work', line: 1 }, self: 0.1, total: 0.1, share: 0.05 };
  const scan = (share, name = 'tokens') => ({
    level: 'replay',
    seconds: 1,
    hot: [lead],
    issues: [],
    notes: [],
    account: [{ kind: 'project', share: 0.95 }],
    libraries: [{ name, share, callers: [{ symbol: { file: 'a.py', name: 'read', line: 9 }, share }] }],
  });
  const said = overshadowing(scan(0.31), lead);
  assert.equal(said.kind, 'library');
  assert.match(said.text, /tokens takes 31% of the run.*called mostly by read\./);
  assert.equal(overshadowing(scan(0.06), lead), undefined, 'too small to lead with');
  assert.deepEqual(usedLibraries(scan(0.06)), [{ name: 'tokens', share: 0.06, caller: 'read' }]);
  assert.deepEqual(usedLibraries({ hot: [] }), []);
});

test('a quoted line does not repeat the texts in it', () => {
  assert.equal(withoutTexts('db.run("select name from users", (id,))'), 'db.run("…", (id,))');
  assert.equal(withoutTexts('x = a["id"] + "it\'s a \\" secret" + b'), 'x = a["id"] + "…" + b');
  assert.equal(withoutTexts('rows = db.execute(f"""select secret'), 'rows = db.execute(f"""…');
  assert.equal(withoutTexts('const q = sql`select ${a} from t`;'), 'const q = sql`…`;');
  assert.equal(
    withoutTexts("fn first<'a>(s: &'a str) -> &'a str {"),
    "fn first<'a>(s: &'a str) -> &'a str {",
  );
  assert.equal(withoutTexts('for (const x of rows) n += x.size;'), 'for (const x of rows) n += x.size;');
});

test('a low cost per call leaves both the call count and the work per call worth checking', () => {
  const at = (name, line = 1) => ({ file: 'a.py', name, line });
  const scan = (calls, charged) => ({
    level: 'replay',
    seconds: 5,
    issues: [],
    notes: [],
    hot: [
      {
        symbol: at('prefix'),
        self: charged,
        total: charged,
        charged,
        share: 0.05,
        calls,
        known: true,
        pure: true,
      },
    ],
    links: {
      'a.py::prefix': {
        callers: [
          { symbol: at('append'), seconds: 0.02 },
          { symbol: at('render'), seconds: 0.1 },
        ],
        callees: [],
        effects: [],
        io: [],
        sites: [],
        patterns: [],
      },
    },
  });
  const often = scan(800_000, 0.16);
  const said = opportunity(often, often.hot[0]);
  assert.match(said.evidence, /800,000 calls · about 200 ns each/);
  assert.match(said.suggestion, /^It runs 800,000 times at about 200 ns each.*from render and append\.$/);
  assert.match(said.suggestion, /avoid repeated calls or reduce the work per call/);
  const unknown = opportunity(often, { ...often.hot[0], pure: undefined });
  assert.doesNotMatch(unknown.suggestion, /avoid repeated calls/);
  assert.match(unknown.suggestion, /preserving call order/);
  assert.doesNotMatch(said.suggestion, /saves little|Most of the time/);
  const large = scan(30_000, 0.6);
  assert.match(opportunity(large, large.hot[0]).evidence, /about 20\.0 µs each/);
  assert.doesNotMatch(opportunity(large, large.hot[0]).suggestion, /avoid repeated calls/);
  large.hot[0].waits = [
    { command: 'hg', seconds: 0.01, count: 1 },
    { command: 'git', seconds: 0.4, count: 40 },
  ];
  assert.match(opportunity(large, large.hot[0]).evidence, /waits 400 ms for git in 40 runs of it/);
  const rare = scan(3, 0.1);
  assert.doesNotMatch(opportunity(rare, rare.hot[0]).evidence, /each/);
});

test('top-level code is named by its file', () => {
  const at = (file) => ({ file, name: '<module>', line: 1 });
  assert.equal(subject(at('step1.py')), 'step1.py');
  assert.equal(subject({ file: 'a.py', name: 'work', line: 1 }), 'work');
  const title = '24% of the run goes to converting data (json) in `<module>`';
  assert.equal(
    issueTitle({ title, targets: [at('step1.py')] }),
    '24% of the run goes to converting data (json) in `step1.py`',
  );
  assert.equal(issueTitle({ title, targets: [at('a.py'), at('b.py')] }), title, 'no single file to name');
});

test('a plan gives the facts for keeping the language or porting, and leaves the choice open', () => {
  const dir = create('decision');
  mkdirSync(join(dir, 'src'));
  writeFileSync(join(dir, 'src/shop.ts'), 'export function work(rows) {\n  return rows.length;\n}\n');
  const tools = { rustc: 'available', go: 'available' };
  const work = hot('work', 0.5);
  const data = { ...scan([work]), ports: true };
  const view = (p) => guide({ action: 'plan', session: 's', scan: data, plan: p });

  const open = plan(data, dir, {}, tools);
  assert.equal(open.decision.favors, 'open');
  assert.equal(open.decision.ceiling, 2);
  assert.ok(open.decision.ports.some((x) => x.language === 'rust'));
  assert.ok(!open.decision.ports.some((x) => x.language === 'zig'), 'only toolchains that are here');
  assert.match(view(open).summary, /^Keep \w+ or port this function\./);
  assert.match(open.decision.ask, /let the user choose/);

  const state = { ...data, hot: [hot('work', 0.5, { pure: false })] };
  const kept = plan(state, dir, { mode: 'port' }, tools);
  assert.equal(kept.decision.favors, 'keep');
  const shown = view(kept);
  assert.match(shown.summary, /^Keep \w+ first\./);
  assert.equal(shown.actions[0].args.mode, 'native', 'the same language comes first');
  assert.match(plain(render(shown)), /Or port to +.*rust/);

  const small = plan({ ...data, hot: [hot('work', 0.06)] }, dir, {}, tools);
  assert.equal(small.decision.favors, 'keep');
  for (const o of [{ target: 'rust' }, { mode: 'native' }])
    assert.equal(plan(data, dir, o, tools).decision, undefined, 'already chosen');
  assert.equal(plan({ ...data, ports: false }, dir, {}, tools).decision, undefined);
});

test('recorded inputs of a function too small to matter do not choose where to start', () => {
  const large = hot('resize', 0.2),
    small = hot('filter', 0.02);
  const callReplay = { target: small.symbol, adapter: 'rust', recorded: 16, provided: 0, distinct: 16 };
  const guided = (rows, replay = callReplay) =>
    guide({ action: 'scan', session: 's', scan: { ...scan(rows), level: 'profile', callReplay: replay } });
  const first = guided([small, large]);
  assert.match(first.summary, /^Start with resize, 20% of the run\. The recorded inputs are for filter,/);
  assert.equal(first.actions[0].args.focus, symbolId(large.symbol));
  // What it calls can be worth an edit, a person chose it, or nothing larger is there.
  for (const guidedHere of [
    guided([hot('filter', 0.02, { total: 0.3 }), large]),
    guided([small, large], { ...callReplay, provided: 2 }),
    guided([small]),
  ])
    assert.match(guidedHere.summary, /^An edit to filter will be checked on 16/);
});

test('a scan without project functions shows where a built program spends its time', () => {
  const note =
    'The time goes to functions whose source is not in this project: resize 53%. Scan from the folder that holds it to edit them.';
  const view = (notes) =>
    guide({ action: 'scan', session: 's', scan: { ...scan([]), level: 'workload', notes } });
  assert.match(plain(render(view([note]))).replace(/\s+/g, ' '), /not in this project: resize 53%/);
  assert.match(plain(render(view([]))), /Try a longer command/);
});

test('without a function to edit, the scan says where the time is', () => {
  const outside = (file, name, share) =>
    hot(name, share, { known: false, symbol: { file, name, line: 1 } });
  assert.match(nothingToEdit(scan([])), /Try a longer command/);
  assert.throws(
    () => focusContext({ ...scan([]), level: 'workload', files: 0 }),
    /No editable source files were found/,
  );
  assert.match(
    nothingToEdit(scan([outside('yaml/dist/parser.js', 'next', 0.2)])),
    /in yaml\/dist, .*build output/,
  );
  assert.match(
    nothingToEdit(
      scan([], [{ kind: 'library-hotspot', title: '42% of the run is spent inside x, mostly in `visit`' }]),
    ),
    /^42% of the run is spent inside x, mostly in visit\. No function of your own/,
  );
});

test('scan and context explain a hidden compiler or an unmapped bundle before suggesting more work', () => {
  const note =
    'Time goes to programs that were not seen from inside: tsc.exe up to 472 ms. Scan such a program on its own to see its functions.';
  const data = scan([
    hot('(module)', 0.4, { known: false }),
    hot('candidate', 0.3, { known: false, sampled: false }),
    hot('visit', 0.02, { known: false }),
    hot('format', 0.03, { known: false, symbol: { file: 'runtime/doc.mjs', name: 'format', line: 42 } }),
  ]);
  const summary = () => guide({ action: 'scan', session: 's', scan: data }).summary;
  data.notes.push(note);
  assert.equal(summary(), note);
  assert.throws(() => focusContext(data), /tsc\.exe up to 472 ms/);
  data.notes.length = 0;
  assert.match(summary(), /runtime\/doc\.mjs::format.*editable source.*--whole/);
  assert.throws(() => focusContext(data), /runtime\/doc\.mjs::format.*editable source/);
  assert.match(nothingToEdit(scan(data.hot.slice(0, 2))), /Try a longer command/);
});

test('a measured CPU region can explain dispersed costs without attributing them to one function', () => {
  const outer = hot('cluster', 0.003, { total: 0.56 }),
    parse = hot('parse', 0.073),
    wrapper = hot('entry', 0.001, { total: 0.97 });
  const data = scan([wrapper, parse, outer], [issue(outer, 'hot-compute', 0.56, ['algorithm'])]);
  assert.equal(priorities(data)[0], outer);
  const insight = opportunity(data, outer);
  assert.equal(insight.selfShare, 0.003);
  assert.equal(insight.share, 0.56);
  assert.match(insight.evidence, /56.0%.*including.*0.3% self/);
  data.hot.push(hot('expensive', 0.44));
  assert.equal(priorities(data)[0].symbol.name, 'expensive');
  assert.equal(opportunity(data, outer).share, 0.003);
  assert.equal(priorities(scan([wrapper, outer, parse]))[0], parse);
});

test('a large measured caller is visible after a small helper win, with explicit checks for a sparse traversal', () => {
  const score = hot('score', 0.326, { total: 1.4, self: 0.652, calls: 1536052 });
  const helper = hot('weight', 0.13, { total: 0.42, self: 0.26 });
  const simple = hot('contains', 0.14, { total: 0.28, self: 0.28, rewrites: [rewrite] });
  const data = scan([score, helper, simple]);
  const info = {
    ...facts,
    sites: [{ target: 'src/shop.ts::weight', name: 'weight', line: 106, loopDepth: 2 }],
    callees: [
      { symbol: helper.symbol, seconds: 0.42 },
      { symbol: simple.symbol, seconds: 0.28 },
    ],
  };
  data.links = { 'src/shop.ts::score': info };
  const o = opportunity(data, score);
  assert.equal(o.operation.profileShare, 0.7);
  assert.equal(o.operation.calleeShare, 0.21);
  assert.equal(o.operation.site.line, 106);
  assert.match(o.suggestion, /skipping impossible pairs/);
  assert.match(o.caution, /ties, offsets/);
  assert.match(o.evidence, /70.0%.*32.6% self.*21.0% through weight/);
  assert.equal(o.share, 0.326);
  const attempt = {
    id: 'a1',
    implementation: 'builtin',
    focus: simple.symbol,
    result: { status: 'keep', timing: { goal: 'speed', speedup: 1.05, samples: { base: [1, 1, 1] } } },
  };
  const view = {
    action: 'go',
    session: 'session',
    scan: { ...data, opportunities: [o] },
    attempts: [attempt],
    winner: 'a1',
  };
  const g = guide(view);
  assert.equal(g.actions[0].command, 'diff');
  assert.equal(g.actions.at(-1).command, 'context');
  assert.equal(g.actions.at(-1).args.focus, 'src/shop.ts::score');
  assert.ok(!guide({ ...view, applied: 'a1' }).actions.some((a) => a.command === 'context'));
  info.sites.push({ ...info.sites[0], line: 125 });
  assert.equal(opportunity(data, score).operation.site, undefined);
  for (const s of [
    { ...data, level: 'workload' },
    { ...data, stdoutChecks: { profile: false } },
    { ...data, issues: [issue(score, 'sequential-waits', 0.9, ['batch'])] },
  ])
    assert.equal(opportunity(s, score).operation, undefined);
  for (const patch of [{ sampled: false }, { total: 2.5 }, { share: 0.001 }, { total: 0 }])
    assert.equal(opportunity(data, { ...score, ...patch }).operation, undefined);
});

test('a tiny built-in edit and a cheap wrapper cannot hide an expensive measured function', () => {
  const cost = hot('parse', 0.37),
    local = hot('easy', 0.01, { rewrites: [rewrite] }),
    wrapper = hot('format', 0.004, { calls: 900, distinct: 1, total: 0.8 });
  const data = scan([wrapper, local, cost], [issue(wrapper, 'repeated-call', 0.8, ['cache'])]);
  assert.equal(plan(data, temp, {}).focus.name, 'parse');
  const view = guide({ action: 'scan', scan: data, session: 's' });
  assert.equal(view.actions[0].tool, 'fast_context');
  assert.equal(view.actions[0].args.focus, 'src/shop.ts::parse');
  assert.equal(view.actions[1].tool, 'fast_plan');
  assert.equal(plan(data, temp, { focus: 'easy' }).choices[0].rewrite.id, 'index');
  assert.equal(plan(data, temp, { strategy: 'algorithm', mode: 'native' }).focus.name, 'easy');
  const resized = scan([hot('first', 0.04), hot('second', 0.025, { rewrites: [rewrite] })]);
  assert.equal(plan(resized, temp, {}).focus.name, 'first');
  assert.equal(plan(resized, temp, { gain: 0.01 }).focus.name, 'second');
});

test('measured waits lead the plan and an explicit port still requires a warning', () => {
  const io = hot('loadCustomers', 0.01, { pure: false, rewrites: [rewrite] });
  const data = scan(
    [hot('prepare', 0.24, { rewrites: [rewrite] }), io],
    [issue(io, 'n-plus-one', 0.72, ['batch-io', 'cache'])],
  );
  const p = plan(data, temp, {});
  assert.equal(p.focus.name, 'loadCustomers');
  assert.equal(p.choices[0].strategy, 'batch-io');
  assert.match(p.choices[0].reason, /batch/);
  assert.equal(p.share, 0.72);
  assert.ok(!p.choices.some((c) => c.kind === 'port'));
  const info = focusContext(data);
  assert.equal(info.opportunity.selfShare, 0.01);
  assert.equal(info.opportunity.kind, 'n-plus-one');
  assert.match(info.opportunity.caution, /missing/);
  assert.equal(info.alternatives[0].focus.name, 'prepare');
  const dir = create('target');
  mkdirSync(join(dir, 'src'));
  writeFileSync(join(dir, 'src/shop.ts'), 'export function loadCustomers() {}');
  const forced = plan({ ...data, ports: true }, dir, { target: 'rust' }, { rustc: 'available' });
  assert.ok(forced.warnings.some((w) => w.includes('I/O')));
});

test('context separates sampled edges from static sites, handles emitted modules and blocks unsafe cache hints', () => {
  const h = hot('format', 0.19, {
    calls: 900,
    distinct: 1,
    runtime: { file: 'dist/shop.js', line: 34, name: 'format' },
  });
  const repeated = issue(h, 'repeated-call', 0.9, ['cache']);
  const data = scan([h], [repeated]);
  data.links = {
    'dist/shop.js::format': {
      ...facts,
      effects: ['reads-instance'],
      sites: [{ line: 43, name: 'lookup', target: 'dist/data.js::lookup', loopDepth: 1 }],
      callers: [{ symbol: { file: 'dist/router.js', name: 'render', line: 1 }, seconds: 0.19 }],
    },
  };
  const p = plan(data, temp, {});
  assert.ok(!p.choices.some((c) => c.strategy === 'cache'));
  const project = create('stateful-port');
  mkdirSync(join(project, 'src'));
  writeFileSync(join(project, h.symbol.file), 'export function format() { return this.value; }');
  const automatic = plan({ ...data, ports: true }, project, {});
  assert.ok(automatic.choices.every((c) => c.kind === 'local'));
  const c = focusContext(data);
  assert.equal(c.runtime.line, 34);
  assert.match(c.opportunity.suggestion, /lookup at line 43/);
  assert.match(c.constraints.join(' '), /receiver/);
  const output = render(guide({ action: 'context', context: c, session: 's' }), true);
  assert.match(output, /Sampled calls/);
  assert.match(output, /Source dependencies/);
  assert.match(output, /router\.js::render/);
  assert.match(output, /data\.js::lookup/);
  assert.doesNotMatch(output, /95% interval/);
  const clone = structuredClone(data);
  clone.hot.push({ ...h, symbol: { ...h.symbol, file: 'src/report.ts' } });
  assert.throws(() => focusContext(clone, 'format'), /--focus format matches 2 measured functions/);
  assert.equal(priorities(scan([{ ...h, symbol: { ...h.symbol, file: 'tests/test.ts' } }])).length, 0);
});

test('allocation and concurrency evidence require measured or source-specific guardrails', () => {
  for (const [kind, strategy, expect] of [
    ['memory-churn', 'memory', /memory/],
    ['sequential-waits', 'concurrency', /independent/],
    ['repeated-io', 'batch-io', /reads/],
  ]) {
    const focus = hot('work', 0.23);
    const data = scan([focus], [issue(focus, kind, 0.37, [strategy])]);
    data.links = {
      'src/shop.ts::work': {
        ...facts,
        allocation: { bytes: 234000, count: 28 },
        io: [{ kind: 'file-read', seconds: 0.1, count: 36 }],
      },
    };
    const c = opportunity(data, focus);
    assert.equal(c.kind, kind);
    assert.match(c.evidence, /234,000 bytes/);
    assert.match(c.evidence, /36 file-read/);
    assert.match(c.suggestion + ' ' + c.caution, expect);
    assert.equal(plan(data, temp, {}).choices[0].strategy, strategy);
  }
  const h = hot('drain', 0.8);
  const data = scan([h]);
  data.links = { 'src/shop.ts::drain': { ...facts, patterns: [{ kind: 'await-in-loop', line: 17 }] } };
  assert.match(opportunity(data, h).caution, /no evidence/);
});

test('small hotspot differences and long paths remain legible on narrow terminals', () => {
  assert.notEqual(sampleBar(0.013, 16), sampleBar(0.028, 16));
  for (const percent of [0, 0.001, 0.02, 0.205, 0.5, 0.95, 1, 1.3])
    assert.equal(columns(sampleBar(percent, 16)), 16);
  assert.match(location('packages/really-long-repository-name/api/format.ts', 'parse', 19), /parse$/);
  assert.equal(location('path/util.ts', 'factory.<locals>.format', 12), 'format');
  assert.equal(columns(location('path/complicated.ts', 'longName', 3)), 3);
});
test('unresolved frames lead back to workload discovery and a measured main remains accessible', () => {
  const unknown = scan([hot('(module)', 1, { known: false })]);
  const view = guide({ action: 'status', scan: unknown, session: 's' });
  assert.equal(view.actions[0].tool, 'fast_inspect');
  assert.deepEqual(view.actions[0].args, {});
  assert.equal(focusContext(scan([hot('main', 0.8), hot('other', 0.02)])).opportunity.focus.name, 'main');
});
test('live progress fits small consoles and shows actual phase transitions and timing counts', () => {
  const meter = new LiveProgress(0);
  for (const stage of [
    'Snapshotting project',
    'Reading project files · 512 / 3308',
    'mapping the code',
    'clean run 1 of 1',
    'run under the probe',
    'Preparing cache',
    'Baseline checks',
    'Replaying recorded calls for src/rank.ts',
    'Benchmark 5 / 27   ·   Trial',
  ]) {
    meter.update(stage + '\x1b[2J', 1200);
    for (const w of [28, 42, 50, 59, 62, 70, 74, 90, 104]) {
      const lines = meter.lines(w, 4040, 2);
      assert.ok(
        lines.every((line) => columns(line) <= w),
        w + ' ' + lines.join(','),
      );
      assert.ok(lines.every((line) => !line.includes('\x1b[2J')));
    }
  }
  const large = meter.lines(98, 62050, 1).map(plain).join('\n');
  assert.match(large, /Replay.*Benchmark/);
  assert.match(large, /5 \/ 27/);
  assert.match(large, /1m 02s/);
});

test('the trial overview compares intervals without marking noisy alternatives as winners', () => {
  const results = ['keep', 'inconclusive', 'rejected'].map((status, i) => ({
    id: 'a' + (i + 1),
    choice: { strategy: 'algorithm', language: 'typescript' },
    focus: hot('load', 0.9).symbol,
    result: {
      status,
      reason: i === 1 ? 'Variable timing' : 'Output changed',
      timing: {
        before: 1,
        after: 0.5,
        speedup: 2,
        low: 1.75,
        high: 2.1,
        noise: 0.15,
        memoryRatio: 1,
        minGain: 0.03,
        samples: { base: [1] },
      },
    },
  }));
  const output = render(guide({ action: 'status', winner: 'a1', session: 's', attempts: results }));
  assert.match(output, /Comparison/);
  assert.match(output, /Variable timing/);
  assert.match(output, /Output changed/);
  assert.match(output, /1\.75–2\.10×/);
  assert.equal(output.match(/Verified winner/g).length, 1);
});

test('repository benchmark excludes the driver, unknown frames and library code, and reports missing measurements', () => {
  const tracked = new Set(['src/shop.ts', 'fa-workload.mjs']);
  assert.equal(
    attribution(
      'v1',
      {
        hotspots: [{ id: 'src.shop.parse', file: 'src/shop.ts', line: 3, tottime: 0.08, self_share: 0.12 }],
      },
      tracked,
    ).name,
    'parse',
  );
  const top = attribution(
    'full',
    {
      scan: {
        hot: [
          hot('unknown', 0.9, { known: false }),
          hot('run', 0.75, { symbol: { file: 'fa-workload.mjs', name: 'go', line: 1 } }),
          hot('lib', 0.55, { symbol: { file: 'node_modules/lib.js', name: 'parse', line: 1 } }),
          hot('load', 0.2),
        ],
      },
    },
    tracked,
  );
  assert.equal(top.name, 'load');
  const s = summarize([
    { version: 'full', ms: 200, output: true, top },
    { version: 'full', ms: 100, output: false, top },
    { version: 'v1', failed: 'timeout', ms: 10 },
  ]);
  assert.deepEqual(s.full, { samples: 2, completed: 2, outputs: 1, attributed: 1, medianMs: 200 });
  assert.equal(s.v1.medianMs, null);
  assert.equal(median([100, 400, 200, 300]), 250);
});

test('a folder outside any repository gets the snapshot that a repository gets', async () => {
  const files = {
    '.gitignore': 'private/\n*.log\n',
    'app.py': 'a\r\nb\n',
    'src/résumé [1].txt': 'text',
    'private/x': 'no',
    'run.log': 'no',
    '.env': 'no',
    'target/app': 'no',
    'node_modules/x/index.js': 'no',
  };
  const trees = [];
  for (const name of ['with-repository', 'plain-folder']) {
    const root = create(name);
    for (const [path, text] of Object.entries(files)) {
      mkdirSync(join(root, path, '..'), { recursive: true });
      writeFileSync(join(root, path), text);
    }
    if (name === 'with-repository') git(root, ['init', '-q']);
    const progress = [];
    const snap = await new Vault(root).snapshot((line) => progress.push(line));
    trees.push(git(snap.base, ['ls-tree', '-r', '-z', 'HEAD']));
    assert.equal(git(snap.base, ['status', '--porcelain']), '');
    assert.equal(existsSync(join(root, '.git')), name === 'with-repository');
    // Both take the one import stream, which reports the files it reads.
    if (process.platform === 'win32') assert.ok(progress.some((line) => line.includes('project files')));
  }
  assert.equal(trees[0], trees[1]);
  assert.equal(trees[1].split('\0').filter(Boolean).length, 3);
  const nested = create('nested-repository');
  mkdirSync(join(nested, 'inner'));
  writeFileSync(join(nested, 'app.py'), '');
  writeFileSync(join(nested, 'inner', 'a.txt'), '');
  git(join(nested, 'inner'), ['init', '-q']);
  commit(join(nested, 'inner'), 'inner');
  await assert.rejects(new Vault(nested).snapshot(), /narrower project root/);
});

test('large Windows snapshots preserve dirty working bytes, skipped paths, Unicode, binary data and long paths', async () => {
  const root = create('tree');
  git(root, ['init', '-q']);
  mkdirSync(join(root, 'src'));
  writeFileSync(join(root, '.gitignore'), 'private/\n');
  writeFileSync(join(root, '.gitattributes'), '* text=auto\n');
  for (let i = 0; i < 145; i++) writeFileSync(join(root, 'src', 'résumé [' + i + '].txt'), 'a\r\nb\n' + i);
  writeFileSync(join(root, 'gone.txt'), 'delete me');
  writeFileSync(join(root, '.env.local'), 'private');
  git(root, ['add', '-A']);
  commit(root, 'fixture');
  const index = readFileSync(join(root, '.git/index'));
  rmSync(join(root, 'gone.txt'));
  mkdirSync(join(root, 'private'));
  writeFileSync(join(root, 'private', 'x'), 'private');
  writeFileSync(join(root, 'src', 'résumé [7].txt'), 'changed\r\nline\n');
  const sub = 'long-segment/'.repeat(18) + 'folder';
  mkdirSync(join(root, sub), { recursive: true });
  const binary = Buffer.from([0, 2, 255, 1, 0, 13, 10, 9]);
  writeFileSync(join(root, sub, 'binary.dat'), binary);
  writeFileSync(join(root, 'empty'), '');
  const vault = new Vault(root);
  const progress = [];
  const big = Buffer.alloc(1024 * 1024 + 53, 97);
  big[big.length - 1] = 0;
  writeFileSync(join(root, 'large.dat'), big);
  const snap = await vault.snapshot((s) => progress.push(s));
  assert.deepEqual(readFileSync(join(snap.base, 'large.dat')), big);
  assert.equal(readFileSync(join(snap.base, 'empty')).length, 0);
  assert.deepEqual(readFileSync(join(root, '.git/index')), index);
  assert.equal(git(snap.base, ['status', '--porcelain']), '');
  assert.deepEqual(readFileSync(join(snap.base, sub, 'binary.dat')), binary);
  assert.equal(readFileSync(join(snap.base, 'src', 'résumé [7].txt'), 'utf8'), 'changed\r\nline\n');
  for (const path of ['gone.txt', '.env.local', 'private/x', '.git/snapshot.import'])
    assert.equal(existsSync(join(snap.base, path)), false);
  assert.equal(git(snap.base, ['rev-parse', 'HEAD^{tree}']).trim(), snap.tree);
  if (process.platform === 'win32') assert.ok(progress.some((s) => s.includes('project files')));
  const second = join(snap.state, 'trial');
  await vault.clone(snap, second);
  assert.deepEqual(readFileSync(join(second, sub, 'binary.dat')), binary);
  const dest = create('other');
  writeFileSync(join(dest, 'secret'), 'unrelated');
  symlinkSync(dest, join(root, 'link'), 'junction');
  await assert.rejects(Array.fromAsync(packedSnapshot(root, 'link/secret\0', () => {})), /Linked/);
  await assert.rejects(Array.fromAsync(packedSnapshot(root, '..\\secret\0', () => {})), /Invalid/);
  await assert.rejects(Array.fromAsync(packedSnapshot(root, 'gone.txt\0', () => {})), /No source/);
  assert.equal(existsSync(join(snap.base, '.git/snapshot.import')), false);
});

test(
  'quick TS scan resolves transpiled method lines and read-only CLI/MCP context never executes a changed script',
  { timeout: 90000 },
  async (t) => {
    const root = create('shop');
    mkdirSync(join(root, 'node_modules'));
    symlinkSync(resolve('node_modules/tsx'), join(root, 'node_modules', 'tsx'), 'junction');
    writeFileSync(join(root, 'unused.ts'), 'export function unrelated() { return 7 }');
    writeFileSync(
      join(root, 'shop.ts'),
      [
        'export class Ranker {',
        '  constructor(public seed: number) {}',
        '  score(n:number) {',
        '    let s=this.seed;',
        '    for(let i=0;i<n;i++) s=(Math.imul(s,33)^i)>>>0;',
        '    return s;',
        '  }',
        '}',
      ].join('\n'),
    );
    writeFileSync(
      join(root, 'bench.mjs'),
      "import { Ranker } from './shop.ts'; console.log(new Ranker(3).score(95000000))",
    );
    const e = new Engine(root);
    const v = await e.execute('scan', {
      argv: ['node', '--import', 'tsx', 'bench.mjs'],
      quick: true,
      noInfer: true,
    });
    assert.equal(v.scan.quick, true);
    assert.equal(v.scan.links, undefined);
    assert.ok(v.scan.files < 3);
    assert.ok(
      v.scan.hot.some((h) => h.symbol.name === 'Ranker.score' && h.symbol.line === 3 && h.known),
      JSON.stringify(v.scan.hot.map((h) => h.symbol)),
    );
    const session = v.session;
    const before = readFileSync(join(e.vault.dir(session), 'session.json'));
    writeFileSync(join(root, 'bench.mjs'), "throw Error('must not run')");
    const focus = 'shop.ts::Ranker.score';
    const cli = resolve('dist/cli.js');
    const args = [cli, 'context', '--cwd', root, '--compact', '--focus', focus, '--session', session];
    const reply = JSON.parse(execFileSync(process.execPath, args, { encoding: 'utf8' }));
    assert.equal(reply.context.quick, true);
    assert.equal(reply.context.opportunity.focus.line, 3);
    assert.equal(reply.context.measured.calls, null);
    assert.equal(reply.actions[0].tool, 'fast_plan');
    const client = new Client({ name: 'evidence', version: '1' });
    t.after(() => client.close());
    await client.connect(
      new StdioClientTransport({
        command: process.execPath,
        args: [cli, 'mcp', '--cwd', root],
        env: process.env,
      }),
    );
    const details = await client.listTools();
    assert.ok(details.tools.find((tool) => tool.name === 'fast_status').annotations.readOnlyHint);
    const result = await client.callTool({
      name: 'fast_status',
      arguments: { action: 'context', session, focus, compact: true },
    });
    assert.equal(result.isError, false);
    assert.deepEqual(result.structuredContent.context, reply.context);
    assert.deepEqual(readFileSync(join(e.vault.dir(session), 'session.json')), before);
    await assert.rejects(e.execute('context', { session, focus, attempt: 'a1' }), /Choose/);
    await assert.rejects(
      e.execute('scan', { quick: true, whole: true, argv: ['node', 'bench.mjs'] }),
      /quick/,
    );
    await assert.rejects(e.execute('go', { quick: true, session }), /quick/);
  },
);
test(
  'cancelling a streamed Windows snapshot leaves earlier sessions and external dependency folders intact',
  { timeout: 30000, skip: process.platform !== 'win32' },
  async () => {
    const root = create('abort-checkout');
    git(root, ['init', '-q']);
    for (let i = 0; i < 600; i++) writeFileSync(join(root, 'file-' + i + '.txt'), 'test '.repeat(400));
    const vault = new Vault(root);
    const old = vault.reserve();
    vault.save({ id: old, root: vault.root, scan: scan([hot('main', 0.9)]), attempts: [] });
    const external = create('shared-packages');
    const marker = join(external, 'marker');
    writeFileSync(marker, 'keep');
    const tmp = vault.reserve();
    symlinkSync(external, join(vault.dir(tmp), 'node_modules'), 'junction');
    await vault.discardPending(tmp);
    await vault.discardPending(old);
    assert.equal(readFileSync(marker, 'utf8'), 'keep');
    assert.equal(vault.load(old).id, old);
    const controller = new AbortController();
    const action = snapshot(vault, () => controller.abort(), controller.signal);
    await assert.rejects(action, /cancelled/i);
    assert.deepEqual(readdirSync(vault.home), [old]);
    assert.equal(readFileSync(join(root, 'file-1.txt'), 'utf8'), 'test '.repeat(400));
  },
);

test(
  'a new trial after an interrupted checkout does not overwrite a partial draft',
  { timeout: 30000 },
  async () => {
    const root = create('partial-draft');
    writeFileSync(join(root, 'project.py'), 'def main():\n    return 40 + 2\n');
    const e = new Engine(root);
    const v = await e.execute('scan', { whole: true, argv: ['node', '-e', 'console.log(42)'] });
    const unfinished = join(e.vault.dir(v.session), 'a1', 'edit');
    mkdirSync(unfinished, { recursive: true });
    writeFileSync(join(unfinished, 'notes.txt'), 'keep me');
    const trial = await e.execute('prepare', { session: v.session, mode: 'native', focus: 'project.py' });
    assert.equal(trial.attempt.id, 'a2');
    assert.ok(existsSync(join(trial.workspace, 'project.py')));
    assert.equal(readFileSync(join(unfinished, 'notes.txt'), 'utf8'), 'keep me');
  },
);

test('a human can read saved evidence while another writer owns the project', async () => {
  const root = create('concurrent');
  const writer = new Vault(root);
  const reader = new Engine(root);
  await writer.locked(async () => {
    const empty = await reader.execute('status');
    assert.equal(empty.outcome, 'running');
    assert.ok(!empty.session);
    assert.deepEqual(empty.actions[0].args, {});
    const id = 'previous';
    writer.save({ id, root: writer.root, scan: scan([hot('fetch', 0.62)]), attempts: [], request: {} });
    for (const action of ['status', 'context', 'plan']) {
      const view = await reader.execute(action, { session: id, mode: 'native' });
      assert.equal(view.busy, true);
      assert.equal(view.outcome, 'running');
      assert.ok(view.actions.every((next) => next.effect === 'read'));
      if (action === 'context') assert.equal(view.context.opportunity.focus.name, 'fetch');
      if (action === 'status') assert.equal(view.scan.hot[0].symbol.name, 'fetch');
      if (action === 'plan') assert.equal(view.plan.focus.name, 'fetch');
    }
    await assert.rejects(reader.execute('prepare', { session: id, mode: 'native' }), /Another comparison/);
    assert.equal(writer.hasWriter(), true);
  });
  assert.equal(writer.hasWriter(), false);
  assert.equal((await reader.execute('status')).outcome, 'measured');
});

test('a function whose time goes to a library is told to ask less of it', () => {
  const report = hot('report', 0.9, { lines: [[24, 0.8]] });
  const data = scan([report]);
  data.libraries = [{ name: 'rusqlite', share: 0.9, callers: [{ symbol: report.symbol, share: 0.9 }] }];
  const insight = opportunity(data, report);
  assert.match(insight.suggestion, /inside rusqlite, from line 24\. Ask less of it/);
  assert.match(insight.evidence, /90\.0% of the run in rusqlite/);
  // A small part of what it does: the function's own work is still the thing to look at.
  data.libraries[0].callers[0].share = 0.2;
  assert.doesNotMatch(opportunity(data, report).suggestion, /rusqlite/);
});
