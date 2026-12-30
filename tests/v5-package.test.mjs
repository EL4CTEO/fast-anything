import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { checkReleaseVersion } from '../scripts/qa/release-version.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const text = (path) => readFileSync(path, 'utf8');
const pkg = JSON.parse(text(join(root, 'package.json')));
const platforms = [
  ['x86_64-pc-windows-msvc', 'win32', 'x64'],
  ['aarch64-pc-windows-msvc', 'win32', 'arm64'],
  ['x86_64-unknown-linux-gnu', 'linux', 'x64'],
  ['aarch64-unknown-linux-gnu', 'linux', 'arm64'],
  ['x86_64-apple-darwin', 'darwin', 'x64'],
  ['aarch64-apple-darwin', 'darwin', 'arm64'],
];

test('public and private builds install every architecture natively', () => {
  const runners = [
    'windows-latest',
    'windows-11-arm',
    'ubuntu-latest',
    'ubuntu-24.04-arm',
    'macos-26-intel',
    'macos-26',
  ];
  for (const name of ['release', 'private-build']) {
    const { jobs } = parse(text(join(root, '.github', 'workflows', name + '.yml')));
    const commands = jobs.build.steps
      .map((step) => step.run)
      .filter(Boolean)
      .join('\n');
    assert.match(commands, /node scripts\/worker\.mjs --target/);
    assert.doesNotMatch(commands, /mkdir bin/);
    const builds = jobs.build.strategy.matrix.include;
    assert.deepEqual(
      builds.map(({ target, os }) => [target, os]).sort(),
      platforms.map(([target], index) => [target, runners[index]]).sort(),
      name,
    );
    assert.deepEqual(jobs.installed.strategy.matrix.os.sort(), [...runners].sort(), name);
    const smoke = jobs.installed.steps
      .map((step) => step.run)
      .filter(Boolean)
      .join('\n');
    assert.match(smoke, /scripts\/publish\.mjs .*--preflight/);
    assert.match(smoke, /scripts\/qa\/installed-smoke\.mjs target\/npm\n?$/);
  }
});

test('the public release branch and manual workflow run the checks without publishing', () => {
  const workflow = parse(text(join(root, '.github', 'workflows', 'release.yml')));
  assert.deepEqual(workflow.on.push, { branches: ['release/**'], tags: ['v4.5.[0-9]+'] });
  assert.ok(Object.hasOwn(workflow.on, 'workflow_dispatch'));
  assert.deepEqual(workflow.permissions, { contents: 'read' });
  for (const name of ['github', 'npm']) {
    const job = workflow.jobs[name];
    assert.match(
      job.if,
      /github\.event_name == 'push' && startsWith\(github\.ref, 'refs\/tags\/v4\.5\.'\)/,
    );
    assert.deepEqual(job.needs, ['test', 'build', 'installed', 'verify-version']);
  }
  const version = workflow.jobs['verify-version'].steps
    .map((step) => step.run)
    .filter(Boolean)
    .join('\n');
  assert.match(version, /scripts\/qa\/release-version\.mjs --tag/);
  assert.match(version, /scripts\/qa\/release-evidence\.mjs/);
});

test('the public launcher and both npm commands agree with the release manifest', () => {
  const launcher = text(join(root, 'launcher', 'Cargo.toml'));
  assert.equal(launcher.match(/^version = "([^"]+)"$/m)?.[1], pkg.version);
  const lock = JSON.parse(text(join(root, 'package-lock.json'))).packages[''];
  assert.equal(lock.version, pkg.version);
  assert.deepEqual(lock.bin, pkg.bin);
  assert.equal(
    JSON.parse(text(join(root, '.mcp.json'))).mcpServers['fast-anything'].command,
    'fast-anything',
  );
});

test('preflight gates both lockfiles and every published version on the 4.5 tag', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa versions '));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const files = [
    'package.json',
    'package-lock.json',
    'Cargo.toml',
    'Cargo.lock',
    'CHANGELOG.md',
    'launcher/Cargo.toml',
    'launcher/Cargo.lock',
    '.claude-plugin/plugin.json',
    '.codex-plugin/plugin.json',
    'src/meta.ts',
    ...readdirSync(join(root, 'crates')).map((name) => `crates/${name}/Cargo.toml`),
  ];
  for (const file of files) {
    const target = join(dir, file);
    mkdirSync(dirname(target), { recursive: true });
    copyFileSync(join(root, file), target);
  }
  const options = { root: dir, tag: `v${pkg.version}` };
  assert.equal(checkReleaseVersion(options), pkg.version);
  for (const tag of ['v5.0.0', 'v4.5.01', 'v4.5.0-rc.1'])
    assert.throws(() => checkReleaseVersion({ ...options, tag }), /release tag must be v4\.5\.x/);
  assert.throws(
    () => checkReleaseVersion({ ...options, tag: 'v4.5.999' }),
    /release tag and package\.json disagree/,
  );
  for (const file of [
    'package-lock.json',
    'Cargo.lock',
    'launcher/Cargo.lock',
    '.codex-plugin/plugin.json',
    'src/meta.ts',
  ]) {
    const path = join(dir, file);
    const original = text(path);
    writeFileSync(path, original.replace(pkg.version, '0.0.0'));
    assert.throws(() => checkReleaseVersion(options), { message: new RegExp(file.replaceAll('.', '\\.')) });
    writeFileSync(path, original);
  }
  const lockPath = join(dir, 'package-lock.json');
  const lock = JSON.parse(text(lockPath));
  lock.packages[''].version = '0.0.0';
  writeFileSync(lockPath, JSON.stringify(lock));
  assert.throws(() => checkReleaseVersion(options), /package-lock\.json packages\[""\] version/);
});

