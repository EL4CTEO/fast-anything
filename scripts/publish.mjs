// Publishes the npm packages from release binaries.
//   node scripts/publish.mjs <version> <dir with bin-<rust target>/fa-worker[.exe] and fa-profiler[.exe]>
//        (--assemble | --preflight | --dry-run | --stage | --publish) [--host-only] [--tag NAME]
// One package per platform (@el4cteo/fast-anything-<os>-<cpu>) holds the worker and the profiler.
// The @el4cteo/fast-anything package holds the CLI and selects one of them as an optional dependency.
// --assemble: write the packages to target/npm, accepting inert binaries for packaging tests.
// --preflight: check release versions and binary platforms, then assemble without publishing.
// --dry-run: do the preflight and ask npm to inspect each package offline without packing it.
// --host-only: stage the CLI and the native package for this machine. Requires --assemble or --preflight.
// --publish: upload directly. The release workflow uses the approval queue instead.
// --stage: npm stage publish, for tokens that may only stage. Approve each version with 2FA on npmjs.com.
// Build dist/ first with npm run build:ts. Packages are written to target/npm before anything is sent.
import { execFileSync } from 'node:child_process';
import {
  chmodSync,
  closeSync,
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    assemble: { type: 'boolean' },
    preflight: { type: 'boolean' },
    'dry-run': { type: 'boolean' },
    'host-only': { type: 'boolean' },
    stage: { type: 'boolean' },
    publish: { type: 'boolean' },
    tag: { type: 'string' },
  },
});
const [version, dist] = positionals;
const { assemble, preflight, 'dry-run': dry, 'host-only': hostOnly, stage, tag } = values;
if (
  positionals.length !== 2 ||
  !version ||
  !dist ||
  [assemble, preflight, dry, stage, values.publish].filter(Boolean).length !== 1
)
  throw new Error(
    'usage: node scripts/publish.mjs <version> <dist> (--assemble | --preflight | --dry-run | --stage | --publish) [--host-only] [--tag NAME]',
  );
if (hostOnly && !assemble && !preflight) throw new Error('--host-only requires --assemble or --preflight');
if (tag !== undefined && !/^[a-zA-Z][a-zA-Z0-9._-]*$/.test(tag))
  throw new Error('Invalid npm distribution tag: ' + tag);
if (!assemble && !preflight && !dry && version.includes('-') && (!tag || tag === 'latest'))
  throw new Error('Prereleases require an explicit non-default distribution tag such as --tag alpha.');
const root = resolve(fileURLToPath(new URL('..', import.meta.url)));
const out = join(root, 'target', 'npm');

export const TARGETS = {
  'x86_64-pc-windows-msvc': ['win32', 'x64'],
  'aarch64-pc-windows-msvc': ['win32', 'arm64'],
  'x86_64-unknown-linux-gnu': ['linux', 'x64'],
  'aarch64-unknown-linux-gnu': ['linux', 'arm64'],
  'aarch64-apple-darwin': ['darwin', 'arm64'],
  'x86_64-apple-darwin': ['darwin', 'x64'],
};
const main = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
if (main.version !== version) throw new Error('package.json says ' + main.version + ', not ' + version);
if (!existsSync(join(root, 'dist', 'cli.js')))
  throw new Error('dist/cli.js is missing. Run npm run build:ts.');
function verifyNative(path, os, cpu) {
  const x64 = cpu === 'x64';
  const file = openSync(path, 'r');
  try {
    const header = Buffer.alloc(64);
    const bytes = readSync(file, header, 0, header.length, 0);
    if (
      os === 'linux' &&
      bytes === header.length &&
      header.readUInt32BE(0) === 0x7f454c46 &&
      header[4] === 2 &&
      header[5] === 1 &&
      [2, 3].includes(header.readUInt16LE(16)) &&
      header.readUInt16LE(18) === (x64 ? 62 : 183)
    )
      return;
    if (
      os === 'darwin' &&
      bytes === header.length &&
      header.readUInt32LE(0) === 0xfeedfacf &&
      header.readUInt32LE(4) === (x64 ? 0x01000007 : 0x0100000c) &&
      header.readUInt32LE(12) === 2
    )
      return;
    if (os === 'win32' && bytes === header.length && header.readUInt16LE(0) === 0x5a4d) {
      const offset = header.readUInt32LE(60);
      const pe = Buffer.alloc(26);
      if (
        offset >= header.length &&
        readSync(file, pe, 0, pe.length, offset) === pe.length &&
        pe.readUInt32LE(0) === 0x00004550 &&
        pe.readUInt16LE(4) === (x64 ? 0x8664 : 0xaa64) &&
        (pe.readUInt16LE(22) & 0x2002) === 0x0002 &&
        pe.readUInt16LE(24) === 0x20b
      )
        return;
    }
    throw new Error(`${path} is not a ${os}-${cpu} executable`);
  } finally {
    closeSync(file);
  }
}

// Native parser assertions can include source paths even in a stripped executable.
function checkBuildPaths(path) {
  const contents = readFileSync(path);
  for (const encoding of ['utf8', 'utf16le']) {
    for (const fragment of ['registry/src/', 'registry\\src\\']) {
      const marker = Buffer.from(fragment, encoding);
      for (
        let at = contents.indexOf(marker);
        at !== -1;
        at = contents.indexOf(marker, at + marker.length)
      ) {
        const start = Math.max(0, at - 1024);
        const prefix = contents.toString(
          encoding,
          start + (encoding === 'utf16le' ? (at - start) % 2 : 0),
          at,
        );
        if (/[\\/](?:Users|home)[\\/][^\0\r\n]+$/i.test(prefix))
          throw new Error(
            'Private Cargo build path found in ' + basename(path) + '. Rebuild with scripts/worker.mjs.',
          );
      }
    }
  }
}

