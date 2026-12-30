import { test } from 'node:test';
import { parse as parseToml } from 'smol-toml';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import {
  readdirSync,
  mkdtempSync,
  readFileSync,
  writeFileSync,
  mkdirSync,
  rmSync,
  existsSync,
} from 'node:fs';
import { spawnSync } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { Engine } from '../dist/engine.js';
import { menuFor, parseCommand } from '../dist/console.js';
import { columns, clip, wrap } from '../dist/terminal.js';
import { render } from '../dist/ui.js';
import { action } from '../dist/commands.js';
import { guide } from '../dist/guidance.js';
import { compact } from '../dist/compact.js';
import { protectedSource } from '../dist/languages.js';
import { plan } from '../dist/planner.js';

const cli = resolve('dist/cli.js');
const temp = mkdtempSync(join(tmpdir(), 'FA interaction è-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 5 }));
const fixture = (name) => {
  const dir = join(temp, name);
  mkdirSync(dir);
  return dir;
};
const run = (root, ...args) =>
  spawnSync(process.execPath, [cli, '--cwd', root, ...args], {
    encoding: 'utf8',
    windowsHide: true,
    timeout: 15000,
  });
const focus = { file: 'src/latest.ts', name: 'format', line: 9 };
const rewrite = {
  strategy: 'cache',
  id: 'reuse-constructor',
  line: 12,
  reason: 'Create once',
  title: 'Reuse an Intl.NumberFormat',
};
const hot = { symbol: focus, known: true, share: 0.28, self: 0.28, calls: 9, rewrites: [rewrite] };
const scan = {
  level: 'replay',
  hot: [
    { ...hot, symbol: { ...focus, name: 'expensive' }, share: 0.55, self: 0.55, rewrites: undefined },
    hot,
  ],
  issues: [],
  notes: [],
  ports: true,
  files: 1,
  symbols: 2,
  seconds: 1,
  command: 'node app.ts',
};
const sample = {
  id: 'a2',
  focus,
  choice: { language: 'typescript', kind: 'local', strategy: 'cache' },
  result: {
    status: 'keep',
    reason: 'faster',
    timing: {
      before: 1,
      after: 0.5,
      speedup: 2,
      low: 1.9,
      high: 2.1,
      noise: 0.05,
      memoryRatio: 1,
      minGain: 0.03,
      samples: { base: [1] },
    },
  },
};

test('tools can follow typed actions while people see the same command', () => {
  const view = guide({ action: 'status', scan, session: 'work', attempts: [sample], winner: 'a2' });
  assert.equal(view.outcome, 'verified');
  assert.deepEqual(
    view.actions[0],
    action('diff', 'Review the winning patch', { session: 'work', attempt: 'a2' }),
  );
  assert.ok(!view.actions.some((a) => a.effect === 'apply'));
  assert.ok(render(view).includes('Review the winning patch'));
  assert.match(render(view, true), /95% interval/);
  const tiny = compact(view);
  assert.deepEqual(tiny.actions, view.actions);
  assert.equal(tiny.attempts[0].speedup, 2);
  assert.equal(tiny.attempts[0].timing.low, 1.9);
  assert.equal(tiny.attempts[0].timing.runs, 1);
  const proof = compact({
    action: 'verify',
    attempt: { ...sample, previous: [{ result: sample.result }] },
  });
  assert.equal(proof.attempt.result.timing.noise, 0.05);
  assert.equal(proof.attempt.previous[0].status, 'keep');
  assert.ok(!JSON.stringify(proof).includes('"samples"'));
  assert.ok(sample.result.timing.samples.base.length);
  const diff = guide({ action: 'diff', attempt: sample, diff: 'patch', winner: 'a2', session: 'work' });
  assert.equal(diff.actions[0].tool, 'fast_apply');
  assert.equal(diff.actions[0].effect, 'apply');
  const applied = guide({
    action: 'status',
    attempts: [sample],
    applied: 'a2',
    winner: 'a2',
    session: 'work',
  });
  assert.equal(applied.actions[0].tool, 'fast_undo');
  const rejected = guide({
    action: 'verify',
    session: 'work',
    attempt: { ...sample, result: { status: 'inconclusive', reason: 'Too noisy' } },
  });
  assert.equal(rejected.outcome, 'inconclusive');
  assert.ok(!rejected.actions.some((a) => a.effect === 'apply'));
});
test('timing guidance shows which threshold is limiting and avoids repeated blind retries', () => {
  const result = {
    ...sample.result,
    status: 'inconclusive',
    reason: 'gain did not clear noise and minimum gain',
    timing: {
      ...sample.result.timing,
      before: 0.388,
      after: 0.346,
      low: 1.06271,
      high: 1.19588,
      noise: 0.07362,
      speedup: 1.122,
      samples: { base: Array(21).fill(0.388) },
    },
    observed: { stdout: 'exact', files: 0, state: 0 },
  };
  const make = (r, previous = []) =>
    guide({
      action: 'status',
      session: 'work',
      attempts: [{ ...sample, patch: 'same', result: r, previous }],
    });
  const first = make(result);
  assert.equal(first.outcome, 'inconclusive');
  assert.equal(first.actions[0].tool, 'fast_verify');
  assert.equal(first.actions[0].args.runs, 45);
  const c = compact(first).attempts[0];
  assert.equal(c.observed.stdout, 'exact');
  assert.equal(c.timing.threshold.basis, 'noise');
  assert.equal(c.timing.threshold.ratio, 1.07362);
  const again = make(result, [{ result, patch: 'same' }]);
  assert.equal(again.actions[0].tool, 'fast_report');
  assert.equal(make(result, [{ result, patch: 'new' }]).actions[0].tool, 'fast_verify');
  const output = render(again);
  assert.match(output, /noise threshold 1\.074×/);
  assert.equal(output.match(/lower bound 1\.063×/g)?.length, 1);
  const tooSmall = make({ ...result, timing: { ...result.timing, minGain: 0.2 } });
  assert.equal(tooSmall.actions[0].tool, 'fast_report');
  assert.match(tooSmall.summary, /minimum gain threshold 1\.250×/);
  assert.ok(!tooSmall.actions.some((a) => a.tool === 'fast_verify' || a.tool === 'fast_apply'));
  const memory = make({ ...result, reason: 'missing peak memory samples' });
  assert.doesNotMatch(memory.summary, /threshold/);
});
test('an extended timing shows its first run count to people and to agents', () => {
  const extended = {
    ...sample,
    result: {
      ...sample.result,
      timing: { ...sample.result.timing, extendedFrom: 7, samples: { base: Array(21).fill(1) } },
    },
  };
  const view = guide({ action: 'status', scan, session: 'work', attempts: [extended], winner: 'a2' });
  assert.match(render(view, true), /21 runs per side, extended from 7/);
  assert.doesNotMatch(render(view), /extended from/);
  const small = compact(view).attempts[0].timing;
  assert.equal(small.extendedFrom, 7);
  assert.equal(small.runs, 21);
  const plain = guide({ action: 'status', scan, session: 'work', attempts: [sample], winner: 'a2' });
  assert.doesNotMatch(render(plain, true), /extended from/);
});

test('recommended strategy picks executable edits while retaining explicit user choices', () => {
  assert.equal(protectedSource('src/latest.ts'), false);
  assert.equal(protectedSource('code/InputTest.java'), true);
  assert.equal(protectedSource('src/feature.spec.tsx'), true);
  assert.equal(plan(scan, temp, { mode: 'native' }).focus.name, 'format');
  assert.match(plan(scan, temp, { mode: 'native' }).warnings[0], /expensive/);
  assert.equal(plan(scan, temp, { mode: 'native', focus: 'expensive' }).focus.name, 'expensive');
  const one = {
    ...scan,
    hot: [{ ...hot, rewrites: [rewrite, { ...rewrite, line: 13 }, { ...rewrite, line: 13 }] }],
  };
  assert.deepEqual(
    plan(one, temp, { mode: 'native' })
      .choices.slice(0, 3)
      .map((c) => c.strategy),
    ['cache', 'cache-13', 'cache-13-2'],
  );
});
test('the keyboard menu follows project state, quotes are preserved and long labels fit', () => {
  const names = (s) => menuFor(s).map((i) => i.value);
  assert.ok(!names().includes('apply'));
  assert.ok(!names({ scan, attempts: [] }).includes('undo'));
  assert.ok(names({ scan, attempts: [sample] }).includes('apply'));
  assert.ok(!names({ scan, attempts: [sample], applied: 'a2' }).includes('apply'));
  assert.ok(names({ scan, attempts: [sample], applied: 'a2' }).includes('undo'));
  assert.deepEqual(parseCommand('node "a folder/test.js" --one="x y" ""'), [
    'node',
    'a folder/test.js',
    '--one=x y',
    '',
  ]);
  assert.deepEqual(parseCommand(String.raw`"C:\Program Files\node.exe" 'two words' hello\ world`), [
    String.raw`C:\Program Files\node.exe`,
    'two words',
    'hello world',
  ]);
  assert.throws(() => parseCommand('node "broken'), /quoted/);
  assert.throws(() => parseCommand('app | grep'), /shell/);
  assert.ok(columns(clip('表🙂abel', 5)) <= 5);
  assert.ok(wrap('folder/' + 'a'.repeat(140), 24).every((s) => columns(s) <= 24));
  assert.doesNotMatch(clip('a\x1b[2Jb'), /\x1b/);
});
test('help is command specific and CLI error codes offer a recovery path', () => {
  const root = fixture('help');
  const result = run(root, 'plan', '--help');
  assert.equal(result.status, 0);
  assert.match(result.stdout, /--focus/);
  assert.doesNotMatch(result.stdout, /--runs/);
  const all = JSON.parse(run(root, '--help', '--json').stdout);
  assert.equal(all.topics.apply.impact, 'apply');
  assert.ok(all.commands.includes('mcp'));
  const error = JSON.parse(run(root, 'status', '--json').stdout);
  assert.equal(error.error.code, 'session_missing');
  assert.match(error.error.hint, /Measure a command first/);
  const v = JSON.parse(run(root, 'inspect', '--compact').stdout);
  assert.equal(v.outcome, 'needs-input');
});

test('an abort reaps the workload and releases the session lock', { timeout: 30000 }, async () => {
  const root = fixture('cancel');
  const pidFile = join(temp, 'measure.pid');
  writeFileSync(
    join(root, 'slow.js'),
    "require('node:fs').writeFileSync(process.argv[2],String(process.pid)); setTimeout(()=>console.log('done'),12000)",
  );
  const control = new AbortController();
  const e = new Engine(root, () => {}, control.signal);
  const result = e.execute('scan', { whole: true, argv: [process.execPath, 'slow.js', pidFile] });
  const cancelled = assert.rejects(result, /cancelled/i);
  try {
    for (let i = 0; i < 200 && !existsSync(pidFile); i++) await delay(50);
    assert.ok(existsSync(pidFile), 'wait for a real child before interrupting');
  } finally {
    control.abort();
  }
  await cancelled;
  const pid = Number(readFileSync(pidFile, 'utf8'));
  assert.ok(pid > 0);
  for (let i = 0; i < 20; i++) {
    try {
      process.kill(pid, 0);
    } catch {
      break;
    }
    await delay(50);
  }
  assert.throws(
    () => process.kill(pid, 0),
    (e) => e.code === 'ESRCH',
  );
  assert.ok(!existsSync(join(e.vault.home, 'session.lock')));
  assert.equal(e.vault.list().length, 0);
  assert.deepEqual(readdirSync(e.vault.home), []);
});
test(
  'MCP compact inspection leads to progress notifications and a usable next action',
  { timeout: 45000 },
  async (t) => {
    const root = fixture('protocol');
    writeFileSync(join(root, 'bench.js'), 'function total(x){return x*x} console.log(total(5))');
    writeFileSync(join(root, 'fast.toml'), '[[workload]]\nname="core"\nrun=["node","bench.js"]\n');
    const client = new Client({ name: 'guided-test', version: '1' });
    t.after(() => client.close());
    const config = JSON.parse(run(root, 'mcp', '--config', 'json').stdout).mcpServers['fast-anything'];
    const toml = parseToml(run(root, 'mcp', '--config', 'toml').stdout);
    assert.deepEqual({ ...toml.mcp_servers['fast-anything'] }, config);
    assert.equal(config.args[0], cli);
    assert.equal(run(root, 'mcp', '--config', 'other').status, 1);
    await client.connect(new StdioClientTransport({ ...config, env: process.env }));
    const inspect = await client.callTool({ name: 'fast_inspect', arguments: { compact: true } });
    assert.equal(inspect.structuredContent.schema, 1);
    const next = inspect.structuredContent.actions[0];
    // Everything the next call needs, and nothing an agent would only pay for.
    assert.deepEqual(next, {
      title: next.title,
      effect: 'run',
      tool: 'fast_scan',
      args: { workload: 'core', compact: true },
    });
    const steps = [];
    const result = await client.callTool(
      { name: next.tool, arguments: { ...next.args, whole: true, compact: true } },
      undefined,
      { onprogress: (x) => steps.push(x) },
    );
    assert.equal(result.isError, false, JSON.stringify(result.content));
    assert.equal(result.structuredContent.outcome, 'measured');
    assert.ok(steps.length >= 2);
    assert.ok(steps.every((p, i) => p.progress === i + 1 && p.message));
    const suggestion = result.structuredContent.actions[0];
    assert.equal(suggestion.tool, 'fast_plan');
    assert.equal(suggestion.args.focus, 'bench.js');
    const view = await client.callTool({ name: suggestion.tool, arguments: suggestion.args });
    assert.equal(view.structuredContent.outcome, 'planned');
  },
);
