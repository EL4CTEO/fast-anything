import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/sdk/validation/ajv';
import { guide } from '../dist/guidance.js';
import { mapMcpActions } from '../dist/mcp-routes.js';

// Every suggested action must be accepted by the tool it names.
export async function catalog(t) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'fa tools ')));
  const project = join(dir, 'project');
  mkdirSync(project);
  const client = new Client({ name: 'actions-test', version: '1.0.0' });
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [resolve('dist/cli.js'), 'mcp', '--cwd', project],
    env: { ...process.env, FAST_ANYTHING_HOME: join(dir, 'outside') },
    stderr: 'ignore',
  });
  t.after(async () => {
    await client.close();
    rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  });
  await client.connect(transport);
  const { tools } = await client.listTools();
  const validator = new AjvJsonSchemaValidator();
  return (view) => {
    const mapped = mapMcpActions(guide(view));
    for (const item of mapped.actions ?? []) {
      const tool = tools.find((x) => x.name === item.tool);
      assert.ok(tool, 'unknown tool ' + item.tool);
      const check = validator.getValidator(tool.inputSchema)(item.args);
      assert.ok(
        check.valid,
        item.title + ' → ' + item.tool + ' ' + JSON.stringify(item.args) + ' ' + check.errorMessage,
      );
    }
    return mapped;
  };
}
