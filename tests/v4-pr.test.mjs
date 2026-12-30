import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { planReview, privatePair, stageFix } from '../dist/pr/revisions.js';
import { review } from '../dist/pr/review.js';
import { findHotspot, locate } from '../dist/pr/diagnosis.js';
import { checkDependencies } from '../dist/pr/dependencies.js';
import { localGit } from '../dist/regression/git.js';
import { hash } from '../dist/system.js';

const cli = resolve('dist/cli.js');
const signal = () => AbortSignal.timeout(60000);
const policy = {
  schema: 1,
  project: 'app',
  test: ['node', 'checks.mjs'],
  runs: 3,
  timeout: 10,
  protect: ['fixtures'],
  suggest: ['logic.mjs'],
  workloads: [{ id: 'one', run: ['node', 'driver.mjs'], maxIncreasePercent: { time: 500 } }],
};
function fixture(t, settings = policy, files = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'fa-pr-test-'));
  const root = join(dir, 'private repo'),
    project = join(root, 'app');
  const write = (file, content) => {
    const dest = join(root, file);
    mkdirSync(dirname(dest), { recursive: true });
    writeFileSync(dest, content);
  };
  const git = (...args) =>
    execFileSync(
      'git',
      [
        '-c',
        'user.name=Review',
        '-c',
        'user.email=test@example.invalid',
        '-c',
        'core.hooksPath=' + (process.platform === 'win32' ? 'NUL' : '/dev/null'),
        '-c',
        'commit.gpgsign=false',
        '-c',
        'core.autocrlf=false',
        ...args,
      ],
      { cwd: root, encoding: 'utf8', windowsHide: true },
    ).trim();
  const commit = () => {
    git('add', '-A');
    git('commit', '-qm', 'Fixture');
    return git('rev-parse', 'HEAD');
  };
  const invoke = (args, options = {}) => {
    const p = spawnSync(process.execPath, [cli, 'pr', '--cwd', root, ...args], {
      cwd: dir,
      encoding: 'utf8',
      windowsHide: true,
      timeout: 75000,
      env: { ...process.env, FAST_ANYTHING_HOME: join(dir, 'history'), ...options },
    });
    assert.ifError(p.error);
    return p;
  };
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  write('.github/fast-anything.json', JSON.stringify(settings));
  for (const [name, value] of Object.entries({
    'app/logic.mjs': 'export function price(){return 42;}\n',
    'app/driver.mjs': 'import {price} from "./logic.mjs";console.log(price());\n',
    'app/checks.mjs': 'import {price} from "./logic.mjs";if(!Number.isFinite(price()))process.exit(1);\n',
    'app/fixtures/input': 'data\n',
    ...files,
  }))
    write(name, value);
  git('init', '--template=', '-q', '-b', 'main');
  const base = commit();
  git('switch', '--quiet', '-c', 'change');
  return {
    dir,
    root,
    project,
    base,
    write,
    git,
    commit,
    invoke,
    plan: (target = 'main', tip = 'change') => planReview(root, target, tip, signal()),
  };
}
const refs = ['--base', 'main', '--head', 'change'];
test('pr plans use the target branch and a unique merge base, leaving staged and unstaged files alone', async (t) => {
  const f = fixture(t);
  f.write('app/logic.mjs', 'export function price(){return 40+2;}\n');
  const head = f.commit();
  f.git('switch', '--quiet', 'main');
  f.write('note.md', 'Upstream only');
  const tip = f.commit();
  f.write('app/logic.mjs', 'throw new Error("DIRTY")');
  f.git('add', 'app/logic.mjs');
  f.write('app/logic.mjs', 'throw new Error("DIRTIER")');
  f.write('.github/fast-anything.json', 'invalid working copy');
  f.write('app/local.txt', 'untracked');
  const snapshot = () => [
    f.git('status', '--porcelain'),
    f.git('diff'),
    f.git('diff', '--cached'),
    f.git('rev-parse', 'HEAD'),
  ];
  const before = snapshot();
  const dry = f.invoke([...refs, '--dry-run', '--json']);
  assert.equal(dry.status, 0, dry.stderr + dry.stdout);
  const info = JSON.parse(dry.stdout);
  assert.equal(info.status, 'preview');
  assert.equal(info.baseline, f.base);
  assert.equal(info.base, tip);
  assert.equal(info.head, head);
  assert.equal(info.changedFiles, 1);
  assert.equal(info.policyHash, hash(JSON.stringify(policy)));
  assert.equal(info.protectedInput, false);
  const live = f.invoke([...refs, '--json', '--patch', 'unused.patch']);
  assert.equal(live.status, 0, live.stderr + live.stdout);
  const result = JSON.parse(live.stdout);
  assert.equal(result.status, 'pass');
  assert.equal(result.checks[0].tested, true);
  assert.equal(result.checks[0].observed.stdout, 'exact');
  assert.equal(result.suggestion, undefined);
  assert.deepEqual(snapshot(), before);
  assert.ok(!existsSync(join(f.dir, 'history')) && !existsSync(join(f.dir, 'unused.patch')));
});
test('policy, protected fixtures, package scripts, drivers, missing sources and upstream guard changes block before execution', async (t) => {
  const f = fixture(t);
  const cases = [
    'app/driver.mjs',
    'app/checks.mjs',
    'app/fixtures/input',
    'app/package.json',
    'app/.env.example',
    'app/service.pem',
    'app/fast.toml',
    'pnpm-lock.yaml',
    '.github/fast-anything.json',
  ];
  let last = f.base;
  for (const path of cases) {
    f.write(path, 'changed');
    const head = f.commit();
    const p = await f.plan(last, head);
    const { report, diff } = await review(p, signal());
    assert.equal(report.status, 'inconclusive', path);
    assert.equal(report.checks[0].reason, 'inputs', path);
    assert.equal(diff, undefined);
    last = head;
    // Keep using a valid base configuration after each independent case.
    if (path === 'app/fast.toml') {
      f.write(path, '[proof]\nruns=3\n');
      last = f.commit();
    }
  }
  f.git('switch', '--quiet', 'main');
  f.write('app/fast.toml', '[proof]\nruns=5\n');
  f.commit();
  const p = await f.plan('main', f.base);
  assert.equal(p.protectedInput, true);
});
test('no scoped changes are reported as skipped, never passed', async (t) => {
  const f = fixture(t);
  f.write('docs.md', 'documentation only');
  f.commit();
  const p = f.invoke([...refs, '--compact']);
  assert.equal(p.status, 0);
  const r = JSON.parse(p.stdout);
  assert.equal(r.status, 'skipped');
  assert.equal(r.outsideProject, 1);
  assert.deepEqual(r.checks, []);
});
test('path filters skip unrelated workloads and keep the matching ones for verification', async (t) => {
  const { root, write, commit, plan } = fixture(t, {
    ...policy,
    workloads: [
      { ...policy.workloads[0], whenChanged: ['logic.mjs'] },
      { ...policy.workloads[0], id: 'two', whenChanged: ['lib'] },
    ],
  });
  write('app/other.txt', 'docs');
  commit();
  const skipped = await review(await plan(), signal());
  assert.equal(skipped.report.status, 'skipped');
  assert.deepEqual(skipped.report.omitted, ['one', 'two']);
  write('app/lib/x.mjs', 'export const id=0;');
  commit();
  const current = await plan();
  const { report } = await review(current, signal(), true);
  assert.deepEqual(
    report.workloads.map((w) => w.id),
    ['two'],
  );
  assert.deepEqual(report.omitted, ['one']);
  assert.ok(existsSync(root));
});
test('wrong stdout cannot win on speed and raw program text is never published', async (t) => {
  const f = fixture(t);
  f.write(
    'app/logic.mjs',
    'export function price(){console.log("::warning::PRIVATE_MARKER");return 42;}\n',
  );
  f.commit();
  const p = f.invoke([...refs, '--json', '--patch', 'wrong.patch']);
  assert.equal(p.status, 3, p.stdout + p.stderr);
  assert.equal(JSON.parse(p.stdout).status, 'mismatch');
  assert.doesNotMatch(p.stdout + p.stderr, /PRIVATE_MARKER|::warning::/);
  assert.ok(!existsSync(join(f.dir, 'wrong.patch')));
});
test('a test that passes on the base and fails on the pull request is a behavior change', async (t) => {
  const f = fixture(t);
  f.write('app/logic.mjs', 'export function price(){console.error("PRIVATE_MARKER");return NaN;}\n');
  f.commit();
  const p = f.invoke([...refs, '--json']);
  assert.equal(p.status, 3, p.stdout + p.stderr);
  const report = JSON.parse(p.stdout);
  assert.equal(report.status, 'mismatch');
  assert.equal(report.checks[0].reason, 'mismatch');
  assert.doesNotMatch(p.stdout + p.stderr, /PRIVATE_MARKER/);
});
test('pr reports a missing candidate test summary even when the command succeeds', (t) => {
  const f = fixture(t, policy, {
    'app/logic.mjs': 'export const quiet = false;',
    'app/driver.mjs': 'console.log(42);',
    'app/checks.mjs': `import { quiet } from './logic.mjs';
      console.log('PRIVATE_MARKER');
      if (!quiet) {
        const { test } = await import('node:test');
        test('first', () => {});
        test('second', () => {});
      }`,
  });
  f.write('app/logic.mjs', 'export const quiet = true;');
  f.commit();
  const json = f.invoke([...refs, '--json']);
  assert.equal(json.status, 3, json.stdout + json.stderr);
  const report = JSON.parse(json.stdout);
  assert.equal(report.status, 'inconclusive');
  assert.equal(report.checks[0].reason, 'tests');
  assert.deepEqual(report.checks[0].testCounts, { runner: 'node:test', before: 2, after: null });
  const md = f.invoke([...refs, '--markdown']);
  assert.equal(md.status, 3, md.stdout + md.stderr);
  assert.match(md.stdout, /candidate test summary is missing/i);
  assert.match(md.stdout, /node:test/);
  assert.match(md.stdout, /2 passed/);
  assert.doesNotMatch(md.stdout, /baseline could not be reproduced/i);
  assert.doesNotMatch(json.stdout + json.stderr + md.stdout + md.stderr, /PRIVATE_MARKER/);
});
test('identical stdout cannot mask a changed declared output file', async (t) => {
  const f = fixture(
    t,
    { ...policy, workloads: [{ id: 'publish', workload: 'nightly', maxIncreasePercent: { time: 500 } }] },
    {
      'app/fast.toml': '[[workload]]\nname="nightly"\nrun=["node","driver.mjs"]\noutputs=["receipt.txt"]\n',
      'app/driver.mjs':
        'import {writeFileSync} from "node:fs";import {price} from "./logic.mjs";writeFileSync("receipt.txt",String(price()));console.log("done");',
    },
  );
  f.write('app/logic.mjs', 'export function price(){return 43;}\n');
  f.commit();
  const { report, diff } = await review(await f.plan(), signal());
  assert.equal(report.status, 'mismatch', JSON.stringify(report));
  assert.equal(diff, undefined);
  assert.ok(!existsSync(join(f.project, 'receipt.txt')));
});
test('an unchanged hotspot elsewhere in the edited file cannot be blamed', async (t) => {
  const source = 'export function fixed(){return 1;}\nexport function price(){\n  return 42;\n}\n';
  const f = fixture(t, policy, { 'app/logic.mjs': source });
  f.write('app/logic.mjs', source.replace('42', '6*7'));
  f.commit();
  const hot = [{ symbol: { file: 'logic.mjs', name: 'fixed', line: 1 }, known: true, self: 1, share: 0.8 }];
  const plan = await f.plan();
  const scan = { hot, links: { 'logic.mjs::fixed': { endLine: 1 }, 'logic.mjs::price': { endLine: 4 } } };
  assert.equal(await findHotspot(plan, scan, signal()), undefined);
  hot.push({ symbol: { file: 'logic.mjs', name: 'price', line: 2 }, known: true, self: 0.2, share: 0.1 });
  assert.equal((await findHotspot(plan, scan, signal())).symbol.name, 'price');
});

