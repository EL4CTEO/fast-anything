import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { stripVTControlCharacters } from 'node:util';
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { choose } from '../dist/optimizer.js';
import { guide } from '../dist/guidance.js';
import { compact } from '../dist/compact.js';
import { render } from '../dist/ui.js';
import { report } from '../dist/report.js';
import { homeFor, workloadChoices } from '../dist/console.js';
import { demo } from '../dist/demo.js';

const cli = resolve('dist/cli.js');
function fixture(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa-resources-'));
  const root = join(box, 'sample app');
  const home = join(box, 'home');
  mkdirSync(root);
  t.after(() => rmSync(box, { force: true, recursive: true, maxRetries: 5 }));
  const env = { ...process.env, FAST_ANYTHING_HOME: home };
  return {
    root,
    home,
    env,
    run: (...argv) =>
      spawnSync(process.execPath, [cli, '--cwd', root, ...argv], {
        encoding: 'utf8',
        env,
        timeout: 60000,
        windowsHide: true,
      }),
  };
}
const samples = { base: [2, 2, 2], trial: [1, 1, 1], control: [2, 2, 2] };
const item = (id, goal, low, speedup, status = 'keep') => ({
  id,
  focus: { file: 'app.js', name: 'sum', line: 1 },
  choice: { kind: 'local', strategy: 'algorithm', language: 'javascript' },
  result: {
    status,
    reason: 'checked',
    level: 'workload',
    timing: {
      goal,
      maxSlowdown: 0.05,
      samples,
      speedup,
      low: speedup,
      high: speedup,
      noise: 0.01,
      minGain: 0.03,
      memoryRatio: 0.5,
      before: 1,
      after: 1 / speedup,
      resources: {
        [goal]: {
          unit: 'bytes',
          before: 104857600,
          after: 52428800,
          ratio: 0.5,
          saving: 0.5,
          low,
          high: low + 0.1,
          noise: 0.01,
          samples,
        },
      },
    },
  },
});

test('resource choice, human report and compact evidence respect the actual goal even at a slight time cost', (t) => {
  const { root } = fixture(t);
  const a = item('a1', 'memory', 1.8, 0.99);
  const b = item('a2', 'memory', 1.2, 1.3);
  const s = {
    root,
    id: 'v4',
    created: new Date().toISOString(),
    attempts: [a, b, item('a3', 'vram', 4, 3), item('a4', 'memory', 5, 4, 'rejected')],
    search: { goal: 'memory' },
    scan: {
      command: 'node app.js',
      workload: 'test',
      hot: [],
      level: 'workload',
      flame: [],
      seconds: 1,
      files: 1,
      symbols: 2,
    },
    request: {},
  };
  assert.equal(choose(s)?.id, 'a1');
  for (const goal of ['gpu', 'cpu', 'vram']) {
    const c = item('a5', goal, 1.5, 1.02);
    assert.equal(choose({ ...s, search: { goal }, attempts: [a, c] })?.id, 'a5');
    delete c.result.timing.resources[goal];
    assert.equal(choose({ ...s, search: { goal }, attempts: [a, c] }), undefined);
  }
  const v = guide({ action: 'verify', session: 'session', attempt: a, winner: a.id });
  assert.match(v.summary, /50\.0% less peak memory/);
  assert.doesNotMatch(v.summary, /speedup/);
  const small = compact(v);
  assert.equal(small.attempt.result.timing.resources.memory.samples, undefined);
  assert.equal(small.attempt.result.timing.resources.memory.before, 104857600);
  assert.equal(small.attempt.result.timing.threshold, undefined);
  assert.match(render(v), /100\.0 MiB/);
  const html = readFileSync(report(s, root, a.id), 'utf8');
  assert.match(html, /Peak memory · goal/);
  assert.match(html, /50\.0% less/);
  assert.doesNotMatch(html, /-[0-9.]+ ms saved/);
  assert.match(readFileSync(join(root, 'PROOF.md'), 'utf8'), /100\.0 MiB/);
});

