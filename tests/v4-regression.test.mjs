import { strict as assert } from 'node:assert';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { setTimeout as wait } from 'node:timers/promises';
import { judge, renderRegression, runRegression } from '../dist/regression/index.js';
import { Vault } from '../dist/workspace.js';

function fixture(t) {
  const tmp = resolve('target');
  mkdirSync(tmp, { recursive: true });
  const dir = mkdtempSync(join(tmp, 'regression-'));
  const repo = join(dir, 'test repo'),
    root = join(repo, 'app');
  mkdirSync(root, { recursive: true });
  const previous = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(dir, 'vault');
  t.after(() => {
    if (previous === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = previous;
    assert.equal(dirname(dir), tmp);
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  const git = (...args) =>
    execFileSync(
      'git',
      [
        '--no-optional-locks',
        '-c',
        'user.name=Fast',
        '-c',
        'user.email=local@fast.invalid',
        '-c',
        'core.hooksPath=' + (process.platform === 'win32' ? 'NUL' : '/dev/null'),
        '-c',
        'commit.gpgsign=false',
        '-c',
        'core.autocrlf=false',
        ...args,
      ],
      { cwd: repo, windowsHide: true, encoding: 'utf8' },
    ).trim();
  git('init', '-q', '--template=', '-b', 'main');
  const put = (file, contents) => writeFileSync(join(root, file), contents);
  const commit = (message) => {
    git('add', '.');
    git('commit', '-qm', message);
    return git('rev-parse', 'HEAD');
  };
  const original = () => ({
    head: git('rev-parse', 'HEAD'),
    branch: git('symbolic-ref', 'HEAD'),
    status: git('status', '--porcelain'),
    index: readFileSync(join(repo, '.git', 'index')),
    trees: git('worktree', 'list', '--porcelain'),
    refs: git('show-ref'),
  });
  const clean = () => {
    const home = new Vault(root).home;
    assert.deepEqual(existsSync(home) ? readdirSync(home) : [], []);
  };
  return { dir, root, put, git, commit, original, clean };
}

test('slowdown uses reversed reciprocal bounds, uncertainty and independent control noise', () => {
  const samples = { base: [1, 1, 1], trial: [1.5, 1.5, 1.5], control: [1, 1, 1] };
  const timing = { before: 1, after: 1.5, low: 0.5, high: 0.8, noise: 0.03, samples };
  const regression = judge(timing, 0.1);
  assert.equal(regression.status, 'regression');
  assert.equal(regression.change, 0.5);
  assert.equal(regression.low, 0.25);
  assert.equal(regression.high, 1);
  assert.equal(judge(timing, 0.4).status, 'inconclusive');
  assert.equal(judge({ ...timing, noise: 0.3 }, 0.1).status, 'inconclusive');
  assert.equal(judge({ ...timing, noise: 0 }, 1).status, 'inconclusive');
  assert.equal(judge({ ...timing, low: 0 }, 1).status, 'inconclusive');
  assert.equal(judge(timing, 1).status, 'pass');
  const atLimit = { ...timing, after: 1.05, low: 1 / 1.05, high: 1 / 1.05 };
  assert.equal(judge(atLimit, 0.05).status, 'pass');
  assert.equal(judge(atLimit, 0.04999).status, 'regression');
  assert.equal(judge({ ...atLimit, high: 1 / 1.049 }, 0.0499).status, 'inconclusive');
  assert.equal(judge({ ...atLimit, noise: 0.06 }, 0.05).status, 'inconclusive');
  assert.equal(judge({ ...atLimit, noise: 0.05 }, 0).status, 'inconclusive');
  assert.equal(judge({ ...atLimit, low: 1.2, high: 1.3, after: 0.8 }, 0).status, 'pass');
  assert.equal(judge({ ...atLimit, low: 1.01, high: 1.02, after: 0.99 }, 0).status, 'inconclusive');
  assert.equal(judge({ ...timing, samples: { ...samples, control: [1, 1] } }, 0.1).status, 'inconclusive');
  assert.equal(judge({ ...timing, samples: { ...samples, trial: [1, 0, 1] } }, 1).status, 'inconclusive');
});

test('guard runs build and test scripts forwarded with npm -w', async (t) => {
  const { root, put, commit } = fixture(t);
  mkdirSync(join(root, 'pkg'));
  put(
    'package.json',
    JSON.stringify({
      private: true,
      workspaces: ['pkg'],
      scripts: {
        bench: 'npm run -w pkg bench',
        build: 'npm run -w pkg build',
        test: 'npm run -w pkg test',
      },
    }),
  );
  put(
    'pkg/package.json',
    JSON.stringify({
      name: 'pkg',
      scripts: { bench: 'node main.mjs', build: 'node build.mjs', test: 'node test.mjs' },
    }),
  );
  put('pkg/build.mjs', "import {copyFileSync} from 'node:fs'; copyFileSync('src.mjs', 'app.mjs')");
  put('pkg/main.mjs', "import {price} from './src.mjs'; console.log(price(21))");
  put(
    'pkg/test.mjs',
    "import {price} from './app.mjs'; import assert from 'node:assert/strict'; assert.equal(price(0),0)",
  );
  put('pkg/src.mjs', 'export const price=qty=>(qty??1)*2');
  const base = commit('original');
  put('pkg/src.mjs', 'export const price=qty=>(qty||1)*2');
  const head = commit('break zero quantity');
  const result = await runRegression(root, 'guard', { base, head, script: 'bench', runs: 3 });
  assert.equal(result.status, 'mismatch');
  assert.match(result.comparisons[0].reason, /test command passes .* and fails on the candidate/);
});

test('guard compares working bytes, runs a common build and leaves staged, dirty and untracked files intact', async (t) => {
  const { root, git, put, commit, original, clean } = fixture(t);
  put('.env', 'excluded even when tracked');
  put('value', 'old');
  put(
    'build.mjs',
    [
      "import fs from 'node:fs';",
      "if (fs.existsSync('.env') || fs.existsSync('.git/objects/info/alternates')) throw Error('isolation');",
      "const v=fs.readFileSync('value','utf8');",
      "if (v==='staged' || (v==='new' && !fs.existsSync('extra'))) throw Error('wrong snapshot');",
      "fs.writeFileSync('built',v);",
    ].join('\n'),
  );
  put('bench.mjs', "import fs from 'node:fs'; console.log(fs.readFileSync('built','utf8'));");
  const base = commit('start');
  put('value', 'staged');
  git('add', 'app/value');
  put('value', 'new');
  put('extra', 'untracked');
  const before = original();
  const result = await runRegression(root, 'guard', {
    argv: ['node', 'bench.mjs'],
    build: ['node', 'build.mjs'],
    runs: 3,
  });
  assert.equal(result.status, 'mismatch');
  assert.equal(result.candidate, 'WORKTREE');
  assert.equal(result.baseline, base);
  assert.equal(result.comparisons[0].samples, undefined);
  assert.match(result.comparisons[0].tree, /^[0-9a-f]{40,64}$/);
  assert.equal(readFileSync(join(root, 'value'), 'utf8'), 'new');
  assert.equal(existsSync(join(root, 'built')), false);
  assert.deepEqual(original(), before);
  clean();
});

test('investigate pins a local named workload, tests the tip first and identifies the first bad revision', async (t) => {
  const { root, put, commit, original, clean } = fixture(t);
  put(
    'bench.mjs',
    [
      "import fs from 'node:fs';",
      "await new Promise(r=>setTimeout(r, Number(fs.readFileSync('delay','utf8'))));",
      "fs.writeFileSync('answer','42');",
    ].join('\n'),
  );
  put('delay', '50');
  const base = commit('start');
  put('note', 'still good');
  const good = commit('minor edit');
  put('delay', '550');
  const slow = commit('added a delay');
  put('note', 'still slow');
  const head = commit('another minor edit');
  put('bench.mjs', "throw Error('dirty tree must not be used')");
  put(
    'fast.toml',
    [
      '[[workload]]',
      'name="job"',
      'run=["node","bench.mjs"]',
      'outputs=["answer"]',
      '[[budget]]',
      'workload="job"',
      'max_regression="100%"',
      '[proof]',
      // Check exactly seven samples on each side, even when a noisy midpoint
      // would normally extend an uncertain comparison to 21.
      'runs=7',
      'max_runs=7',
    ].join('\n'),
  );
  const before = original();
  const result = await runRegression(root, 'investigate', { base: 'HEAD~3', workload: 'job' });
  assert.equal(result.status, 'regression', result.summary);
  assert.equal(result.slowdown, 1);
  assert.equal(result.workload, 'job');
  assert.equal(result.baseline, base);
  assert.equal(result.candidate, head);
  assert.deepEqual(result.range, { good, bad: slow, commits: 1 });
  assert.equal(result.culprit, slow);
  assert.deepEqual(result.files, ['delay']);
  assert.equal(result.subject, 'added a delay');
  assert.deepEqual(
    result.comparisons.map((c) => c.candidate),
    [head, good, slow],
  );
  assert.deepEqual(
    result.comparisons.map((c) => c.status),
    ['regression', 'pass', 'regression'],
  );
  for (const comparison of result.comparisons) {
    assert.equal(comparison.observed.files, 1);
    for (const row of Object.values(comparison.samples)) assert.equal(row.length, 7);
    assert.ok(comparison.low <= comparison.high);
    assert.ok(comparison.noise > 0);
  }
  assert.match(renderRegression(result, true), /95% interval/);
  assert.deepEqual(original(), before);
  clean();
});

test('investigate CLI reports a changed answer as a mismatch without attributing a slowdown', (t) => {
  const { root, put, commit } = fixture(t);
  put('bench.mjs', 'console.log(42)');
  commit('start');
  put('bench.mjs', 'console.log(41)');
  commit('wrong answer');
  const run = spawnSync(
    process.execPath,
    [
      'dist/cli.js',
      'investigate',
      '--cwd',
      root,
      '--since',
      'HEAD~1',
      '--compact',
      '--',
      'node',
      'bench.mjs',
    ],
    { encoding: 'utf8', windowsHide: true, timeout: 30000 },
  );
  assert.equal(run.status, 3, run.stdout + run.stderr);
  const result = JSON.parse(run.stdout).regression;
  assert.equal(result.status, 'mismatch');
  assert.equal(result.comparisons.length, 1);
  assert.equal(result.comparisons[0].change, undefined);
  assert.equal(result.range, undefined);
  assert.equal(result.culprit, undefined);
  const home = new Vault(root).home;
  assert.deepEqual(readdirSync(home), ['recent-checks.json']);
  const latest = JSON.parse(readFileSync(join(home, 'recent-checks.json'), 'utf8'))[0];
  assert.equal(latest.state, 'mismatch');
});

test('a bounded investigation reports its remaining range without guessing a culprit', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', 'console.log(42)');
  const base = commit('start');
  put('note', 'later');
  commit('followup');
  put('bench.mjs', 'setTimeout(()=>console.log(42), 400)');
  const bad = commit('slower');
  const r = await runRegression(root, 'investigate', {
    base,
    head: bad,
    steps: 1,
    runs: 7,
    argv: ['node', 'bench.mjs'],
  });
  assert.equal(r.status, 'regression', r.summary);
  assert.equal(r.comparisons.length, 1);
  assert.equal(r.culprit, undefined);
  assert.deepEqual(r.range, { good: base, bad, commits: 2 });
  clean();
});

test('invalid inputs, unrelated history and linked source entries fail before running code', async (t) => {
  const { root, put, git, commit, clean } = fixture(t);
  const argv = ['node', 'bench.mjs'];
  put('bench.mjs', "throw Error('must not run');");
  commit('start');
  for (const base of ['--help', ':app/bench.mjs', 'HEAD..HEAD', '../outside', 'HEAD^{tree}'])
    await assert.rejects(runRegression(root, 'guard', { base, argv }), /Invalid Git ref/);
  await assert.rejects(
    runRegression(root, 'guard', { base: 'missing', argv }),
    /Git does not know the revision missing/,
  );
  await assert.rejects(runRegression(root, 'investigate', { argv }), /known good/);
  await assert.rejects(runRegression(root, 'investigate', { argv, base: 'HEAD' }), /first-parent/);
  await assert.rejects(runRegression(root, 'guard', { runs: 2, argv }), /--runs/);
  await assert.rejects(runRegression(root, 'guard', { timeout: 0, argv }), /--timeout/);
  const blob = git('rev-parse', 'HEAD:app/bench.mjs');
  git('update-index', '--add', '--cacheinfo', '120000,' + blob + ',app/link');
  git('commit', '-qm', 'link');
  await assert.rejects(runRegression(root, 'guard', { argv, head: 'HEAD~1' }), /Linked sources/);
  await assert.rejects(
    runRegression(root, 'investigate', { argv, base: 'HEAD', head: 'HEAD~1' }),
    /first-parent/,
  );
  clean();
});

test('an aborted workload tears down its subprocesses and disposes both checkouts', async (t) => {
  const { root, dir, put, commit, clean } = fixture(t);
  const ready = join(dir, 'running'),
    leaked = join(dir, 'leaked');
  put(
    'child.mjs',
    [
      "import fs from 'node:fs';",
      "fs.writeFileSync(process.argv[2], 'ready');",
      "setTimeout(() => fs.writeFileSync(process.argv[3], 'leaked'), 1500);",
    ].join('\n'),
  );
  put(
    'bench.mjs',
    "import {spawn} from 'node:child_process'; spawn(process.execPath,['child.mjs',...process.argv.slice(2)]);",
  );
  commit('start');
  const controller = new AbortController();
  const timer = setInterval(() => {
    if (existsSync(ready)) controller.abort();
  }, 20);
  try {
    await assert.rejects(
      runRegression(
        root,
        'guard',
        {
          argv: ['node', 'bench.mjs', ready, leaked],
          timeout: 8,
        },
        undefined,
        controller.signal,
      ),
      /cancelled/i,
    );
  } finally {
    clearInterval(timer);
  }
  assert.ok(existsSync(ready));
  await wait(1600);
  assert.equal(existsSync(leaked), false);
  clean();
});

test('baseline instability during warmup produces an inconclusive verdict', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('.gitignore', 'calls\n');
  put(
    'bench.mjs',
    [
      "import fs from 'node:fs';",
      "const count=fs.existsSync('calls') ? Number(fs.readFileSync('calls','utf8'))+1 : 1;",
      "fs.writeFileSync('calls',String(count));",
      "console.log(count===2?'wrong':'ok');",
    ].join('\n'),
  );
  put('fast.toml', '[[workload]]\nname="job"\nrun=["node","bench.mjs"]\nwarmup=1\n');
  commit('start');
  const result = await runRegression(root, 'guard', { workload: 'job', runs: 3 });
  assert.equal(result.status, 'inconclusive');
  assert.equal(result.comparisons[0].issue, 'baseline');
  assert.equal(result.comparisons[0].samples, undefined);
  assert.equal(existsSync(join(root, 'calls')), false);
  clean();
});

test('a changing reference is inconclusive before timing or blame', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', 'console.log(Math.random());');
  commit('start');
  const result = await runRegression(root, 'guard', { argv: ['node', 'bench.mjs'], runs: 3 });
  assert.equal(result.status, 'inconclusive');
  assert.equal(result.comparisons[0].issue, 'baseline');
  assert.equal(result.comparisons[0].samples, undefined);
  assert.match(result.summary, /Baseline.*varied/);
  clean();
});

