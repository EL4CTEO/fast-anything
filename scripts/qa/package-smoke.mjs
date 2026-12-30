// Smoke-test the actual tarball in a fresh installation outside the checkout.
// Copy TypeScript examples out of node_modules before running Node's type stripper.
// --offline uses npm's local cache. --no-workloads skips profiling and timed verification.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, existsSync, readFileSync, writeFileSync, cpSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
const pkg = JSON.parse(readFileSync(new URL('../../package.json', import.meta.url), 'utf8'));
// The first archive is the CLI. Any others, such as a platform package, are installed beside it.
const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: { offline: { type: 'boolean' }, 'no-workloads': { type: 'boolean' } },
});
const [first, ...others] = positionals;
const filename = resolve(first ?? 'el4cteo-fast-anything-' + pkg.version + '.tgz');
const extra = others.map((a) => resolve(a));
assert.ok(existsSync(filename), 'Run npm pack first.');
const temp = mkdtempSync(join(tmpdir(), 'fast installed '));
const install = join(temp, 'package'),
  caseDir = join(temp, 'shop');
const env = { ...process.env, FAST_ANYTHING_HOME: join(temp, 'sessions') };
const run = (exe, args, cwd = temp) =>
  execFileSync(exe, args, { cwd, env, encoding: 'utf8', windowsHide: true, timeout: 180000 });
const installPackage = () => {
  // Fixed filenames keep shell parsing on Windows independent of user paths.
  cpSync(filename, join(temp, 'release.tgz'));
  extra.forEach((file, i) => cpSync(file, join(temp, 'extra-' + i + '.tgz')));
  const args = [
    'install',
    '--prefix',
    'package',
    '--ignore-scripts',
    '--no-fund',
    '--no-audit',
    './release.tgz',
    ...extra.map((_, i) => './extra-' + i + '.tgz'),
  ];
  if (values.offline) args.push('--offline');
  if (process.platform === 'win32') run('cmd.exe', ['/d', '/c', 'npm', ...args]);
  else run('npm', args);
};

// The original public and legacy names are explicit contracts independent of the current code.
const originalTools = [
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
];
const legacyAliases = [
  'doctor',
  'languages',
  'context',
  'history',
  'diff',
  'service',
  'leaks',
  'investigate',
  'go',
  'studio',
];

async function checkLegacy(config) {
  const client = new Client({ name: 'package-smoke-legacy', version: '1' });
  try {
    await client.connect(
      new StdioClientTransport({ ...config, args: [...config.args, '--legacy-tools'], env }),
    );
    const { tools } = await client.listTools();
    assert.deepEqual(
      tools.map((tool) => tool.name).sort(),
      [...originalTools, ...legacyAliases].sort().map((name) => 'fast_' + name),
    );
    const history = await client.callTool({ name: 'fast_history' });
    assert.equal(history.isError, false);
    assert.equal(history.structuredContent.action, 'history');
  } finally {
    await client.close();
  }
}