test('comparison rows project each goal, including unavailable counters, independently of elapsed time', () => {
  const memory = item('a1', 'memory', 1.8, 0.99);
  const cpu = item('a2', 'cpu', 1.4, 1.1);
  Object.assign(cpu.result.timing.resources.cpu, {
    unit: 'seconds',
    before: 0.75,
    after: 0.5,
    ratio: 2 / 3,
    saving: 1 / 3,
  });
  const gpu = item('a3', 'gpu', 1.2, 1.15, 'inconclusive');
  gpu.result.timing.resources.gpu = null;
  const speed = item('a4', 'speed', 1.25, 1.25);
  delete speed.result.timing.resources;
  const view = render({ action: 'status', winner: 'a1', attempts: [memory, cpu, gpu, speed] });
  const table = stripVTControlCharacters(view).split('Comparison  /  whole workload').at(1);
  assert.ok(table, view);
  assert.match(table, /Trial\s+Before\s+After\s+Ratio\s+95% interval/);
  assert.match(table, /a1\b.*100\.0 MiB\s+50\.0 MiB\s+2\.00×\s+1\.80–1\.90×\s+Peak memory/);
  assert.match(table, /a2\b.*750\.0 ms\s+500\.0 ms\s+1\.50×\s+1\.40–1\.50×\s+CPU time/);
  assert.match(table, /a3\b.*—\s+—\s+—\s+—\s+GPU engine time/);
  assert.match(table, /a4\b.*1\.00 s\s+800\.0 ms\s+1\.25×\s+1\.25–1\.25×\s+Elapsed time/);
});

test('guided choices show unique workspaces and keep structured recommendations and permissions', () => {
  const { home, more } = homeFor(undefined, { git: false, checks: false, scenario: false });
  assert.deepEqual(
    home.slice(0, 4).map((s) => s.value),
    ['start', 'save', 'leaks', 'resources'],
  );
  assert.ok(!more.some((s) => ['service', 'guard', 'investigate', 'studio'].includes(s.value)));
  const rec = { title: 'Run again', effect: 'run', command: 'verify', args: { runs: 17, session: 'a' } };
  assert.equal(homeFor(undefined, {}, rec).home[0].value, 'suggested');
  assert.ok(
    homeFor(undefined, {}, { ...rec, effect: 'apply', command: 'apply' }).home.every(
      (s) => s.value !== 'suggested',
    ),
  );
  const pkg = (dir) => ({ dir, name: 'demo', benchmarks: ['bench'], scripts: ['bench'] });
  const all = workloadChoices({
    workloads: ['bench'],
    packages: [pkg('a'), pkg('b')],
    scenario: 'service.json',
  });
  assert.equal(new Set(all.works.map((w) => w.label)).size, 4);
  assert.equal(all.works.at(-1).options.workspace, 'b');
  assert.equal(demo().input.goal, 'memory');
  assert.throws(() => demo('../other'));
  for (const kind of ['speed', 'memory', 'resources', 'leaks', 'cpu'])
    assert.ok(existsSync(demo(kind).root));
});

test('multi-process graphics diagnostics stay distinct from measurements of the whole job', () => {
  const resources = {
    seconds: 1,
    runs: 3,
    scope: {},
    metrics: { gpu: null, vram: null },
    samples: [1, 1, 1],
    outputChecked: true,
    directGpu: {
      scope: 'direct-process-only',
      processCounts: [2, null, 3],
      gpu: null,
      vram: { unit: 'bytes', median: 1048576, samples: [1048576, 1048576, 1048576] },
    },
  };
  const view = guide({ action: 'resources', resources });
  const label = render(view, true);
  assert.match(label, /direct process only/i);
  assert.match(label, /Child processes are excluded/);
  assert.match(label, /2 · unknown · 3/);
  assert.match(label, /1\.0 MiB/);
  assert.doesNotMatch(label, /No process GPU readings/);
  const small = compact(view).resources;
  assert.equal(small.metrics.vram, null);
  assert.equal(small.directGpu.vram.median, 1048576);
  assert.equal(small.directGpu.scope, 'direct-process-only');
  assert.equal(small.directGpu.vram.samples, undefined);
  assert.equal(small.directGpu.processCounts, undefined);
});