test('a broken midpoint preserves the measured tip and leaves an incomplete range without exposing commands', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', 'console.log(42)');
  const base = commit('start');
  put('bench.mjs', "throw new Error('private diagnostic');");
  const broken = commit('broken');
  put('bench.mjs', 'setTimeout(()=>console.log(42),500)');
  const bad = commit('slow');
  const result = await runRegression(root, 'investigate', {
    base,
    runs: 3,
    argv: ['node', 'bench.mjs', 'private argument'],
  });
  assert.equal(result.status, 'regression', result.summary);
  assert.deepEqual(result.range, { good: base, bad, commits: 2 });
  assert.equal(result.incomplete, true);
  assert.equal(result.culprit, undefined);
  assert.equal(result.comparisons[1].candidate, broken);
  assert.equal(result.comparisons[1].issue, 'execution');
  assert.equal(result.comparisons[1].status, 'inconclusive');
  assert.doesNotMatch(
    JSON.stringify(result) + renderRegression(result),
    /private diagnostic|private argument|bench\.mjs/,
  );
  clean();
});

test('a dependency boundary or an added lockfile prevents timing and attribution', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', "throw Error('must not run');");
  put('package.json', JSON.stringify({ dependencies: { lib: '1.0.0' } }));
  const base = commit('start');
  put('package.json', JSON.stringify({ dependencies: { lib: '2.0.0' } }));
  const head = commit('upgrade');
  const result = await runRegression(root, 'investigate', { base, head, argv: ['node', 'bench.mjs'] });
  assert.equal(result.status, 'inconclusive');
  assert.equal(result.comparisons[0].issue, 'dependencies');
  assert.equal(result.comparisons[0].samples, undefined);
  assert.equal(result.culprit, undefined);
  assert.match(result.summary, /Dependency/);
  put(
    'fast.toml',
    '[[workload]]\nname="job"\nrun=["node","bench.mjs"]\n[[budget]]\nworkload="job"\nmax_regression="8%"\n',
  );
  put('package-lock.json', '{}');
  const working = await runRegression(root, 'guard', { workload: 'job' });
  assert.equal(working.status, 'inconclusive');
  assert.equal(working.comparisons[0].issue, 'dependencies');
  assert.equal(working.slowdown, 0.08);
  clean();
});