test('a checkout packs only named binaries from bin, excluding Cargo caches and staging directories', () => {
  assert.deepEqual(pkg.files.filter((f) => f === 'bin' || f.startsWith('bin/')).sort(), [
    'bin/fa-profiler',
    'bin/fa-profiler.exe',
    'bin/fa-worker',
    'bin/fa-worker.exe',
  ]);
});

// Use the real file list, with inert contents. Never use the checkout's dist, bin or target.
function fixture(t, { extra = [], omit, args = ['--assemble'], binaries = {} } = {}) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'fa packages ')));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  const put = (path, data = path) => {
    const file = join(dir, path);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, data);
  };
  const files = [...pkg.files, 'records/*.json', '!records/local.json', '!docs/scratch', ...extra];
  put('package.json', JSON.stringify({ ...pkg, files }));
  for (const entry of pkg.files) {
    if (entry.startsWith('!') || entry === 'dist' || entry.startsWith('bin/') || entry === 'LICENSE-*')
      continue;
    if (entry.includes('*')) put(entry.replace('*', 'sample'));
    else put(statSync(join(root, entry)).isDirectory() ? entry + '/included' : entry);
  }
  for (const name of ['LICENSE-MIT', 'LICENSE-APACHE', 'dist/cli.js', 'dist/sub/module.js']) put(name);
  for (const local of [
    'bin/.harness-key',
    'bin/fa-worker',
    'dist/.harness-key',
    'dist/sub/.harness-key',
    'docs/scratch/local.txt',
    'records/local.json',
    'records/release.json',
    'records/unlisted.txt',
  ])
    put(local);
  for (const [target, os] of platforms) {
    for (const name of ['fa-worker', 'fa-profiler']) {
      const file = name + (os === 'win32' ? '.exe' : '');
      const key = target + '/' + file;
      if (key !== omit) put('build/bin-' + key, binaries[key] ?? key);
    }
    put('build/bin-' + target + '/.harness-key');
  }
  mkdirSync(join(dir, 'scripts'), { recursive: true });
  copyFileSync(join(root, 'scripts', 'publish.mjs'), join(dir, 'scripts', 'publish.mjs'));
  const out = join(dir, 'target', 'npm');
  // The assembly process gets no registry environment and cannot start subprocesses.
  const result = spawnSync(
    process.execPath,
    [
      '--permission',
      '--allow-fs-read=' + dir,
      '--allow-fs-write=' + dir,
      'scripts/publish.mjs',
      pkg.version,
      'build',
      ...args,
    ],
    {
      cwd: dir,
      encoding: 'utf8',
      windowsHide: true,
      env: { SystemRoot: process.env.SystemRoot, PATH: join(dir, 'empty') },
    },
  );
  assert.ifError(result.error);
  return { result, out, cli: join(out, 'fast-anything') };
}

test('assembly keeps both CLI names, copies listed files and isolates each native package', (t) => {
  const { result, cli, out } = fixture(t);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Assembled 7 packages/);
  assert.equal(readdirSync(out).length, 7);
  const manifest = JSON.parse(text(join(cli, 'package.json')));
  assert.deepEqual(manifest.bin, { fast: 'dist/cli.js', 'fast-anything': 'dist/cli.js' });
  assert.equal(manifest.version, pkg.version);
  assert.equal(manifest.scripts, undefined);
  assert.equal(manifest.devDependencies, undefined);
  assert.ok(!manifest.files.some((f) => f === 'bin' || f.startsWith('bin/')));
  const shipped = ['fast.cmd', 'fast-anything.cmd', 'dist/cli.js', 'dist/sub/module.js', 'docs/included'];
  for (const name of shipped) assert.equal(text(join(cli, name)), name);
  for (const path of ['bin', 'dist/.harness-key', 'dist/sub/.harness-key', 'docs/scratch'])
    assert.ok(!existsSync(join(cli, path)), path);
  assert.deepEqual(readdirSync(join(cli, 'records')), ['release.json']);
  const dependencies = {};
  for (const [target, os, cpu] of platforms) {
    const name = 'fast-anything-' + os + '-' + cpu;
    const dir = join(out, name);
    const native = JSON.parse(text(join(dir, 'package.json')));
    assert.equal(native.name, '@el4cteo/' + name);
    assert.equal(native.version, pkg.version);
    assert.deepEqual(native.os, [os]);
    assert.deepEqual(native.cpu, [cpu]);
    assert.deepEqual(native.libc, os === 'linux' ? ['glibc'] : undefined);
    dependencies[native.name] = native.version;
    const programs = ['fa-profiler', 'fa-worker'].map((stem) => stem + (os === 'win32' ? '.exe' : ''));
    assert.deepEqual(readdirSync(join(dir, 'bin')).sort(), programs);
    for (const program of programs) {
      const path = join(dir, 'bin', program);
      assert.equal(text(path), target + '/' + program);
      if (process.platform !== 'win32') assert.equal(statSync(path).mode & 0o777, 0o755);
    }
  }
  assert.deepEqual(manifest.optionalDependencies, dependencies);
});

