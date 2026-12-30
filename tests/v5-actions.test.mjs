import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/sdk/validation/ajv';
import { forProject } from '../dist/commands.js';
import { guide } from '../dist/guidance.js';
import { mapMcpActions } from '../dist/mcp-routes.js';

// An agent is told it can pass a suggested action's `args` straight to the tool it names. These
// tests hold the suggestions to the schemas the server publishes, instead of to what the code means.

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const validator = new AjvJsonSchemaValidator();

async function connect(t, { legacy = false, nested = false } = {}) {
  const box = mkdtempSync(join(tmpdir(), 'fa actions '));
  const root = join(box, 'project');
  mkdirSync(root);
  // `nested` puts the saved data inside the folder the server works in
  const home = join(nested ? root : box, 'saved');
  writeFileSync(join(root, 'package.json'), '{"name":"actions","type":"module"}');
  writeFileSync(
    join(root, 'work.mjs'),
    'function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }\nlet s = 0;\nfor (let i = 0; i < 8; i++) s += fib(32);\nconsole.log(s);\n',
  );
  writeFileSync(
    join(root, 'grow.mjs'),
    'const n = Number(process.argv[2]);\nfunction work(k) { let s = 0; for (let i = 0; i < k; i++) for (let j = 0; j < 40; j++) s += i ^ j; return s; }\nconsole.log(work(n));\n',
  );
  const client = new Client({ name: 'actions-test', version: '1' });
  t.after(async () => {
    try {
      await client.close();
    } finally {
      rmSync(box, { recursive: true, force: true, maxRetries: 5 });
    }
  });
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [cli, 'mcp', '--cwd', root, ...(legacy ? ['--legacy-tools'] : [])],
      env: { ...process.env, FAST_ANYTHING_HOME: home },
    }),
  );
  const tools = (await client.listTools()).tools;
  const call = async (name, args) => {
    const result = await client.callTool({ name, arguments: args });
    assert.equal(result.isError, false, name + ' ' + JSON.stringify(result.content));
    return result.structuredContent;
  };
  return { client, tools, call, root, home };
}

// What the tool would accept, by the JSON Schema it published.
function accepted(tools, next) {
  const tool = tools.find((item) => item.name === next.tool);
  assert.ok(tool, 'the suggested tool ' + next.tool + ' is not in the catalog');
  const check = validator.getValidator(tool.inputSchema)(next.args);
  assert.ok(
    check.valid,
    next.title + ' -> ' + next.tool + ' ' + JSON.stringify(next.args) + ': ' + check.errorMessage,
  );
}
const everyAction = (tools, view, minimum = 1) => {
  assert.ok(view.actions.length >= minimum, JSON.stringify(view.actions));
  for (const next of view.actions) {
    accepted(tools, next);
    // an array stays an array: a command is never one string
    if ('argv' in next.args) assert.ok(Array.isArray(next.args.argv), JSON.stringify(next.args));
  }
};

test('the actions that scan, compare, scale and noise suggest are valid arguments for the tools they name', async (t) => {
  const { tools, call } = await connect(t);
  const command = ['node', 'work.mjs'];
  const first = await call('fast_scan', { argv: command });
  everyAction(tools, first, 2);
  const again = await call('fast_scan', { argv: command, compact: true });
  everyAction(tools, again, 2);
  // compare reads the two scans and offers a guarded run of the same command as an array
  const compared = await call('fast_status', { action: 'compare', compact: true });
  everyAction(tools, compared);
  const guard = compared.actions.find((item) => item.tool === 'fast_guard');
  assert.deepEqual(guard.args.argv, command);
  // noise: the follow-up measures the same command, again as an array
  const noise = await call('fast_resources', {
    action: 'noise',
    argv: command,
    noiseRounds: 8,
    compact: true,
  });
  everyAction(tools, noise);
  assert.deepEqual(noise.actions.find((item) => item.tool === 'fast_scan').args.argv, command);
  // noise can take a saved session, and the actions it gives stay valid
  const fromSession = await call('fast_resources', {
    action: 'noise',
    session: again.session,
    noiseRounds: 8,
    compact: true,
  });
  everyAction(tools, fromSession);
  // scale: the next scan names the largest size inside an array
  const scale = await call('fast_scan', {
    action: 'scale',
    argv: ['node', 'grow.mjs', '{n}'],
    sizes: [4000, 8000, 16000, 32000],
    compact: true,
  });
  everyAction(tools, scale);
  assert.deepEqual(scale.actions.find((item) => item.tool === 'fast_scan').args.argv, [
    'node',
    'grow.mjs',
    '32000',
  ]);
});

const timing = {
  goal: 'speed',
  low: 1.003,
  high: 1.3,
  noise: 0.149,
  minGain: 0.03,
  speedup: 1.12,
  samples: { base: Array(21).fill(0.388), candidate: Array(21).fill(0.34) },
};
const attempt = (result) => ({
  id: 'a1',
  focus: { file: 'work.mjs', name: 'fib', line: 1 },
  choice: { language: 'javascript', strategy: 'cache' },
  result,
});

