import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { action, fractionFromPercent } from '../dist/commands.js';

test('decimal percentages round once, with the same optional point and percent sign', () => {
  for (const [text, expected] of [
    ['0%', 0],
    ['.5', 0.005],
    ['1.', 0.01],
    ['01.1%', 0.011],
    ['1.3', 0.013],
    ['2.9%', 0.029],
    ['7', 0.07],
    ['12.375%', 0.12375],
    ['100', 1],
    ['1234.56', 12.3456],
  ])
    assert.equal(fractionFromPercent(text), expected, text);
  for (const text of [
    '',
    '.',
    '%',
    '1%%',
    '-1',
    '+2',
    '1e-2',
    '3,5',
    ' 4',
    '4 ',
    'NaN',
    'Infinity',
    '0.' + '0'.repeat(350) + '1',
    '9'.repeat(400),
  ])
    assert.equal(fractionFromPercent(text), undefined, text);
});

test('CLI continuations preserve all three MCP fractions, including previously saved thresholds', () => {
  const check = (key, flag, value) => {
    const step = action(key === 'gain' ? 'optimize' : 'guard', 'Measure', { [key]: value });
    const text = step.argv.at(-1);
    assert.equal(step.argv.at(-2), flag);
    assert.match(text, /^(?:0|[1-9]\d*)(?:\.\d+)?$/);
    assert.equal(fractionFromPercent(text), value);
    assert.equal(step.args[key], value);
  };
  const values = [Number.MIN_VALUE, 1e-300, 1e-10, 1 / 3, 0.9999999999999999];
  for (let i = 0; i < 1000; i++) values.push(i / 1000, i / 10 / 100);
  for (const x of values) check('gain', '--gain', x);
  for (const x of [...values, 1, 1.005, 1e22, Number.MAX_VALUE]) {
    check('slowdown', '--max-slowdown', x);
    check('growth', '--max-growth', x);
  }
  assert.equal(action('optimize', 'Measure', { gain: 0.07 }).argv.at(-1), '7');
  assert.equal(action('optimize', 'Measure', { gain: 0.013 }).argv.at(-1), '1.3');
  const previous = 1.1 / 100;
  assert.notEqual(previous, 0.011);
  assert.equal(action('optimize', 'Measure', { gain: previous }).argv.at(-1), '1.1000000000000001');
});

test(
  'a plan from either CLI or MCP prepares the same decimal objective through the other interface',
  { timeout: 120_000 },
  async (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fa percent '));
    const root = join(box, 'project');
    const env = { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') };
    const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
    const client = new Client({ name: 'percent-test', version: '1' });
    t.after(async () => {
      try {
        await client.close();
      } finally {
        rmSync(box, { recursive: true, force: true, maxRetries: 5 });
      }
    });
    mkdirSync(root);
    writeFileSync(join(root, 'lib.mjs'), 'export function answer() { return 42; }\n');
    writeFileSync(join(root, 'bench.mjs'), "import {answer} from './lib.mjs'; console.log(answer());\n");
    await client.connect(
      new StdioClientTransport({ command: process.execPath, args: [cli, 'mcp', '--cwd', root], env }),
    );
    const mcp = async (name, args) => {
      const result = await client.callTool({ name, arguments: args });
      assert.equal(result.isError, false, JSON.stringify(result.content));
      return result.structuredContent;
    };
    const run = ([exe, ...args]) =>
      JSON.parse(execFileSync(exe, args, { cwd: root, env, encoding: 'utf8' }));
    const { session } = await mcp('fast_scan', { whole: true, argv: [process.execPath, 'bench.mjs'] });
    const fromMcp = { goal: 'memory', gain: 0.013, slowdown: 0.011 };
    const plan = await mcp('fast_plan', { session, mode: 'native', focus: 'lib.mjs', ...fromMcp });
    const prepare = plan.actions.find((a) => a.command === 'prepare');
    const staged = run(prepare.argv);
    assert.deepEqual(staged.attempt.objective, fromMcp);
    assert.deepEqual((await mcp('fast_status', { session })).objective, fromMcp);
    const other = run([
      process.execPath,
      cli,
      'plan',
      '--json',
      '--session',
      session,
      '--native',
      '--focus',
      'lib.mjs',
      '--goal',
      'memory',
      '--gain',
      '1.1%',
      '--max-slowdown',
      '001.3',
    ]);
    const fromCli = { goal: 'memory', gain: 0.011, slowdown: 0.013 };
    assert.deepEqual(other.objective, fromCli);
    const next = other.actions.find((a) => a.command === 'prepare');
    const saved = await mcp(next.tool, next.args);
    assert.deepEqual(saved.attempt.objective, fromCli);
    assert.deepEqual(
      run([process.execPath, cli, 'status', '--json', '--session', session]).objective,
      fromCli,
    );
  },
);