async function verify() {
  run(process.execPath, [fileURLToPath(new URL('./package-links.mjs', import.meta.url)), filename]);
  installPackage();
  const root = join(install, 'node_modules', '@el4cteo', 'fast-anything');
  const manifest = join(root, 'package.json');
  const installed = JSON.parse(readFileSync(manifest, 'utf8'));
  assert.equal(installed.version, pkg.version);
  const native = '@el4cteo/fast-anything-' + process.platform + '-' + process.arch;
  const separate = !existsSync(join(root, 'bin'));
  if (separate) assert.equal(installed.optionalDependencies?.[native], installed.version, native);
  for (const stem of ['fa-worker', 'fa-profiler']) {
    const file = stem + (process.platform === 'win32' ? '.exe' : '');
    const path = separate
      ? createRequire(manifest).resolve(native + '/bin/' + file)
      : join(root, 'bin', file);
    assert.ok(existsSync(path), path);
    // Both programs must start natively. Neither protocol check starts a project command.
    const result = spawnSync(path, {
      input: stem === 'fa-worker' ? '{"op":"version"}' : 'null',
      cwd: temp,
      env,
      encoding: 'utf8',
      windowsHide: true,
      timeout: 10000,
    });
    assert.ifError(result.error);
    if (stem === 'fa-worker') {
      assert.equal(result.status, 0, result.stderr);
      assert.deepEqual(JSON.parse(result.stdout), { version: installed.version, protocol: 2 });
    } else {
      assert.equal(result.status, 1, result.stderr);
      assert.match(result.stderr, /invalid type: null, expected a sequence/i);
    }
  }
  assert.match(
    run(process.execPath, [join(root, 'scripts', 'qa', 'feats', 'validate.mjs')]),
    /Verified .*timing and memory intervals/,
  );
  run(process.execPath, [join(root, 'scripts', 'qa', 'release-evidence.mjs')]);
  for (const name of [
    'demo.gif',
    'cli.md',
    'checks.md',
    'ts-real-edits.md',
    'python-memory-edits.md',
    'v4.md',
    'v5.md',
    'agents.md',
    'safety.md',
    'size.md',
    'benchmarks/v4-real.html',
    'benchmarks/v4-real.json',
    'benchmarks/v4-windows-x64.json',
    'benchmarks/windows-x64.json',
    'assets/wordmark-gap.svg',
    'fast-anything-help.png',
    'benchmark-typescript.html',
    'fast-anything-context.png',
    'fast-anything-cli.png',
    'benchmark-vue.html',
    'benchmark-vue-pairs.html',
    'benchmark-zod-source.html',
    'benchmarks/zod-confirmation-windows-x64.json',
    'benchmarks/repositories-windows-x64.json',
    'benchmarks/vue-style.patch',
  ])
    assert.ok(existsSync(join(root, 'docs', name)), name);
  for (const name of ['fast-anything', 'fast-profile', 'fast-optimize', 'fast-verify', 'fast-resources']) {
    const dir = join(root, 'skills', name);
    const skill = readFileSync(join(dir, 'SKILL.md'), 'utf8');
    assert.ok(skill.includes('name: ' + name), name);
    assert.ok(existsSync(join(dir, 'agents', 'openai.yaml')), name);
    const refs = [...skill.matchAll(/\]\((references\/[\w-]+\.md)\)/g)];
    assert.ok(refs.length, name);
    for (const [, ref] of refs) assert.ok(existsSync(join(dir, ref)), name + '/' + ref);
  }
  const server = JSON.parse(readFileSync(join(root, '.mcp.json'), 'utf8')).mcpServers['fast-anything'];
  assert.equal(installed.bin[server.command], 'dist/cli.js');
  assert.deepEqual(server.args, ['mcp']);
  for (const folder of ['.codex-plugin', '.claude-plugin']) {
    const plugin = JSON.parse(readFileSync(join(root, folder, 'plugin.json'), 'utf8'));
    assert.equal(plugin.name, 'fast-anything');
    assert.equal(plugin.version, installed.version);
  }
  for (const name of ['fast-port', 'fast-leaks', 'fast-size'])
    assert.ok(!existsSync(join(root, 'skills', name, 'SKILL.md')), name);
  for (const folder of ['bin', 'dist']) assert.ok(!existsSync(join(root, folder, '.harness-key')));
  for (const name of ['fast-anything', 'fast']) {
    const version =
      process.platform === 'win32'
        ? run('cmd.exe', ['/d', '/c', 'package\\node_modules\\.bin\\' + name + '.cmd', '--version'])
        : run(join(install, 'node_modules', '.bin', name), ['--version']);
    assert.equal(version.trim(), pkg.version, name);
  }
  cpSync(join(root, 'examples', 'ts-invoices'), caseDir, { recursive: true });
  const config = JSON.parse(
    run(process.execPath, [join(root, 'dist', 'cli.js'), 'mcp', '--config', 'json', '--cwd', caseDir]),
  ).mcpServers['fast-anything'];
  const client = new Client({ name: 'package-smoke', version: '1' });
  const transport = new StdioClientTransport({ ...config, env });
  const call = async (name, args = {}) => {
    const res = await client.callTool({ name, arguments: args }, undefined, { timeout: 240000 });
    assert.ok(!res.isError, JSON.stringify(res.content));
    return res.structuredContent;
  };
  try {
    await client.connect(transport);
    assert.equal(client.getServerVersion().version, pkg.version);
    const { tools } = await client.listTools();
    assert.deepEqual(
      tools.map((tool) => tool.name).sort(),
      [...originalTools, 'diagnose'].sort().map((name) => 'fast_' + name),
    );
    await checkLegacy(config);
    assert.equal((await call('fast_inspect')).outcome, 'ready');
    assert.ok((await call('fast_size', { artifact: 'package.json' })).size.bytes > 0);
    if (values['no-workloads']) {
      // Resolving a missing name exercises the deployed handler without launching a command.
      const missing = await client.callTool({
        name: 'fast_diagnose',
        arguments: { workload: 'missing-workload' },
      });
      assert.equal(missing.isError, true);
      assert.equal(missing.structuredContent.code, 'workload_required');
      console.log(
        `${pkg.version} · CLI, both installed native programs and ${tools.length} MCP tools passed`,
      );
      return;
    }
    const diagnosed = await call('fast_diagnose', { workload: 'invoices', budget: 120 });
    assert.equal(diagnosed.schema, 1);
    assert.equal(diagnosed.action, 'diagnose');
    assert.equal(diagnosed.outcome, 'measured');
    assert.ok(diagnosed.session && diagnosed.seconds > 0);
    const load = () => ['format.ts', 'filter.ts'].map((f) => readFileSync(join(caseDir, f)));
    const original = load();
    const reference = run(process.execPath, ['report.ts'], caseDir);
    const resources = await call('fast_resources', { workload: 'invoices', runs: 3, compact: true });
    assert.equal(resources.resources.runs, 3);
    assert.equal(resources.resources.outputChecked, true);
    const scan = await call('fast_scan', {
      workload: 'invoices',
      whole: true,
      focus: 'filter.ts',
      compact: true,
    });
    assert.equal(scan.scan.level, 'workload');
    assert.equal(scan.scan.hot[0].symbol.file, 'filter.ts');
    assert.match(scan.summary, /No function was timed/);
    const example = join(root, 'examples', 'v4-dispatch');
    const preview = JSON.parse(
      run(process.execPath, [
        join(root, 'dist', 'cli.js'),
        'check',
        '--dry-run',
        '--json',
        '--cwd',
        example,
      ]),
    );
    assert.equal(preview.check.status, 'preview');
    assert.equal(preview.check.results.length, 2);
    const result = await call('fast_optimize', { action: 'go', mode: 'native', bundle: true, runs: 5 });
    assert.deepEqual(load(), original);
    const { session, winner } = result;
    assert.equal(result.outcome, 'verified', JSON.stringify(result.attempts.map((a) => a.result?.reason)));
    const status = await call('fast_status', { session });
    assert.equal(status.winner, winner);
    assert.deepEqual(status.scan.stdoutChecks, { profile: true, census: true });
    const explanation = await call('fast_status', {
      action: 'context',
      session,
      attempt: winner,
      compact: true,
    });
    assert.equal(
      explanation.context.opportunity.focus.file,
      status.attempts.find((a) => a.id === winner).focus.file,
    );
    assert.ok(explanation.context.checks.includes('test'));
    assert.equal(explanation.actions[0].tool, 'fast_plan');
    const next = status.actions[0];
    assert.equal(next.tool, 'fast_status');
    assert.equal(next.args.action, 'diff');
    const [cli, ...args] = next.argv;
    const diff = JSON.parse(run(cli, args));
    assert.equal(diff.diff, (await call(next.tool, next.args)).diff);
    assert.equal(diff.actions[0].effect, 'apply');
    assert.equal(diff.attempt.result.replay.targets.length, 2);
    assert.deepEqual(diff.attempt.result.observed, { stdout: 'exact', files: 0, state: 0 });
    const report = await call('fast_report', { session });
    const html = readFileSync(report.report, 'utf8');
    assert.ok(html.includes('Combined changes'));
    assert.equal(html.match(/<i title=/g)?.length, 15);
    assert.ok(html.includes('Required lower bound'));
    const applied = await call('fast_apply', { session, attempt: winner });
    try {
      assert.equal(applied.outcome, 'applied');
      assert.ok(load().every((value, i) => !value.equals(original[i])));
      assert.equal(run(process.execPath, ['report.ts'], caseDir), reference);
      run(process.execPath, ['test.ts'], caseDir);
    } finally {
      assert.equal((await call('fast_undo', { session })).outcome, 'undone');
    }
    assert.deepEqual(load(), original);
    assert.equal(run(process.execPath, ['report.ts'], caseDir), reference);
    writeFileSync(
      join(caseDir, 'fast-checks.json'),
      JSON.stringify({
        schema: 1,
        checks: [{ kind: 'size', id: 'package', artifact: 'package.json', maxBytes: 65536 }],
      }),
      { flag: 'wx' },
    );
    const discovery = await call('fast_inspect', { compact: true });
    assert.equal(discovery.checkPlan, 'fast-checks.json');
    const review = await call('fast_check', { dryRun: true, compact: true });
    assert.equal(review.check.status, 'preview');
    assert.equal(review.actions[0].args.planHash, review.check.planHash);
    const checked = await call(review.actions[0].tool, review.actions[0].args);
    assert.equal(checked.check.status, 'pass');
    assert.equal(checked.check.results[0].size.actual, readFileSync(join(caseDir, 'package.json')).length);
    console.log(
      pkg.version,
      '·',
      tools.length,
      'MCP tools · CLI, project checks, report, apply and exact undo passed',
    );
  } finally {
    await client.close();
  }
}
try {
  await verify();
} finally {
  rmSync(temp, { force: true, recursive: true, maxRetries: 5 });
}