test('only removals inside the measured function count in a deletion-only review', async (t) => {
  const kept = [
    'export function first() { return 1 }',
    'export function price(value) {',
    '  return Number(value)',
    '}',
    'export function last() { return 3 }',
  ];
  const before = [
    '// removed file header',
    kept[0],
    '// removed between functions',
    kept[1],
    '  if (value === undefined) return 0',
    kept[2],
    kept[3],
    '// removed after the closing brace',
    kept[4],
    '// removed footer',
  ];
  const f = fixture(t, policy, { 'app/logic.mjs': before.join('\n') + '\n' });
  f.write('app/logic.mjs', kept.join('\n') + '\n');
  f.commit();
  const plan = await f.plan();
  const sample = (name, line, self) => ({
    symbol: { file: 'logic.mjs', name, line },
    self,
    share: self,
    known: true,
  });
  const hot = [sample('first', 1, 0.5), sample('last', 5, 0.3), sample('price', 2, 0.1)];
  assert.equal(await findHotspot(plan, { hot }, signal()), undefined);
  const links = {
    'logic.mjs::first': { endLine: 1 },
    'logic.mjs::last': { endLine: 5 },
    'logic.mjs::price': { endLine: 4 },
  };
  assert.equal((await findHotspot(plan, { hot, links }, signal()))?.symbol.name, 'price');
  assert.equal(await findHotspot(plan, { hot: hot.slice(0, 2), links }, signal()), undefined);
});