test('guard mirrors only clean CRLF checkout bytes and keeps actual edits visible', async (t) => {
  const { root, git, put, commit, clean } = fixture(t);
  put('bench.mjs', "import fs from 'node:fs'; console.log(fs.readFileSync('data.txt').length);");
  put('data.txt', 'a\nb\n');
  commit('start');
  git('config', 'core.autocrlf', 'true');
  unlinkSync(join(root, 'data.txt'));
  git('-c', 'core.autocrlf=true', 'checkout-index', '-f', '-u', '--', 'app/data.txt');
  assert.equal(git('cat-file', '-s', 'HEAD:app/data.txt'), '4');
  assert.equal(readFileSync(join(root, 'data.txt')).length, 6);
  assert.equal(git('-c', 'core.autocrlf=true', 'status', '--porcelain'), '');
  const o = { argv: ['node', 'bench.mjs'], runs: 3, slowdown: 2 };
  const same = await runRegression(root, 'guard', o);
  assert.equal(same.comparisons[0].mirroredCrlf, 1);
  assert.equal(same.comparisons[0].samples?.base.length, 3, same.summary);
  put('data.txt', 'changed\r\nb\r\n');
  const edited = await runRegression(root, 'guard', o);
  assert.equal(edited.comparisons[0].mirroredCrlf, 0);
  assert.equal(edited.status, 'mismatch');
  clean();
});