const executables = (os) =>
  ['fa-worker', 'fa-profiler'].map((stem) => stem + (os === 'win32' ? '.exe' : ''));
const binary = (target, file) => join(dist, 'bin-' + target, file);
const targets = Object.entries(TARGETS);
const selected = hostOnly
  ? targets.filter(([, [os, cpu]]) => os === process.platform && cpu === process.arch)
  : targets;
if (!selected.length) throw new Error(`Unsupported host ${process.platform}-${process.arch}`);
for (const [target, [os, cpu]] of selected) {
  for (const file of executables(os)) {
    const src = binary(target, file);
    if (!lstatSync(src, { throwIfNoEntry: false })?.isFile())
      throw new Error('missing regular file ' + src);
    if (!assemble) {
      verifyNative(src, os, cpu);
      checkBuildPaths(src);
    }
  }
}
if (!assemble) {
  const { checkReleaseVersion } = await import('./qa/release-version.mjs');
  checkReleaseVersion({ expected: version });
}
rmSync(out, { recursive: true, force: true });

const write = (dir, pkg) => writeFileSync(join(dir, 'package.json'), JSON.stringify(pkg, null, 2) + '\n');
const publish = (dir) => {
  const provenance = process.env.GITHUB_ACTIONS ? ['--provenance'] : [];
  const command = [
    ...(stage ? ['stage'] : []),
    'publish',
    '--access',
    'public',
    ...(tag ? ['--tag', tag] : []),
    ...provenance,
  ];
  execFileSync('npm', command, { cwd: dir, stdio: 'inherit', shell: process.platform === 'win32' });
};

// Assemble every package before the first upload. A missing binary stops the release whole.
const staged = [];
const nativeName = (os, cpu) => '@el4cteo/fast-anything-' + os + '-' + cpu;
const optionalDependencies = Object.fromEntries(
  targets.map(([, [os, cpu]]) => [nativeName(os, cpu), version]),
);
for (const [target, [os, cpu]] of selected) {
  const dir = join(out, 'fast-anything-' + os + '-' + cpu);
  mkdirSync(join(dir, 'bin'), { recursive: true });
  for (const file of executables(os)) {
    copyFileSync(binary(target, file), join(dir, 'bin', file));
    chmodSync(join(dir, 'bin', file), 0o755);
  }
  for (const f of ['LICENSE-MIT', 'LICENSE-APACHE']) copyFileSync(join(root, f), join(dir, f));
  write(dir, {
    name: nativeName(os, cpu),
    version,
    description: 'The ' + os + '-' + cpu + ' worker and profiler for Fast Anything.',
    repository: main.repository,
    license: main.license,
    os: [os],
    cpu: [cpu],
    ...(os === 'linux' ? { libc: ['glibc'] } : {}),
    files: ['bin', 'LICENSE-*'],
  });
  staged.push(dir);
}

const dir = join(out, 'fast-anything');
mkdirSync(dir, { recursive: true });
// bin/ in a checkout holds one platform's local build. A release takes binaries from the packages above.
const files = main.files.filter((f) => f !== 'bin' && !f.startsWith('bin/'));
// Keep npm exclusions in the manifest, but never use them as source paths. Resolve them before
// copying anything, including children of an included directory and matches of a positive glob.
const excluded = ['bin'];
for (const entry of files) {
  const negative = entry.startsWith('!');
  const path = negative ? entry.slice(1) : entry;
  if (
    path.split('/').some((part) => !part || part === '.' || part === '..') ||
    /[\\:!?\[\]{}]/.test(path) ||
    (negative && path.includes('*'))
  )
    throw new Error('unsupported pattern in files: ' + entry);
  if (negative) excluded.push(path);
}
const filter = (source) => {
  const path = relative(root, source).split(sep).join('/');
  if (basename(source) === '.harness-key') return false;
  if (excluded.some((name) => path === name || path.startsWith(name + '/'))) return false;
  if (lstatSync(source).isSymbolicLink()) throw new Error('linked package entry: ' + path);
  return true;
};
const copy = (path, recursive = false) => cpSync(join(root, path), join(dir, path), { recursive, filter });
for (const entry of files) {
  if (entry.startsWith('!')) continue;
  if (entry === 'LICENSE-*') {
    for (const f of ['LICENSE-MIT', 'LICENSE-APACHE']) copy(f);
  } else if (entry.includes('*')) {
    // npm reads these as patterns. Only "folder/*.ext" is used here: copy the files it names.
    const folder = dirname(entry);
    const [before, after] = basename(entry).split('*');
    if (folder.includes('*') || after === undefined || basename(entry).split('*').length !== 2)
      throw new Error('unsupported pattern in files: ' + entry);
    const names = readdirSync(join(root, folder)).filter(
      (name) =>
        name.length >= before.length + after.length && name.startsWith(before) && name.endsWith(after),
    );
    if (!names.length) throw new Error('no file matches ' + entry);
    for (const name of names) copy(join(folder, name));
  } else copy(entry, true);
}
for (const path of Object.values(main.bin)) {
  if (!lstatSync(join(dir, path), { throwIfNoEntry: false })?.isFile())
    throw new Error('missing CLI entry point: ' + path);
}
const { devDependencies: _dev, scripts: _scripts, ...released } = main;
write(dir, { ...released, files, optionalDependencies, publishConfig: { access: 'public' } });
staged.push(dir);

if (assemble || preflight) console.log('Assembled ' + staged.length + ' packages in ' + out);
else if (dry) {
  for (const each of staged)
    execFileSync('npm', ['pack', '--dry-run', '--offline', '--ignore-scripts'], {
      cwd: each,
      stdio: 'inherit',
      shell: process.platform === 'win32',
    });
} else for (const each of staged) publish(each);