test('the actions of a kept and of an inconclusive verification are valid arguments too', async (t) => {
  const { tools, root } = await connect(t);
  const session = 'mxw7-abcdef12';
  const machine = (view) => mapMcpActions(forProject(guide(view), root, true));
  const kept = attempt({
    status: 'keep',
    reason: 'verified',
    timing: { ...timing, low: 1.2, speedup: 1.4 },
  });
  const winner = machine({ action: 'verify', session, attempt: kept, attempts: [kept], winner: 'a1' });
  assert.equal(winner.outcome, 'verified');
  assert.deepEqual(
    winner.actions.map((item) => item.command),
    ['diff', 'report'],
  );
  everyAction(tools, winner);
  const unsure = attempt({
    status: 'inconclusive',
    reason: 'gain did not clear noise and minimum gain',
    timing,
  });
  const inconclusive = machine({ action: 'verify', session, attempt: unsure, attempts: [unsure] });
  assert.equal(inconclusive.outcome, 'inconclusive');
  assert.ok(inconclusive.actions.some((item) => item.command === 'noise'));
  everyAction(tools, inconclusive, 3);
  // a rejected trial offers a retry of the same trial
  const rejected = attempt({ status: 'rejected', reason: 'the output changed' });
  everyAction(tools, machine({ action: 'verify', session, attempt: rejected, attempts: [rejected] }), 2);
  // an interrupted apply or undo: undo finds the attempt itself, and fast_undo takes no attempt
  const interrupted = machine({
    action: 'status',
    session,
    delivery: { attempt: 'a1', patch: 'p', operation: 'apply' },
  });
  const undo = interrupted.actions.find((item) => item.command === 'undo');
  assert.deepEqual(undo.args, { session });
  everyAction(tools, interrupted);
});

test('calls that were never recorded are not retried: the whole command is offered, with the reason', async (t) => {
  const { tools, root } = await connect(t);
  const session = 'mxw7-abcdef12';
  const reason =
    "no replayable calls were recorded for moment.js::createUTC. Choose a function exercised by the workload, or scan with --whole to compare the entire command. The scan could not watch it: it is not a top-level name and not found among the module's exports.";
  const trial = attempt({ status: 'inconclusive', reason });
  const view = (extra = {}) =>
    mapMcpActions(
      forProject(
        guide({ action: 'verify', session, attempt: trial, attempts: [trial], ...extra }),
        root,
        true,
      ),
    );
  const driven = view({ rerun: { argv: ['node', 'fa-workload.mjs'] } });
  assert.equal(driven.outcome, 'inconclusive');
  assert.ok(!driven.actions.some((item) => item.command === 'verify'), 'a retry cannot record the calls');
  const whole = driven.actions[0];
  assert.equal(whole.command, 'scan');
  assert.deepEqual(whole.args, { argv: ['node', 'fa-workload.mjs'], whole: true });
  assert.ok(
    whole.argv.includes('--whole') && whole.argv.at(-1) === 'fa-workload.mjs',
    whole.argv.join(' '),
  );
  assert.deepEqual(
    driven.actions.map((item) => item.command),
    ['scan', 'status', 'report'],
  );
  everyAction(tools, driven, 3);
  assert.match(driven.summary, /not a top-level name and not found among the module's exports/);
  // a named workload or a script comes back the way it was chosen
  assert.deepEqual(view({ rerun: { workload: 'benchmark' } }).actions[0].args, {
    workload: 'benchmark',
    whole: true,
  });
  assert.deepEqual(view({ rerun: { script: 'bench', workspace: 'packages/a' } }).actions[0].args, {
    script: 'bench',
    workspace: 'packages/a',
    whole: true,
  });
  // a service scenario is always measured whole and cannot be combined with a command
  assert.deepEqual(view({ scenario: 'fast-service.json' }).actions[0].args, {
    scenario: 'fast-service.json',
  });
  // when the session's command is unknown there is still something else to do
  assert.deepEqual(
    view().actions.map((item) => item.command),
    ['status', 'plan', 'report'],
  );
  everyAction(tools, view(), 3);
  // any other reason keeps the retry
  const other = attempt({ status: 'inconclusive', reason: 'unstable or unavailable original output' });
  assert.equal(
    guide({ action: 'verify', session, attempt: other, attempts: [other] }).actions[0].command,
    'verify',
  );
});

test('legacy mode never names a tool its catalog lacks', async (t) => {
  const { tools, root } = await connect(t, { legacy: true });
  assert.equal(tools.length, 24);
  assert.ok(!tools.some((item) => /noise|compare|scale/.test(item.name)));
  const session = 'mxw7-abcdef12';
  const unsure = attempt({
    status: 'inconclusive',
    reason: 'gain did not clear noise and minimum gain',
    timing,
  });
  const view = mapMcpActions(
    forProject(guide({ action: 'verify', session, attempt: unsure, attempts: [unsure] }), root, true, true),
    true,
  );
  assert.ok(view.actions.length >= 2);
  assert.ok(!view.actions.some((item) => item.command === 'noise'));
  everyAction(tools, view);
});

test('doctor and languages work through the server when its folder contains the saved data', async (t) => {
  const { call } = await connect(t, { nested: true });
  assert.equal((await call('fast_inspect', { action: 'doctor', compact: true })).action, 'doctor');
  assert.equal((await call('fast_inspect', { action: 'languages', language: 'js' })).action, 'languages');
  const history = await connect(t, { nested: true });
  const failed = await history.client.callTool({ name: 'fast_status', arguments: { action: 'history' } });
  assert.equal(failed.isError, true);
  assert.match(failed.content[0].text, /keeps its saved data in .*saved.*FAST_ANYTHING_HOME/);
});