test('invalid working directories and unsupported budgets cannot silently pass', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', "throw Error('must not run');");
  commit('start');
  const config = '[[workload]]\nname="job"\nrun=["node","bench.mjs"]\n';
  put('fast.toml', config + 'cwd="../outside"\n');
  await assert.rejects(runRegression(root, 'guard', { workload: 'job' }), /relative guard workload cwd/);
  put('fast.toml', config + '[[budget]]\nworkload="job"\nmax_time="50ms"\n');
  await assert.rejects(runRegression(root, 'guard', { workload: 'job' }), /supports max_regression only/);
  clean();
});

test('a guard refuses an editable Python environment before running either copy', async (t) => {
  const { root, put, commit, dir, clean } = fixture(t);
  const marker = join(dir, 'ran');
  put('.gitignore', '.venv/\n');
  put(
    'bench.py',
    'from pathlib import Path\nPath(' + JSON.stringify(marker) + ').write_text("ran")\nprint("ok")\n',
  );
  const base = commit('baseline');
  put('module.py', 'number=2\n');
  const head = commit('change');
  const site = join(
    root,
    '.venv',
    ...(process.platform === 'win32' ? ['Lib'] : ['lib', 'python3.13']),
    'site-packages',
  );
  mkdirSync(site, { recursive: true });
  const pth = join(site, 'installed.pth');
  writeFileSync(pth, root + '\n');
  const args = { base, head, argv: ['python', 'bench.py'], runs: 3, slowdown: 2 };
  for (const kind of ['guard', 'investigate']) {
    const report = await runRegression(root, kind, args);
    assert.equal(report.status, 'inconclusive');
    assert.equal(report.comparisons[0].issue, 'dependencies');
    assert.match(report.summary, /editable/);
    assert.equal(existsSync(marker), false);
  }
  writeFileSync(pth, '# normal installation\n' + site + '\n');
  const real = await runRegression(root, 'guard', args);
  assert.equal(existsSync(marker), true);
  assert.equal(real.comparisons[0].samples.base.length, 3, real.summary);
  clean();
});

