import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import {
  mkdtempSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
  rmSync,
  existsSync,
  cpSync,
  symlinkSync,
} from 'node:fs';
import { execFileSync, spawnSync } from 'node:child_process';
import { advise } from '../dist/advisor.js';
import { Engine, best } from '../dist/engine.js';
import { plan } from '../dist/planner.js';
import { Vault, git, safe } from '../dist/workspace.js';
import { packedSnapshot } from '../dist/snapshot.js';
import { report } from '../dist/report.js';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { version } from '../dist/model.js';
import { bin, hash } from '../dist/system.js';

const cli = resolve('dist/cli.js');
const temp = mkdtempSync(join(tmpdir(), 'FA v4 è-'));
process.env.FAST_ANYTHING_HOME = join(temp, 'home');
test.after(() => rmSync(temp, { recursive: true, force: true, maxRetries: 4 }));
function fixture(name, source = 'python') {
  const project = join(temp, name);
  cpSync(resolve('examples', source), project, { recursive: true });
  return project;
}
const focus = { file: 'lib.py', name: 'calc', line: 1 };
const scan = {
  hot: [{ symbol: focus, share: 0.7, self: 0.7, total: 0.7, calls: 3, known: true, pure: true }],
  issues: [],
  ports: true,
};
test('toolchain preferences obey explicit choices and disabled ports', () => {
  const root = fixture('plans');
  writeFileSync(join(root, 'lib.py'), 'def calc(n): return sum(range(n))');
  const tools = { 'clang++': 'clang', rustc: 'rustc' };
  const local = plan(scan, root, { mode: 'native' }, tools);
  assert.ok(local.choices.every((c) => c.kind === 'local'));
  assert.equal(plan(scan, root, { mode: 'port' }, tools).choices[0].language, 'cpp');
  writeFileSync(join(root, 'Cargo.toml'), '');
  assert.equal(plan(scan, root, { mode: 'port' }, tools).choices[0].language, 'rust');
  assert.deepEqual(
    plan(scan, root, { target: 'zig' }, tools).choices.map((c) => c.language),
    ['zig'],
  );
  assert.throws(() => plan({ ...scan, ports: false }, root, { target: 'rust' }, tools), /disables/);
  assert.throws(() => plan(scan, root, { mode: 'native', target: 'rust' }, tools));
  assert.throws(() => plan(scan, root, { focus: 'missing' }, tools));
  writeFileSync(
    join(root, 'fast-targets.json'),
    JSON.stringify([{ language: 'fortran', tool: 'gfortran', extension: 'f90', reason: 'Array math' }]),
  );
  assert.equal(plan(scan, root, { target: 'fortran' }, tools).choices[0].tool, 'gfortran');
});
test('overlapping intervals favor an in-language fix, rejected trials cannot win', () => {
  const entry = (id, kind, low, high, status = 'keep') => ({
    id,
    choice: { kind },
    result: { status, timing: { low, high } },
  });
  const s = {
    attempts: [
      entry('a1', 'port', 2, 3),
      entry('a2', 'local', 1.8, 2.1),
      entry('a3', 'port', 100, 110, 'rejected'),
    ],
  };
  assert.equal(best(s).id, 'a2');
  s.attempts[0].result.timing.low = 2.5;
  assert.equal(best(s).id, 'a1');
});
test('snapshot does not commit or overwrite user changes and excludes secrets', async () => {
  const root = fixture('dirty');
  git(root, ['init', '-q']);
  git(root, ['add', 'app.py']);
  const before = git(root, ['status', '--porcelain']);
  const vault = new Vault(root);
  writeFileSync(join(root, '.env'), 'token=do-not-copy');
  const snap = await vault.snapshot();
  assert.equal(readFileSync(join(snap.base, 'app.py'), 'utf8'), readFileSync(join(root, 'app.py'), 'utf8'));
  assert.ok(!existsSync(join(snap.base, '.env')));
  assert.equal(git(root, ['status', '--porcelain']).replace('?? .env\n', ''), before);
  for (const path of ['../lib.py', 'a/../../foo', '.git/config', 'C:/foo', '/tmp/x'])
    assert.throws(() => safe(root, path));
  await vault.locked(() =>
    assert.rejects(
      vault.locked(async () => {}),
      /running/,
    ),
  );
});
test('packed snapshot rejects linked entries, linked parents and traversal', async () => {
  const root = join(temp, 'packed');
  const target = join(temp, 'packed-target');
  mkdirSync(root);
  mkdirSync(target);
  writeFileSync(join(target, 'note.txt'), 'private');
  symlinkSync(target, join(root, 'linked'), process.platform === 'win32' ? 'junction' : 'dir');
  const pack = (path) => Array.fromAsync(packedSnapshot(root, path + '\0', () => {}));
  await assert.rejects(pack('linked'), /Linked sources or submodules/);
  await assert.rejects(pack('linked/note.txt'), /Linked sources or submodules/);
  await assert.rejects(pack('../packed-target/note.txt'), /Invalid snapshot path/);
});