test('host-only assembly keeps every optional dependency and stages only the current platform', (t) => {
  const { result, cli, out } = fixture(t, { args: ['--assemble', '--host-only'] });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Assembled 2 packages/);
  assert.deepEqual(readdirSync(out).sort(), [
    'fast-anything',
    `fast-anything-${process.platform}-${process.arch}`,
  ]);
  const manifest = JSON.parse(text(join(cli, 'package.json')));
  assert.deepEqual(
    manifest.optionalDependencies,
    Object.fromEntries(
      platforms.map(([, os, cpu]) => [`@el4cteo/fast-anything-${os}-${cpu}`, pkg.version]),
    ),
  );
  const refused = fixture(t, { args: ['--stage', '--host-only'] });
  assert.notEqual(refused.result.status, 0);
  assert.match(refused.result.stderr, /--host-only requires --assemble or --preflight/);
  assert.ok(!existsSync(refused.out));
});

test('preflight refuses placeholder binaries before packaging or starting npm', (t) => {
  const { result, out } = fixture(t, { args: ['--preflight'] });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /fa-worker\.exe is not a win32-x64 executable/);
  assert.ok(!existsSync(out));
});

test('preflight rejects a Windows ARM64 executable when it is labeled Windows x64', (t) => {
  const pe = Buffer.alloc(96);
  pe.writeUInt16LE(0x5a4d, 0);
  pe.writeUInt32LE(64, 60);
  pe.writeUInt32LE(0x00004550, 64);
  pe.writeUInt16LE(0xaa64, 68);
  pe.writeUInt16LE(2, 86);
  pe.writeUInt16LE(0x20b, 88);
  const { result, out } = fixture(t, {
    args: ['--preflight'],
    binaries: { 'x86_64-pc-windows-msvc/fa-worker.exe': pe },
  });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /fa-worker\.exe is not a win32-x64 executable/);
  assert.ok(!existsSync(out));
});

test('a missing Windows ARM64 profiler stops assembly before writing the CLI manifest', (t) => {
  const { result, cli } = fixture(t, { omit: 'aarch64-pc-windows-msvc/fa-profiler.exe' });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /missing .*aarch64-pc-windows-msvc.*fa-profiler\.exe/);
  assert.ok(!existsSync(join(cli, 'package.json')));
});

test('an unsupported exclusion or a missing entry point stops assembly', (t) => {
  for (const [entry, error] of [
    ['!docs/*.tmp', /unsupported pattern in files/],
    ['!dist/cli.js', /missing CLI entry point/],
  ]) {
    const { result, cli } = fixture(t, { extra: [entry] });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, error);
    assert.ok(!existsSync(join(cli, 'package.json')));
  }
});

test('an omitted mode never triggers an upload', (t) => {
  const { result, out } = fixture(t, { args: [] });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /usage: node scripts\/publish/);
  assert.ok(!existsSync(out));
});

test('preflight spots private compiler paths in wide and narrow parser strings', (t) => {
  for (const encoding of ['utf16le', 'utf8']) {
    const pe = Buffer.alloc(96);
    pe.writeUInt16LE(0x5a4d, 0);
    pe.writeUInt32LE(64, 60);
    pe.writeUInt32LE(0x00004550, 64);
    pe.writeUInt16LE(0x8664, 68);
    pe.writeUInt16LE(2, 86);
    pe.writeUInt16LE(0x20b, 88);
    const file = Buffer.from('C:\\Users\\Example\\.cargo\\registry\\src\\lib\\parser.c', encoding);
    const { result, out } = fixture(t, {
      args: ['--preflight'],
      binaries: { 'x86_64-pc-windows-msvc/fa-worker.exe': Buffer.concat([pe, file]) },
    });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /Private Cargo build path/);
    assert.ok(!existsSync(out));
  }
});