test('reviewing a patch in a nested project does not modify the source repository', async (t) => {
  const f = fixture(t);
  f.write('app/logic.mjs', 'export function price(){return 2*21;}\n');
  f.commit();
  const plan = await f.plan(),
    dir = join(f.dir, 'temporary');
  mkdirSync(dir);
  const pair = await privatePair(plan, dir, signal());
  const patch = await localGit(pair.dir, ['diff', '--full-index', pair.head, pair.base], signal());
  await assert.rejects(stageFix(pair, plan, 'checks.mjs', patch, signal()), /outside/);
  writeFileSync(join(pair.dir, 'driver.mjs'), 'unexpected');
  await assert.rejects(stageFix(pair, plan, 'logic.mjs', patch, signal()));
  writeFileSync(join(pair.dir, 'driver.mjs'), readFileSync(join(f.project, 'driver.mjs')));
  const { diff, fixed } = await stageFix(pair, plan, 'logic.mjs', patch, signal());
  assert.match(diff, /^diff --git a\/app\/logic\.mjs b\/app\/logic\.mjs/m);
  assert.notEqual(fixed, pair.head);
  const file = join(f.dir, 'result.patch');
  writeFileSync(file, diff);
  f.git('apply', '--check', file);
  assert.equal(f.git('status', '--porcelain'), '');
  assert.match(readFileSync(join(f.project, 'logic.mjs'), 'utf8'), /2\*21/);
});
test('bisection keeps the original bounds when an intermediate driver was changed', async (t) => {
  const f = fixture(t);
  const driver = readFileSync(join(f.project, 'driver.mjs'), 'utf8');
  f.write('app/driver.mjs', 'throw new Error("never run");');
  const mid = f.commit();
  f.write('app/driver.mjs', driver);
  f.write('app/logic.mjs', 'export function price(){return 2*21;}\n');
  const head = f.commit();
  const p = await f.plan();
  const result = await locate(p, { workload: p.policy.workloads[0], metric: 'time' }, f.dir, signal());
  assert.deepEqual(result, {
    from: f.base,
    to: head,
    adjacent: false,
    probes: [{ commit: mid, status: 'inconclusive' }],
  });
});
test('local editable Python installs and Node links outside a nested project cannot stand in for the two revisions', (t) => {
  const f = fixture(t);
  const lib = process.platform === 'win32' ? 'Lib' : 'lib/python3.13';
  const file = 'app/.venv/' + lib + '/site-packages/';
  f.write(file + '__editable__.app.pth', 'import foo');
  const check = () => checkDependencies(f.project, new Map(), signal());
  assert.throws(check, /dependency/);
  rmSync(join(f.root, file + '__editable__.app.pth'));
  f.write(file + 'legacy.pth', f.project);
  assert.throws(check, /dependency/);
  rmSync(join(f.root, file + 'legacy.pth'));
  const dest = join(f.project, 'node_modules');
  mkdirSync(dest);
  const sibling = join(f.root, 'shared');
  mkdirSync(sibling);
  symlinkSync(sibling, join(dest, 'shared'), process.platform === 'win32' ? 'junction' : 'dir');
  assert.throws(check, /dependency/);
});
test('bad flags, stale patch destinations, missing commits and invalid event types fail before execution', async (t) => {
  const f = fixture(t);
  const stale = join(f.dir, 'saved.patch');
  writeFileSync(stale, 'do not replace');
  for (const args of [
    [],
    ['--base', 'main'],
    [...refs, '--head', 'HEAD'],
    [...refs, '--dry-run', '--patch', 'x.patch'],
    [...refs, '--github'],
    [...refs, '--markdown'],
    [...refs, '--patch', stale],
    [...refs, '--', 'node', 'bad'],
    ['--base', 'main', '--head', 'ref-does-not-exist'],
    ['--github'],
  ]) {
    const p = f.invoke(['--json', ...args], { GITHUB_EVENT_NAME: 'push', GITHUB_EVENT_PATH: '' });
    assert.equal(p.status, 1, String(args));
    assert.ok(JSON.parse(p.stdout).error);
  }
  assert.equal(readFileSync(stale, 'utf8'), 'do not replace');
  await assert.rejects(f.plan('--help', 'main'), /Invalid Git ref/);
  await assert.rejects(planReview(f.project, 'main', 'change', signal()), /repository root/);
  await assert.rejects(review(await f.plan(), AbortSignal.abort()), /abort/i);
});