test('snapshot refuses a source symlink', async (t) => {
  const root = fixture('linked-source');
  try {
    symlinkSync('app.py', join(root, 'alias.py'), 'file');
  } catch (error) {
    if (process.platform === 'win32' && error.code === 'EPERM')
      return t.skip('Creating file symlinks requires Windows Developer Mode or elevated privileges');
    throw error;
  }
  await assert.rejects(new Vault(root).snapshot(), /Linked sources or submodules/);
});

test('apply and undo reject traversal and linked destinations before writing', async () => {
  const root = join(temp, 'delivery');
  const outside = join(temp, 'sibling');
  mkdirSync(root);
  mkdirSync(outside);
  git(root, ['init', '-q']);
  writeFileSync(join(root, '.gitignore'), '/linked\n');
  writeFileSync(join(root, 'source.txt'), 'original');
  writeFileSync(join(outside, 'note.txt'), 'unchanged');
  const vault = new Vault(root);
  const session = await vault.snapshot();
  // Keep the link out of the inventory so apply reaches destination validation.
  symlinkSync(outside, join(root, 'linked'), process.platform === 'win32' ? 'junction' : 'dir');
  const dir = join(session.state, 'a1');
  const patch = hash('fixture');
  const proof = join(dir, 'proof-' + patch.slice(0, 16));
  mkdirSync(proof, { recursive: true });
  writeFileSync(join(dir, 'change.patch'), 'fixture');
  writeFileSync(join(proof, 'source.txt'), 'updated');
  for (const undo of [false, true]) {
    const initial = undo ? 'updated' : 'original';
    writeFileSync(join(root, 'source.txt'), initial);
    for (const [path, reason] of [
      ['../sibling/note.txt', /Invalid candidate path/],
      ['linked/note.txt', /Refusing linked path/],
      ['linked/new.txt', /Refusing linked path/],
      ['private/.ENV.local', /private project file/],
      ['.ssh/config', /private project file/],
      ['node_modules/example/index.js', /private project file/],
      ['private/signing.PPK', /private project file/],
    ]) {
      const files = { 'source.txt': [hash('original'), hash('updated')], [path]: [null, null] };
      const attempt = {
        id: 'a1',
        patch,
        files,
        paths: Object.keys(files),
        result: { status: 'keep', timing: { low: 1.75 } },
      };
      assert.throws(() => vault.deliver(session, attempt, undo), reason);
      assert.equal(readFileSync(join(root, 'source.txt'), 'utf8'), initial);
      assert.equal(readFileSync(join(outside, 'note.txt'), 'utf8'), 'unchanged');
      assert.ok(!existsSync(join(outside, 'new.txt')));
    }
  }
});
test('report escapes workload and stack samples', () => {
  const root = join(temp, 'report');
  mkdirSync(root);
  const hostile = '</script><img src=x onerror=alert(1)>';
  const path = report(
    {
      id: 's',
      root,
      created: '2026',
      scan: { command: hostile, seconds: 1, workload: 'test', hot: [], flame: [[[hostile], 1]] },
      attempts: [],
    },
    root,
  );
  const doc = readFileSync(path, 'utf8');
  assert.ok(!doc.includes(hostile));
  assert.ok(!doc.includes('<img'));
  assert.ok(doc.includes('Flame graph'));
  assert.ok(existsSync(join(root, 'PROOF.md')));
});
test('CLI makes machine-safe responses and no silent overwrite on init', () => {
  const root = join(temp, 'empty');
  mkdirSync(root);
  const run = (...opts) =>
    spawnSync(process.execPath, [cli, '--cwd', root, '--json', ...opts], {
      encoding: 'utf8',
      windowsHide: true,
    });
  assert.equal(JSON.parse(run('--version').stdout).version, version);
  assert.ok(JSON.parse(run('init', '--', 'python', 'app.py').stdout).message);
  assert.equal(run('init', '--', 'python', 'x').status, 1);
  assert.equal(run('scan', '--gain', '101').status, 1);
  assert.match(JSON.parse(run('scan', '--native', '--port').stdout).error.message, /mode/);
  assert.equal(
    JSON.parse(execFileSync(bin, { input: '{"op":"version"}', encoding: 'utf8' })).version,
    version,
  );
});
test('MCP stdio negotiates, lists tools and returns structured errors', async (t) => {
  const root = fixture('protocol');
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [cli, 'mcp', '--cwd', root],
    env: process.env,
  });
  const client = new Client({ name: 'fa-e2e', version: '1' });
  t.after(() => client.close());
  await client.connect(transport);
  const list = await client.listTools();
  assert.equal(list.tools.length, 15);
  assert.ok(list.tools.some((t) => t.name === 'fast_diagnose'));
  for (const name of [
    'inspect',
    'check',
    'scan',
    'plan',
    'prepare',
    'verify',
    'status',
    'optimize',
    'resources',
    'size',
    'guard',
    'report',
    'apply',
    'undo',
  ])
    assert.ok(list.tools.some((t) => t.name === 'fast_' + name));
  const support = await client.callTool({ name: 'fast_languages', arguments: { language: 'Card.vue' } });
  assert.equal(support.structuredContent.languageSupport[0].language, 'vue');
  assert.equal(support.structuredContent.languageSupport[0].replay, 'automatic');
  assert.deepEqual(list.tools.find((t) => t.name === 'fast_optimize').inputSchema.properties.action.enum, [
    'optimize',
    'go',
  ]);
  for (const name of ['scan', 'optimize']) {
    const schema = list.tools.find((t) => t.name === 'fast_' + name).inputSchema.properties;
    for (const key of ['focus', 'calls', 'inputs']) assert.ok(schema[key], name + ' ' + key);
  }
  for (const [name, args, field] of [
    ['fast_scan', { argv: [42] }, 'argv'],
    ['fast_apply', {}, 'session'],
    ['fast_apply', { session: 'example', attempt: false }, 'attempt'],
    ['fast_undo', { session: 'invalid id' }, 'session'],
    ['fast_history', { compact: 'yes' }, 'compact'],
  ]) {
    const result = await client.callTool({ name, arguments: args });
    assert.equal(result.isError, true, name);
    assert.match(result.content[0].text, /input validation/i);
    assert.ok(result.content[0].text.includes(field), name);
  }
  const history = await client.callTool({ name: 'fast_history', arguments: {} });
  assert.deepEqual(history.structuredContent.history, []);
  assert.equal(
    (await client.callTool({ name: 'fast_verify', arguments: { session: 'missing' } })).isError,
    true,
  );
});