test('stable resources include all repeated medians without recording the command or its output in Studio', (t) => {
  const { root, run, home } = fixture(t);
  const secret = 'TOKEN_DO_NOT_STORE';
  writeFileSync(
    join(root, 'app.cjs'),
    'const x=new Uint8Array(32*1024*1024).fill(42); console.log(process.argv[2],x[0]);',
  );
  const a = run('resources', '--runs', '3', '--json', '--', process.execPath, 'app.cjs', secret);
  assert.equal(a.status, 0, a.stdout + a.stderr);
  const view = JSON.parse(a.stdout);
  assert.equal(view.resources.outputChecked, true);
  assert.equal(view.resources.samples.length, 3);
  assert.equal(view.resources.metrics.memory.samples.length, 3);
  assert.ok(view.resources.metrics.memory.median > 0);
  assert.equal(view.resources.metrics.gpu, null);
  if (['win32', 'linux'].includes(process.platform)) {
    assert.equal(view.resources.metrics.read.samples.length, 3);
    assert.ok(view.resources.metrics.write.samples.every((x) => Number.isSafeInteger(x) && x >= 0));
  }
  const short = compact(view);
  assert.equal(short.resources.samples, undefined);
  assert.equal(short.resources.metrics.memory.samples, undefined);
  assert.equal(short.resources.metrics.memory.median, view.resources.metrics.memory.median);
  assert.ok(!a.stdout.includes(secret));
  const result = JSON.parse(run('studio', '--json').stdout).studio;
  assert.equal(result.checks, 1);
  assert.equal(result.sessions, 0);
  const html = readFileSync(result.path, 'utf8');
  assert.ok(!html.includes(secret));
  assert.match(html, /Peak memory/);
  assert.ok(
    !readdirSync(home, { recursive: true }).some((p) => p.endsWith('app.cjs') || p.endsWith('stdout.txt')),
  );
});

test('an empty result, changed output or ambiguous command never establishes a reference', (t) => {
  const { run, root } = fixture(t);
  writeFileSync(join(root, 'app.cjs'), '// Private project for ad hoc node commands.');
  for (const code of ['void 0', "console.log(require('crypto').randomUUID())"]) {
    const res = run('resources', '--json', '--runs', '3', '--', process.execPath, '-e', code);
    assert.equal(res.status, 1, res.stdout + res.stderr);
    assert.match(JSON.parse(res.stdout).error.message, /deterministic|between runs/);
  }
  for (const args of [
    ['resources', '--workload', 'x', '--', 'node', 'app.js'],
    ['resources', '--session', 'a1'],
    ['optimize', '--goal', 'speed', '--max-slowdown', '3'],
  ])
    assert.equal(run(...args, '--json').status, 1);
});

test('CLI go and optimize resume an unedited trial with its resource allowance until explicitly changed', (t) => {
  const { root, run } = fixture(t);
  writeFileSync(join(root, 'app.cjs'), "console.log('fixed output');");
  function invoke(...args) {
    const result = run(...args);
    // Both commands return 3 when there is no verified winner.
    assert.equal(result.status, 3, result.stderr + result.stdout);
    const view = JSON.parse(result.stdout);
    assert.equal(view.outcome, 'needs-edit');
    assert.equal(view.winner, undefined);
    return view;
  }
  const args = [
    '--whole',
    '--native',
    '--focus',
    'app.cjs',
    '--goal',
    'cpu',
    '--max-slowdown',
    '0',
    '--json',
  ];
  const first = invoke('go', ...args, '--', process.execPath, 'app.cjs');
  const objective = { goal: 'cpu', slowdown: 0 };
  assert.deepEqual(first.attempt.objective, objective);
  const resume = ['--session', first.session, '--native', '--json'];
  const search = invoke('optimize', ...resume, '--limit', '1');
  assert.deepEqual(search.objective, objective);
  assert.equal(search.search.goal, 'cpu');
  assert.equal(search.search.slowdown, 0);
  const inherited = invoke('go', ...resume);
  assert.deepEqual(inherited.attempt.objective, objective);
  const switched = invoke('go', ...resume, '--goal', 'speed');
  assert.deepEqual(switched.objective, { goal: 'speed' });
  assert.deepEqual(switched.attempt.objective, { goal: 'speed' });
});

