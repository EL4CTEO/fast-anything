import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { Engine } from '../dist/engine.js';
import { compact } from '../dist/compact.js';
import { render } from '../dist/ui.js';

const original =
  'export function answer(){const end=performance.now()+165;while(performance.now()<end){}return 42;}';
const correct = 'export function answer(){return 42;}';
const workload = { argv: ['node', 'main.mjs'], test: ['node', 'test.mjs'], runs: 3 };
function fixture(t) {
  const box = mkdtempSync(join(tmpdir(), 'fast passing tests '));
  const root = join(box, 'example');
  const prev = process.env.FAST_ANYTHING_HOME;
  process.env.FAST_ANYTHING_HOME = join(box, 'state');
  t.after(() => {
    if (prev === undefined) delete process.env.FAST_ANYTHING_HOME;
    else process.env.FAST_ANYTHING_HOME = prev;
    rmSync(box, { recursive: true, force: true, maxRetries: 5 });
  });
  mkdirSync(root);
  writeFileSync(join(root, 'app.mjs'), original);
  writeFileSync(join(root, 'main.mjs'), "import {answer} from './app.mjs';console.log(answer());");
  writeFileSync(
    join(root, 'test.mjs'),
    `
    import {readFileSync} from 'node:fs';
    import {answer} from './app.mjs';
    import assert from 'node:assert/strict';
    const source=readFileSync('app.mjs','utf8');
    console.log('private-test-log-marker');
    if(!source.includes('quiet-mode')) {
      const {test}=await import('node:test');
      test('first',()=>assert.equal(answer(),42));
      test('second',{skip:source.includes('omit-extra')},()=>assert.equal(answer(),42));
    }
  `,
  );
  return { root, engine: new Engine(root) };
}

test(
  'a successful exit cannot hide a skipped test or a missing summary during verification',
  { timeout: 90000 },
  async (t) => {
    const { root, engine } = fixture(t);
    const start = await engine.execute('optimize', {
      ...workload,
      focus: 'app.mjs',
      mode: 'native',
      whole: true,
      limit: 1,
      budget: 90,
      autonomous: true,
    });
    assert.equal(start.outcome, 'needs-edit', JSON.stringify(start.attempts));
    const request = { session: start.session, attempt: start.attempt.id };
    for (const [marker, status, after] of [
      ['omit-extra', 'rejected', 1],
      ['quiet-mode', 'inconclusive', null],
      ['complete', 'keep', 2],
    ]) {
      writeFileSync(join(start.workspace, 'app.mjs'), correct + ' // ' + marker);
      const view = await engine.execute('verify', request);
      const result = view.attempt.result;
      assert.equal(result.status, status, JSON.stringify(result));
      const counts = { runner: 'node:test', before: 2, after };
      assert.deepEqual(result.testCounts, counts);
      assert.deepEqual(compact(view).attempt.result.testCounts, counts);
      assert.match(render(view, true), /Passing tests/);
      assert.doesNotMatch(JSON.stringify(view), /private-test-log-marker/);
      const statusView = await engine.execute('status', { session: request.session });
      assert.deepEqual(compact(statusView).attempts[0].testCounts, counts);
      if (status !== 'keep') {
        assert.equal(view.winner, undefined);
        assert.equal(result.timing, undefined);
        await assert.rejects(
          engine.execute('apply', request),
          /No verified change to apply|is not the verified change/,
        );
      } else assert.equal(view.winner, request.attempt);
      assert.equal(readFileSync(join(root, 'app.mjs'), 'utf8'), original);
    }
  },
);

test(
  'guard compares passing test totals before benchmarking two commits',
  { timeout: 60000 },
  async (t) => {
    const { root, engine } = fixture(t);
    const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^git_/i.test(k)));
    const off = process.platform === 'win32' ? 'NUL' : '/dev/null';
    const git = (...args) =>
      execFileSync(
        'git',
        [
          '-c',
          'user.name=Fast',
          '-c',
          'user.email=test@fast.invalid',
          '-c',
          'core.hooksPath=' + off,
          '-c',
          'commit.gpgsign=false',
          '-c',
          'core.autocrlf=false',
          ...args,
        ],
        {
          cwd: root,
          env: { ...env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: off },
          encoding: 'utf8',
          windowsHide: true,
        },
      ).trim();
    git('init', '-q', '--template=', '-b', 'main');
    const commit = (message) => {
      git('add', '.');
      git('commit', '-qm', message);
      return git('rev-parse', 'HEAD');
    };
    const base = commit('baseline');
    for (const [marker, status, after] of [
      ['omit-extra', 'mismatch', 1],
      ['quiet-mode', 'inconclusive', null],
    ]) {
      writeFileSync(join(root, 'app.mjs'), correct + ' // ' + marker);
      const head = commit(marker);
      const view = await engine.execute('guard', { ...workload, base, head });
      assert.equal(view.regression.status, status, view.regression.summary);
      assert.deepEqual(compact(view).regression.comparisons[0].testCounts, {
        runner: 'node:test',
        before: 2,
        after,
      });
      assert.match(view.regression.summary, /passing tests|summary is missing/);
      assert.doesNotMatch(JSON.stringify(view), /private-test-log-marker/);
    }
  },
);