test('an unchanged tree cannot pass guard even with distinct commit IDs', async (t) => {
  const { root, put, git, commit, clean } = fixture(t);
  put('bench.mjs', 'console.log(42);');
  const base = commit('start');
  git('commit', '--allow-empty', '-qm', 'notes');
  for (const head of ['HEAD', base]) {
    const result = await runRegression(root, 'guard', {
      base,
      head,
      argv: ['node', 'bench.mjs'],
      runs: 3,
      slowdown: 2,
    });
    assert.equal(result.status, 'inconclusive');
    assert.equal(result.comparisons[0].issue, 'unchanged');
    assert.match(result.summary, /No source change/);
  }
  clean();
});

test('a gitignored result with constant stdout needs a declaration and must match', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  const source = (value) =>
    'import fs from "node:fs";fs.mkdirSync("out",{recursive:true});fs.writeFileSync("out/report.csv",' +
    JSON.stringify(value) +
    ');console.log("done");';
  const config = '[[workload]]\nname="job"\nrun=["node","bench.mjs"]\n';
  put('fast.toml', config);
  put('.gitignore', 'out/\n');
  put('bench.mjs', source('before'));
  commit('start');
  put('bench.mjs', source('after'));
  const opts = { workload: 'job', runs: 3 };
  const missing = await runRegression(root, 'guard', opts);
  assert.equal(missing.status, 'inconclusive', missing.summary);
  assert.match(missing.summary, /out\/report\.csv/);
  assert.match(missing.summary, /outputs/);
  put('fast.toml', config + 'outputs=["out/report.csv"]\n');
  const changed = await runRegression(root, 'guard', opts);
  assert.equal(changed.status, 'mismatch', changed.summary);
  assert.equal(existsSync(join(root, 'out')), false);
  clean();
});

test('a timeout fails closed with no leftover state', async (t) => {
  const { root, put, commit, clean } = fixture(t);
  put('bench.mjs', 'setTimeout(()=>console.log(42),10000)');
  commit('start');
  await assert.rejects(
    runRegression(root, 'guard', { argv: ['node', 'bench.mjs'], timeout: 1 }),
    /timed out/,
  );
  clean();
});
