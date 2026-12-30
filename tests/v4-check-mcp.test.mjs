import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, mkdirSync, rmSync, writeFileSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

async function server(t) {
  const box = mkdtempSync(join(tmpdir(), 'fa check mcp '));
  const root = join(box, 'sample project');
  mkdirSync(root);
  const home = join(box, 'sessions');
  const client = new Client({ name: 'checks-mcp', version: '1' });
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
      args: [resolve('dist/cli.js'), 'mcp', '--cwd', root],
      env: { ...process.env, FAST_ANYTHING_HOME: home },
    }),
  );
  const request = (name, args = {}) => client.callTool({ name, arguments: args });
  const read = async (name, args = {}) => {
    const result = await request(name, { compact: true, ...args });
    assert.ok(!result.isError, JSON.stringify(result.content));
    assert.deepEqual(result.structuredContent, JSON.parse(result.content[0].text));
    return result.structuredContent;
  };
  return { root, home, client, read, request };
}
test('MCP discovers, previews and pins a size plan, even when reusing the tool after a file changes', async (t) => {
  const { root, home, client, request, read } = await server(t);
  const tools = (await client.listTools()).tools;
  const tool = tools.find((t) => t.name === 'fast_check');
  assert.equal(tool.annotations.readOnlyHint, false);
  assert.equal(tool.annotations.destructiveHint, false);
  assert.equal(tool.inputSchema.additionalProperties, false);
  assert.equal(tool.inputSchema.properties.dryRun.type, 'boolean');
  const file = join(root, 'fast-checks.json');
  const artifact = join(root, 'app.bin');
  const src = JSON.stringify({
    schema: 1,
    checks: [
      { kind: 'size', id: 'output', artifact: 'app.bin', maxBytes: 4 },
      { kind: 'resources', id: 'runtime', argv: ['node', 'run.mjs'], maxTime: '1s' },
    ],
  });
  writeFileSync(file, src);
  writeFileSync(artifact, 'data');
  writeFileSync(join(root, 'run.mjs'), "throw new Error('Unselected project command ran.')");
  const inspect = await read('fast_inspect');
  assert.equal(inspect.checkPlan, 'fast-checks.json');
  const preview = inspect.actions.find((a) => a.tool === 'fast_check');
  assert.deepEqual(preview.args, { dryRun: true, compact: true });
  assert.equal(preview.effect, 'read');
  const all = await read(preview.tool, preview.args);
  assert.equal(all.check.runsCode, true);
  assert.deepEqual(all.check.results[1].config.argv, ['node', 'run.mjs']);
  assert.equal(all.message, undefined);
  const selection = await read('fast_check', { dryRun: true, only: 'output' });
  const next = selection.actions[0];
  assert.equal(next.args.planHash, createHash('sha256').update(src).digest('hex'));
  assert.equal(next.args.only, 'output');
  assert.equal(selection.check.runsCode, false);
  assert.equal(selection.check.exitCode, 0);
  assert.equal(existsSync(home), false);
  const accepted = await read(next.tool, next.args);
  assert.equal(accepted.outcome, 'ok');
  assert.equal(accepted.check.status, 'pass');
  assert.deepEqual(accepted.check.results[0].size, { actual: 4, limit: 4 });
  writeFileSync(artifact, 'abcde');
  const over = await read(next.tool, next.args);
  assert.equal(over.outcome, 'rejected');
  assert.equal(over.check.exitCode, 3);
  assert.equal(over.actions[0].args.dryRun, true);
  writeFileSync(file, src + '\n');
  const stale = await request(next.tool, next.args);
  assert.equal(stale.isError, true);
  assert.equal(stale.structuredContent.code, 'check_plan_changed');
  const wrong = await request('fast_check', { only: 'unknown', dryRun: true });
  assert.equal(wrong.isError, true);
  assert.equal(wrong.structuredContent.code, 'check_plan_invalid');
  assert.equal(existsSync(home), false);
  assert.equal(readFileSync(artifact, 'utf8'), 'abcde');
});

test('MCP rejects unknown fields before running project code and never accepts a misspelled preview flag', async (t) => {
  const { root, home, request } = await server(t);
  writeFileSync(
    join(root, 'fast-checks.json'),
    JSON.stringify({
      schema: 1,
      checks: [{ kind: 'resources', id: 'runtime', argv: ['node', 'run.mjs'], maxTime: '2s', runs: 3 }],
    }),
  );
  writeFileSync(join(root, 'run.mjs'), "throw new Error('A project command ran unexpectedly.')");
  for (const [name, input] of [
    ['fast_check', { dryrun: true }],
    ['fast_check', { only: 'runtime', apply: true }],
    ['fast_apply', { dryRun: true }],
    ['fast_resources', { dryRun: true }],
  ]) {
    const res = await request(name, input);
    assert.equal(res.isError, true);
    assert.match(
      JSON.stringify(res.content),
      /unrecognized|unexpected|invalid.arguments|invalid.params|additional propert/i,
    );
  }
  assert.equal(existsSync(home), false);
});
