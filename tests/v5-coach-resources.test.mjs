import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { parse } from 'yaml';

const skills = ['fast-anything', 'fast-optimize', 'fast-profile', 'fast-resources', 'fast-verify'];
test('compact inventory supports precise language lookups without shipping every driver example', async (t) => {
  const c = await connect(t);
  const query = async (args) =>
    (await c.callTool({ name: 'fast_inspect', arguments: { action: 'languages', ...args } }))
      .structuredContent;
  const all = await query({}),
    compact = await query({ compact: true });
  assert.deepEqual(compact.support, all.support);
  assert.equal(compact.languageCount, all.languageSupport.length);
  assert.ok(JSON.stringify(compact).length < JSON.stringify(all).length / 4);
  const rust = await query({ compact: true, language: 'rust' });
  assert.equal(rust.languageSupport.length, 1);
  assert.deepEqual(
    rust.languageSupport[0],
    all.languageSupport.find((l) => l.language === 'rust'),
  );
  assert.ok(rust.languageSupport[0].onPath);
});
async function connect(t, legacy = false) {
  const box = mkdtempSync(join(tmpdir(), 'fa-coach-'));
  const project = join(box, 'repo');
  mkdirSync(join(project, 'skills', 'fast-profile'), { recursive: true });
  writeFileSync(join(project, 'skills', 'fast-profile', 'SKILL.md'), 'DO NOT SERVE THIS');
  writeFileSync(
    join(project, 'package.json'),
    JSON.stringify({ name: 'demo', scripts: { bench: 'node bad.mjs' } }),
  );
  writeFileSync(join(project, 'bad.mjs'), 'throw new Error("never execute")');
  const client = new Client({ name: 'coach-test', version: '1' });
  t.after(async () => {
    try {
      await client.close();
    } finally {
      rmSync(box, { recursive: true, force: true, maxRetries: 4 });
    }
  });
  await client.connect(
    new StdioClientTransport({
      command: process.execPath,
      args: [resolve('dist/cli.js'), 'mcp', '--cwd', project, ...(legacy ? ['--legacy-tools'] : [])],
      env: { ...process.env, FAST_ANYTHING_HOME: join(box, 'vault') },
      stderr: 'ignore',
    }),
  );
  return client;
}

test('every skill and linked topic resolves to shipped bytes regardless of the project', async (t) => {
  const client = await connect(t);
  const { resources } = await client.listResources();
  const uris = new Set(resources.map((x) => x.uri));
  assert.equal(uris.size, resources.length);
  assert.deepEqual(
    readdirSync('skills')
      .filter((name) => name.startsWith('fast-'))
      .sort(),
    skills,
  );
  const expected = [];
  for (const skill of skills) {
    const root = join('skills', skill);
    const meta = parse(readFileSync(join(root, 'agents', 'openai.yaml'), 'utf8')).interface;
    assert.ok(meta.default_prompt.includes('$' + skill));
    const base = 'fast-anything://skills/' + skill + '/';
    for (const name of [
      'SKILL.md',
      ...readdirSync(join(root, 'references')).map((x) => 'references/' + x),
    ]) {
      const uri = base + name;
      expected.push(uri);
      const { contents } = await client.readResource({ uri });
      assert.equal(contents.length, 1);
      assert.equal(contents[0].text, readFileSync(join(root, name), 'utf8'));
      assert.equal(contents[0].mimeType, 'text/markdown');
      for (const [, link] of contents[0].text.matchAll(/\]\((references\/[^)]+)\)/g))
        assert.ok(uris.has(new URL(link, uri).href));
    }
  }
  assert.deepEqual([...uris].sort(), expected.sort());
  for (const path of ['../package.json', 'SKILL.md?file=secret', 'references/unknown.md', '%2e%2e/.env'])
    await assert.rejects(client.readResource({ uri: 'fast-anything://skills/fast-profile/' + path }));
});

for (const legacy of [false, true])
  test(
    'read-only discovery and recovery use the advertised ' + (legacy ? 'legacy' : 'default') + ' tools',
    async (t) => {
      const client = await connect(t, legacy);
      const { tools } = await client.listTools();
      assert.equal(tools.length, legacy ? 24 : 15);
      if (!legacy) {
        assert.ok(Buffer.byteLength(JSON.stringify(tools)) < 21500);
        for (const {
          name,
          inputSchema: { properties: fields },
          description,
        } of tools) {
          if (fields.workload) {
            for (const term of ['argv', 'no shell', 'fast.toml', 'package.json', 'workspace'])
              assert.ok(description.split('\n')[0].includes(term), name + ' lost ' + term);
          }
          if (fields.maxMemory) assert.match(description, /ms\/s.*bytes/, name);
          if (fields.gain) assert.match(description, /gain.*slowdown.*0\.05 = 5%/, name);
        }
        const verify = tools.find((t) => t.name === 'fast_verify');
        assert.match(verify.description, /session.*whole:true.*edits.*session.*attempt/);
        assert.match(verify.inputSchema.properties.confirm.description, /every winner.*session/);
      }
      const ask = async (name, args = {}) =>
        client.callTool({ name, arguments: { compact: true, ...args } });
      const inspect = (await ask('fast_inspect')).structuredContent;
      assert.equal(inspect.coach.skill, 'fast-anything');
      const scan = inspect.actions[inspect.coach.next];
      assert.equal(scan.tool, 'fast_scan');
      assert.equal(scan.args.script, 'bench');
      const missing = await ask('fast_status', { session: 'gone' });
      assert.ok(missing.isError);
      const action = missing.structuredContent.actions[0];
      assert.equal(action.effect, 'read');
      assert.ok(tools.some((t) => t.name === action.tool));
      const history = await ask(action.tool, action.args);
      assert.equal(history.structuredContent.action, 'history');
      assert.deepEqual(history.structuredContent.history, []);
      assert.equal(
        history.structuredContent.actions[history.structuredContent.coach.next].tool,
        'fast_inspect',
      );
    },
  );
