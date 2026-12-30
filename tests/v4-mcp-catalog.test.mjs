import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import {
  readFileSync,
  readdirSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { options } from '../dist/model.js';
import { helpData } from '../dist/help.js';
import { action } from '../dist/commands.js';
import { mapMcpActions } from '../dist/mcp-routes.js';

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const groups = {
  inspect: ['doctor', 'languages'],
  status: ['context', 'history', 'diff'],
  resources: ['service', 'leaks'],
  guard: ['investigate'],
  optimize: ['go'],
  report: ['studio'],
};
// Actions added after the original 24 tool names (compare, noise, scale). Only the default
// catalog groups them, inside their owner; legacy mode never lists them, because they are not
// names of their own.
const added = { status: ['compare'], resources: ['noise'], scan: ['scale'] };
const single = ['check', 'size', 'scan', 'plan', 'prepare', 'verify', 'apply', 'undo'];
const primary = [...Object.keys(groups), ...single];
const aliases = Object.values(groups).flat();
const newer = Object.values(added).flat();
const owner = (command) =>
  [...Object.keys(groups), ...Object.keys(added)].find((tool) =>
    [...(groups[tool] ?? []), ...(added[tool] ?? [])].includes(command),
  );
const hash = 'a'.repeat(64);

async function connect(t, legacy = false) {
  const box = mkdtempSync(join(tmpdir(), 'fa mcp catalog '));
  const root = join(box, 'demo project');
  const home = join(box, 'vault');
  mkdirSync(root);
  for (const file of ['fast-service.json', 'fast-leaks.json', 'asset.json'])
    writeFileSync(join(root, file), '{}');
  const client = new Client({ name: 'catalog-test', version: '1' });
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
  const call = (name, args = {}, options) =>
    client.callTool({ name: 'fast_' + name, arguments: args }, undefined, options);
  const read = async (name, args, options) => {
    const result = await call(name, args, options);
    assert.equal(result.isError, false, JSON.stringify(result.content));
    assert.deepEqual(result.structuredContent, JSON.parse(result.content[0].text));
    assert.equal(result.structuredContent.schema, 1);
    return result.structuredContent;
  };
  const invalid = async (name, args) => {
    const result = await call(name, args);
    assert.equal(result.isError, true, name + ' ' + JSON.stringify(args));
    assert.match(result.content[0].text, /invalid arguments/i);
  };
  return { client, home, call, read, invalid };
}

test('whole verification advertises the port build boundary and rejects invalid requests before opening a session', async (t) => {
  const { client, call } = await connect(t);
  const { tools } = await client.listTools();
  const { description, inputSchema } = tools.find(({ name }) => name === 'fast_verify');
  assert.match(description, /\[checks\]\.build.*fresh fast_scan/);
  assert.match(inputSchema.properties.build.description, /existing port attempt/);
  assert.deepEqual(inputSchema.allOf[0].then, {
    required: ['session', 'edits'],
    not: { anyOf: [{ required: ['attempt'] }, { required: ['build'] }] },
  });
  const args = {
    session: 'no-such-session',
    whole: true,
    edits: [{ file: 'src/app.c', oldText: 'return 1;', newText: 'return 2;' }],
  };
  const denied = await call('verify', { ...args, build: ['make'] });
  assert.equal(denied.isError, true);
  assert.equal(denied.structuredContent.code, 'port_build_only');
  assert.match(denied.structuredContent.hint, /\[checks\].*fast\.toml.*fast_scan/);
  assert.deepEqual(denied.structuredContent.actions, [
    {
      effect: 'read',
      tool: 'fast_inspect',
      title: 'Review the workload before updating checks.build and rescanning',
      args: { compact: true },
    },
  ]);
  const mixed = await call('verify', { ...args, attempt: 'a1' });
  assert.equal(mixed.structuredContent.code, 'invalid_verify_request');
  assert.equal(mixed.structuredContent.actions[0].args.session, args.session);
  const valid = await call('verify', args);
  assert.equal(valid.structuredContent.code, 'session_missing');
});

for (const legacy of [false, true]) {
  test(
    (legacy ? 'legacy' : 'default') + ' catalog has strict object schemas and safe annotations',
    async (t) => {
      const { client } = await connect(t, legacy);
      const tools = (await client.listTools()).tools;
      assert.match(client.getInstructions(), legacy ? /fast_diff/ : /fast_status action "diff"/);
      assert.match(client.getInstructions(), /compact:true/);
      // compare, noise and scale are newer than the original 24 names. They live inside their owner.
      const expected = legacy ? [...primary, ...aliases] : [...primary, 'diagnose'];
      assert.deepEqual(tools.map((tool) => tool.name).sort(), expected.map((cmd) => 'fast_' + cmd).sort());
      assert.equal(tools.length, legacy ? 24 : 15);
      const local = ['init', 'demo', 'pr', 'mcp', ...(legacy ? newer : [])];
      const offered = tools.flatMap((t) => t.inputSchema.properties.action?.enum ?? [t.name.slice(5)]);
      assert.deepEqual(
        offered.filter((x) => x !== 'diagnose').sort(),
        helpData()
          .commands.filter((cmd) => !local.includes(cmd))
          .sort(),
      );
      for (const cmd of newer) assert.ok(!tools.some((tool) => tool.name === 'fast_' + cmd), cmd);
      const report = tools.find((tool) => tool.name === 'fast_report').inputSchema.properties;
      assert.equal(!!report.profile, !legacy);
      const plan = tools.find((tool) => tool.name === 'fast_plan').inputSchema.properties;
      assert.equal(!!plan.strategy, !legacy);
      for (const tool of tools.filter((t) => ['fast_scan', 'fast_optimize'].includes(t.name))) {
        assert.match(tool.inputSchema.properties.whole.description, /skip function timing and replay/i);
      }
      for (const tool of tools) {
        const { name, inputSchema, annotations } = tool;
        const cmd = name.slice(5);
        const read = [
          'inspect',
          'doctor',
          'languages',
          'status',
          'history',
          'context',
          'diff',
          'compare',
          'plan',
          'size',
        ].includes(cmd);
        assert.equal(annotations.readOnlyHint, read, name);
        assert.equal(annotations.openWorldHint, !read, name);
        assert.equal(annotations.destructiveHint, ['apply', 'undo'].includes(cmd), name);
        assert.equal(inputSchema.type, 'object');
        assert.equal(inputSchema.additionalProperties, false);
        const fields = inputSchema.properties;
        for (const key of ['anyOf', 'oneOf']) assert.equal(inputSchema[key], undefined);
        for (const key of ['agent', 'rounds']) assert.equal(fields[key], undefined);
        assert.equal(fields.compact.type, 'boolean');
        // Grouped arguments use the CLI spellings of the action that owns them.
        const flags = new Set(
          (fields.action?.enum ?? (cmd === 'diagnose' ? ['scan', 'verify'] : [cmd])).flatMap((op) =>
            Object.keys(helpData(op).flags).map((key) => '--' + key.split(' ')[0]),
          ),
        );
        for (const key of Object.keys(fields)) {
          if (['action', 'argv', 'before', 'after'].includes(key)) continue;
          const value = key === 'mode' ? 'native' : 1;
          const flag = action(cmd, '', { [key]: value }).argv[2];
          assert.ok(flags.has(flag), name + ' ' + key + ' maps to undocumented ' + flag);
        }
        for (const key of ['noMemory', 'autonomous', 'objectives'])
          assert.equal(!!fields[key], cmd === 'optimize', name + ' ' + key);
        for (const key of ['checks', 'planHash'])
          assert.equal(!!fields[key], cmd === 'check' || cmd === 'optimize', name + ' ' + key);
        for (const key of ['sizes'])
          assert.equal(!!fields[key], cmd === 'scan' && !legacy, name + ' ' + key);
        if (!legacy && (groups[cmd] || added[cmd])) {
          assert.deepEqual(fields.action.enum, [cmd, ...(groups[cmd] ?? []), ...(added[cmd] ?? [])]);
          assert.equal(fields.action.default, cmd);
          assert.ok(!inputSchema.required?.includes('action'));
        } else assert.equal(fields.action, undefined);
      }
    },
  );
}

test('default actions and hidden original names both dispatch, preserving progress and structured errors', async (t) => {
  const { call, read } = await connect(t);
  const inspection = await read('inspect', { compact: true });
  assert.equal(inspection.action, 'inspect');
  assert.deepEqual(await read('inspect', { compact: true, action: 'inspect' }), inspection);
  for (const alias of groups.resources) {
    const next = inspection.actions.find((a) => a.args.action === alias);
    assert.equal(next.tool, 'fast_resources');
  }
  assert.deepEqual(await read('status', { action: 'history' }), await read('history'));
  const language = await read('inspect', { action: 'languages', language: 'js' });
  assert.equal(language.languageSupport[0].language, 'javascript');
  assert.deepEqual(language, await read('languages', { language: 'js' }));
  const messages = [];
  const size = await read(
    'optimize',
    { goal: 'size', artifact: 'asset.json' },
    {
      onprogress: (step) => messages.push(step),
    },
  );
  assert.ok(messages.length > 0);
  assert.ok(messages.every((p, i) => p.progress === i + 1 && p.message.length <= 320));
  const next = size.actions.find((a) => a.command === 'studio');
  assert.deepEqual(next.args, { action: 'studio' });
  assert.equal(next.tool, 'fast_report');
  assert.equal((await read('report', next.args)).action, 'studio');
  assert.equal((await read('studio')).action, 'studio');
  for (const [name, action] of [
    ['status', 'context'],
    ['status', 'diff'],
    ['optimize', 'go'],
  ]) {
    const grouped = await call(name, { action, session: 'missing' });
    assert.equal(grouped.isError, true);
    assert.equal(grouped.structuredContent.code, 'session_missing');
    assert.deepEqual(grouped, await call(action, { session: 'missing' }));
  }
});

test('cancelling an active call leaves subsequent grouped requests available', async (t) => {
  const { call, read } = await connect(t);
  const stop = new AbortController();
  await assert.rejects(
    call(
      'size',
      { artifact: 'asset.json' },
      {
        signal: stop.signal,
        onprogress: () => stop.abort(new Error('Cancelled during indexing')),
      },
    ),
    /Cancelled during indexing/,
  );
  assert.equal((await read('status', { action: 'history' })).action, 'history');
});

test('every action validates its own contract before opening a session or running a workload', async (t) => {
  const { home, invalid } = await connect(t);
  for (const [name, args] of [
    ['inspect', { language: 'js' }],
    ['inspect', { action: 'doctor', language: 'js' }],
    ['inspect', { action: 'apply' }],
    ['status', { action: 'history', session: 'abc' }],
    ['status', { action: 'diff', focus: 'work' }],
    ['status', { attempt: 'a1' }],
    ['resources', { resident: true }],
    ['resources', { action: 'leaks', runs: 3 }],
    ['resources', { action: 'service', argv: ['node', 'run.mjs'] }],
    ['resources', { noiseRounds: 8 }],
    ['resources', { action: 'service', budget: 60 }],
    ['resources', { action: 'noise', gain: 0.1 }],
    ['resources', { action: 'noise', runs: 5 }],
    ['resources', { action: 'noise', noiseRounds: 7 }],
    ['resources', { action: 'noise', noiseRounds: 41 }],
    ['resources', { session: 'abc' }],
    ['resources', { action: 'leaks', session: 'abc' }],
    ['guard', { steps: 2 }],
    ['guard', { action: 'investigate' }],
    ['optimize', { action: 'go', goal: 'size' }],
    ['optimize', { action: 'go', autonomous: true }],
    ['optimize', { action: 'go', checks: 'plan.json', planHash: hash }],
    ['optimize', { objectives: ['speed', 'speed'] }],
    ['optimize', { checks: 'plan.json' }],
    ['optimize', { planHash: hash }],
    ['optimize', { agent: 'editor' }],
    ['report', { action: 'studio', session: 'abc' }],
    ['history', { action: 'status' }],
    ['investigate', {}],
    ['go', { agent: 'editor' }],
    ['go', { noMemory: true }],
    ['apply', { action: 'undo', session: 'abc' }],
    ['scan', { action: 'scale', quick: true }],
    ['scan', { sizes: [1000, 4000, 16000] }],
  ])
    await invalid(name, args);
  assert.equal(existsSync(home), false);
});

test('grouped go accepts a bounded trial with no history, without accepting search settings', async (t) => {
  const { call, invalid } = await connect(t);
  const args = {
    action: 'go',
    session: 'missing',
    mode: 'native',
    strategy: 'python-regex-dispatch',
    focus: 'pygments/lexer.py::RegexLexer.get_tokens_unprocessed',
    noMemory: true,
    budget: 390,
    limit: 1,
    compact: true,
  };
  // With valid arguments dispatch reaches session lookup. No workload runs.
  const result = await call('optimize', args);
  assert.equal(result.structuredContent?.code, 'session_missing', result.content[0].text);
  await invalid('optimize', { ...args, autonomous: true });
  await invalid('optimize', { ...args, noMemory: 'yes' });
  await invalid('optimize', { ...args, budget: 0 });
  await invalid('go', { noMemory: true });
});

test('noise is an action of fast_resources with bounded arguments, and never a tool name', async (t) => {
  const { client } = await connect(t);
  const tools = (await client.listTools()).tools;
  assert.ok(!tools.some((tool) => tool.name === 'fast_noise'));
  const resources = tools.find((tool) => tool.name === 'fast_resources');
  const fields = resources.inputSchema.properties;
  assert.ok(fields.action.enum.includes('noise'));
  assert.match(fields.runs.description, /median/);
  assert.match(fields.focus.description, /leaks/);
  assert.equal(fields.whole, undefined);
  assert.equal(fields.noiseRounds.minimum, 8);
  assert.equal(fields.noiseRounds.maximum, 40);
  assert.equal(fields.rounds, undefined);
  // only noise takes a session, to read the command from
  assert.match(fields.session.description, /saved session/);
  assert.match(resources.description, /noise ·/);
  // Every other run of a project command happens in a copy, so this one has to say that it does not.
  assert.match(resources.description, /service ·[^\n]*not a copy/);
  // the continuation the CLI suggests after a noisy result names the grouped tool
  const next = mapMcpActions({
    action: 'noise',
    actions: [action('noise', 'Again', { argv: ['node', 'a.mjs'] })],
  });
  assert.equal(next.actions[0].tool, 'fast_resources');
  assert.deepEqual(next.actions[0].args, { argv: ['node', 'a.mjs'], action: 'noise' });
  assert.deepEqual(next.actions[0].argv, ['fast', 'noise', '--', 'node', 'a.mjs']);
});

test('legacy mode returns original continuations and refuses grouped arguments', async (t) => {
  const { home, read, invalid } = await connect(t, true);
  const inspection = await read('inspect');
  for (const alias of groups.resources) {
    const next = inspection.actions.find((a) => a.command === alias);
    assert.equal(next.tool, 'fast_' + alias);
    assert.equal(next.args.action, undefined);
  }
  assert.equal((await read('history')).action, 'history');
  assert.equal((await read('languages', { language: 'js' })).action, 'languages');
  await invalid('inspect', { action: 'languages' });
  await invalid('status', { action: 'history' });
  await invalid('status', { action: 'compare' });
  await invalid('report', { profile: 'folded' });
  await invalid('optimize', { action: 'go' });
  await invalid('optimize', { checks: 'plan.json' });
  await invalid('investigate', {});
  await invalid('go', { autonomous: true });
  await invalid('go', { agent: 'editor' });
  assert.equal(existsSync(home), false);
});

test('mapping every original continuation preserves the CLI command, argv and input view', () => {
  const original = {
    action: 'status',
    actions: [...primary, ...aliases, ...newer].map((cmd) => action(cmd, 'Review', { session: 'abc' })),
  };
  const copy = structuredClone(original);
  const mapped = mapMcpActions(original);
  assert.deepEqual(original, copy);
  assert.deepEqual(mapMcpActions(mapped), mapped);
  // Legacy keeps the original continuations as they are, and never names a tool its catalog lacks.
  const originals = {
    ...original,
    actions: original.actions.filter((item) => !newer.includes(item.command)),
  };
  assert.equal(mapMcpActions(originals, true), originals);
  assert.deepEqual(mapMcpActions(original, true), originals);
  mapped.actions.forEach((item, i) => {
    const input = original.actions[i];
    const tool = owner(input.command);
    assert.equal(item.command, input.command);
    assert.deepEqual(item.argv, input.argv);
    assert.equal(item.tool, 'fast_' + (tool ?? input.command));
    assert.deepEqual(item.args, tool ? { ...input.args, action: input.command } : input.args);
  });
});
for (const legacy of [false, true]) {
  test(
    (legacy ? 'legacy' : 'default') + ' machine argv returns continuations the same server accepts',
    async (t) => {
      const { client, home, read, invalid } = await connect(t, legacy);
      const listed = new Set((await client.listTools()).tools.map((tool) => tool.name));
      const history = await read('history');
      const [node, ...args] = history.actions.find((a) => a.command === 'inspect').argv;
      assert.equal(args.includes('--legacy-tools'), legacy);
      const output = JSON.parse(
        execFileSync(node, args, {
          env: { ...process.env, FAST_ANYTHING_HOME: home },
          encoding: 'utf8',
          windowsHide: true,
        }),
      );
      assert.equal(output.schema, 1);
      for (const alias of groups.resources) {
        const next = output.actions.find((a) => a.command === alias);
        assert.ok(listed.has(next.tool), next.tool);
        assert.equal(next.tool, 'fast_' + (legacy ? alias : 'resources'));
        assert.equal(next.args.action, legacy ? undefined : alias);
        assert.equal(next.argv[2], alias);
        assert.equal(next.argv.includes('--legacy-tools'), legacy);
      }
      if (legacy) await invalid('resources', { action: 'leaks' });
    },
  );
}

test('the legacy continuation flag stays machine-only on the CLI', () => {
  const result = spawnSync(process.execPath, [cli, 'history', '--legacy-tools'], {
    encoding: 'utf8',
    windowsHide: true,
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /--legacy-tools only/);
});

test('array arguments use the flag names the CLI parser declares', () => {
  const next = action('scan', 'Measure', {
    profileCommand: ['node', 'profile.mjs'],
    test: ['node', 'check.mjs'],
    noInfer: true,
    argv: ['node', 'run.mjs'],
  });
  assert.deepEqual(next.argv, [
    'fast',
    'scan',
    '--profile-command',
    '["node","profile.mjs"]',
    '--test',
    '["node","check.mjs"]',
    '--no-infer',
    '--',
    'node',
    'run.mjs',
  ]);
});

test('skill references ship together and MCP examples match grouped arguments', async (t) => {
  const { client } = await connect(t);
  const { tools } = await client.listTools();
  for (const name of ['fast-anything', 'fast-profile', 'fast-optimize', 'fast-resources', 'fast-verify']) {
    const dir = join('skills', name);
    const skill = readFileSync(join(dir, 'SKILL.md'), 'utf8');
    const refs = [...skill.matchAll(/\]\((references\/[\w-]+\.md)\)/g)].map(([, path]) => path);
    assert.deepEqual(
      refs.sort(),
      readdirSync(join(dir, 'references'))
        .filter((p) => p.endsWith('.md'))
        .map((p) => 'references/' + p)
        .sort(),
      name,
    );
    for (const file of ['SKILL.md', ...refs]) {
      const doc = readFileSync(join(dir, file), 'utf8');
      for (const [, json] of doc.matchAll(/\x60(\{"[^\x60]+?\})\x60/g)) {
        const { action, compact, ...args } = JSON.parse(json);
        if ('iterations' in args && 'file' in args) continue; // fast-leaks.json, not MCP
        const msg = name + '/' + file + ' ' + json;
        if (compact !== undefined) assert.equal(typeof compact, 'boolean', msg);
        const parsed = options.safeParse(args);
        assert.ok(parsed.success, msg + ' ' + parsed.error?.message);
        assert.ok(
          tools.some(
            ({ inputSchema: { properties } }) =>
              (action === undefined || properties.action?.enum.includes(action)) &&
              Object.keys(args).every((key) => Object.hasOwn(properties, key)),
          ),
          msg,
        );
      }
    }
  }
});