test(
  'real MCP client measures, detects retention and verifies peak memory on the same project in a private copy',
  { timeout: 360000 },
  async (t) => {
    const { root, env, run } = fixture(t);
    for (const name of ['v4-memory', 'v4-leaks'])
      cpSync(resolve('examples', name), root, { recursive: true });
    const original = readFileSync(join(root, 'energy.mjs'));
    const client = new Client({ name: 'resources-test', version: '1' });
    t.after(() => client.close());
    await client.connect(
      new StdioClientTransport({ command: process.execPath, args: [cli, 'mcp', '--cwd', root], env }),
    );
    const list = (await client.listTools()).tools;
    const legacy = new Client({ name: 'resources-compatibility', version: '1' });
    t.after(() => legacy.close());
    await legacy.connect(
      new StdioClientTransport({
        command: process.execPath,
        args: [cli, 'mcp', '--cwd', root, '--legacy-tools'],
        env,
      }),
    );
    const originalNames = (await legacy.listTools()).tools;
    const groups = { go: 'optimize', leaks: 'resources', investigate: 'guard' };
    const measures = ['speed', 'memory', 'cpu', 'gpu', 'vram'];
    for (const name of [
      'go',
      'prepare',
      'optimize',
      'verify',
      'guard',
      'investigate',
      'leaks',
      'resources',
    ]) {
      const owner = groups[name] ?? name;
      const grouped = list.find((x) => x.name === 'fast_' + owner);
      assert.ok(grouped, name);
      assert.equal(grouped.annotations.readOnlyHint, false, name);
      if (groups[name]) assert.ok(grouped.inputSchema.properties.action.enum.includes(name));
      const tool = originalNames.find((x) => x.name === 'fast_' + name);
      assert.ok(tool, name);
      assert.equal(tool.annotations.readOnlyHint, false, name);
      const { properties: fields, required = [] } = tool.inputSchema;
      const git = name === 'guard' || name === 'investigate';
      const optimize = ['go', 'prepare', 'optimize', 'verify'].includes(name);
      const goals = git
        ? measures
        : optimize
          ? [...measures, 'balanced', ...(name === 'optimize' ? ['size', 'cost'] : [])]
          : undefined;
      assert.deepEqual(fields.goal?.enum?.toSorted(), goals?.toSorted(), name);
      assert.equal(fields.goal?.type, goals ? 'string' : undefined, name);
      for (const key of ['growth', 'slowdown']) {
        const supported = git || (optimize && key === 'slowdown');
        assert.equal(fields[key]?.type, supported ? 'number' : undefined, name + ' ' + key);
        assert.equal(fields[key]?.minimum, supported ? 0 : undefined, name + ' ' + key);
      }
      assert.equal(fields.resident?.type, name === 'leaks' ? 'boolean' : undefined, name);
      for (const field of ['resident', 'goal', 'growth', 'slowdown']) {
        if (fields[field])
          assert.equal(grouped.inputSchema.properties[field].type, fields[field].type, field);
      }
      assert.ok(!required.some((k) => ['goal', 'growth', 'slowdown', 'resident'].includes(k)), name);
    }
    const call = async (name, args = {}) => {
      const v = await client.callTool({ name, arguments: { compact: true, ...args } }, undefined, {
        timeout: 180000,
      });
      assert.ok(!v.isError, JSON.stringify(v.content));
      return v.structuredContent;
    };
    assert.equal((await call('fast_inspect')).project.leaks, 'fast-leaks.json');
    const res = await call('fast_resources', { runs: 3, maxMemory: '1B', maxTime: '60s' });
    assert.equal(res.outcome, 'rejected');
    assert.equal(res.resources.limits.status, 'exceeded');
    assert.equal(res.resources.limits.checks[1].above, 3);
    assert.equal(res.resources.runs, 3);
    assert.ok(res.resources.metrics.memory.median > 0);
    assert.equal(res.resources.metrics.memory.samples, undefined);
    if (process.platform === 'win32') {
      assert.ok(res.resources.metrics.resident.median > 0);
      assert.match(res.resources.scope.resident, /direct process only/);
      assert.equal(res.resources.metrics.resident.samples, undefined);
    } else assert.equal(res.resources.metrics.resident, null);
    const leak = await call('fast_resources', { action: 'leaks' });
    assert.equal(leak.leaks.status, 'growth');
    assert.equal(leak.leaks.passes.length, 2);
    assert.equal(leak.leaks.passes[0].checkpoints, undefined);
    const search = await call('fast_optimize', {
      goal: 'memory',
      maxMemory: '4GiB',
      runs: 5,
      budget: 150,
      mode: 'native',
      limit: 1,
      // Room for a busy machine: this is about the tools, not about how small a slowdown can be proven.
      slowdown: 0.5,
    });
    const candidate = search.attempts.find((a) => a.id === search.winner);
    assert.ok(candidate, JSON.stringify(search.attempts.map((x) => [x.status, x.reason])));
    assert.equal(candidate.status, 'keep');
    assert.equal(candidate.timing.limits.status, 'pass');
    if (process.platform === 'win32') {
      const direct = candidate.timing.resources.resident;
      assert.ok(direct.before > 0 && direct.after > 0);
      assert.equal(direct.samples, undefined);
      assert.equal(candidate.timing.memoryRatio, candidate.timing.resources.memory.ratio);
    } else assert.equal(candidate.timing.resources.resident, null);
    assert.ok(candidate.timing.resources.memory.saving > 0.15);
    assert.equal(candidate.timing.maxSlowdown, 0.5);
    assert.equal(candidate.timing.resources.memory.samples, undefined);
    assert.match(
      (await call('fast_status', { action: 'diff', session: search.session })).diff,
      /energy.mjs/,
    );
    assert.deepEqual(readFileSync(join(root, 'energy.mjs')), original);
    const studio = (await call('fast_report', { action: 'studio' })).studio;
    assert.equal(studio.checks, 2);
    assert.equal(studio.verified, 1);
    const page = readFileSync(studio.path, 'utf8');
    assert.match(page, /"series":/);
    assert.match(page, /"selected":true/);

    const { session } = search;
    const objective = { goal: 'memory', slowdown: 0.5, maxMemory: '4GiB' };
    assert.deepEqual(search.objective, objective);
    assert.deepEqual(candidate.objective, objective);
    // A fresh prepared trial inherits the active goal. CLI percentages must
    // round-trip to MCP fractions, even when replacing a prior winner.
    const inherited = await call('fast_prepare', { session, mode: 'native' });
    assert.deepEqual(inherited.attempt.objective, objective);
    assert.equal(inherited.winner, candidate.id);
    const tighter = run(
      'prepare',
      '--session',
      session,
      '--native',
      '--goal',
      'memory',
      '--max-slowdown',
      '2',
      '--json',
    );
    assert.equal(tighter.status, 0, tighter.stderr + tighter.stdout);
    const updated = JSON.parse(tighter.stdout);
    assert.deepEqual(updated.objective, { goal: 'memory', slowdown: 0.02, maxMemory: '4GiB' });
    assert.equal(updated.winner, undefined);
    const resumed = await call('fast_status', { session });
    assert.deepEqual(resumed.objective, updated.objective);
    assert.equal(resumed.winner, undefined);
    assert.equal(resumed.search, undefined);
    const speed = await call('fast_prepare', { session, mode: 'native', goal: 'speed' });
    assert.deepEqual(speed.attempt.objective, { goal: 'speed', maxMemory: '4GiB' });
    assert.equal(speed.winner, undefined);
    const old = await call('fast_status', { action: 'diff', session, attempt: candidate.id });
    assert.equal(old.winner, undefined);
    assert.ok(!old.actions.some((a) => a.command === 'apply'));
    // Verifying an older attempt without an override restores its own goal.
    const checked = await call('fast_verify', { session, attempt: candidate.id, runs: 5 });
    assert.deepEqual(checked.objective, objective);
    assert.deepEqual(checked.attempt.objective, objective);
    assert.equal(checked.attempt.result.timing.goal, 'memory');
    assert.equal(checked.attempt.result.timing.maxSlowdown, 0.5);
    assert.equal(checked.attempt.previous.at(-1).timing.goal, 'memory');
    assert.deepEqual(readFileSync(join(root, 'energy.mjs')), original);
  },
);