test('keyboard console can open, navigate and quit in a narrow terminal', () => {
  const res = spawnSync(process.execPath, ['tests/console.mjs'], {
    encoding: 'utf8',
    timeout: 12000,
    windowsHide: true,
  });
  assert.equal(res.status, 0, res.stderr);
  assert.match(res.stdout, /Profile a workload/);
  assert.match(res.stdout, /Quit/);
});
test('packaged plugin and skill descriptions match the product', () => {
  for (const dir of ['.codex-plugin', '.claude-plugin']) {
    assert.equal(JSON.parse(readFileSync(join(dir, 'plugin.json'), 'utf8')).version, version);
  }
  for (const name of ['fast-anything', 'fast-profile', 'fast-optimize', 'fast-verify', 'fast-resources']) {
    assert.ok(readFileSync(join('skills', name, 'SKILL.md'), 'utf8').includes('name: ' + name));
    assert.ok(readFileSync(join('skills', name, 'agents', 'openai.yaml'), 'utf8').includes('$' + name));
  }
  for (const [skill, topic] of [
    ['fast-optimize', 'porting'],
    ['fast-resources', 'leaks'],
    ['fast-resources', 'size'],
  ]) {
    const ref = 'references/' + topic + '.md';
    assert.ok(readFileSync(join('skills', skill, 'SKILL.md'), 'utf8').includes(ref));
    assert.ok(readFileSync(join('skills', skill, ref), 'utf8').length > 300);
  }
});
