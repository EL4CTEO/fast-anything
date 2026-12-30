import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  mkdirSync,
  writeFileSync,
  readFileSync,
  existsSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  openSync,
  ftruncateSync,
  closeSync,
  readdirSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { brotliDecompressSync, gzipSync, gunzipSync } from 'node:zlib';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { Engine } from '../dist/engine.js';
import { estimate } from '../dist/size/cost.js';
import { inspect, recheck } from '../dist/size/inventory.js';
import { Encoder, packAsset } from '../dist/size/pack.js';
import { samePngPayload } from '../dist/size/png.js';
import { guide } from '../dist/guidance.js';
import { helpData } from '../dist/help.js';
import { columns, plain } from '../dist/terminal.js';
import { render } from '../dist/ui.js';
const cli = resolve('dist/cli.js');
const sha = (b) => createHash('sha256').update(b).digest('hex');
const large = 'body { color: #ff9700; }\n'.repeat(8000);
test('a replaced asset fails before encoding and smaller logo copies have the same decoded content', async (t) => {
  const { root, area, run, write } = setup(t);
  const logo = readFileSync('docs/assets/logo-256.png');
  write('dist/logo.png', logo);
  const { entries } = await inspect(root, 'dist', () => {});
  const encoder = new Encoder();
  t.after(() => encoder.close());
  write('dist/logo.png', Buffer.alloc(logo.length + 1));
  await assert.rejects(packAsset(encoder, 'png', entries[0], join(area, 'pending')), /Build changed/);
  write('dist/logo.png', logo);
  const res = run('optimize', '--goal', 'size', '--artifact', 'dist');
  assert.ok([0, 3].includes(res.code), res.error);
  if (res.size.changed) {
    const data = readFileSync(join(res.size.output, 'dist', 'logo.png'));
    assert.ok(data.length < logo.length && samePngPayload(logo, data));
  }
  assert.deepEqual(readFileSync(join(root, 'dist', 'logo.png')), logo);
});
function setup(t) {
  const area = mkdtempSync(join(tmpdir(), 'FA package è '));
  const root = join(area, 'project'),
    home = join(area, 'store');
  t.after(() => rmSync(area, { force: true, recursive: true, maxRetries: 5 }));
  mkdirSync(join(root, 'dist', 'sub'), { recursive: true });
  const env = { ...process.env, FAST_ANYTHING_HOME: home };
  const write = (file, data) => writeFileSync(join(root, file), data);
  const run = (...argv) => {
    const res = spawnSync(process.execPath, [cli, '--cwd', root, ...argv, '--json'], {
      encoding: 'utf8',
      env,
      timeout: 30000,
      windowsHide: true,
    });
    assert.ifError(res.error);
    assert.ok(res.stdout, res.stderr);
    return { ...JSON.parse(res.stdout), code: res.status };
  };
  return { root, area, env, home, run, write };
}

test('size counts a gigabyte without loading it in memory, compares a previous build and never runs code', (t) => {
  const { root, run, home, write } = setup(t);
  const fd = openSync(join(root, 'dist', 'app.bin'), 'wx');
  try {
    ftruncateSync(fd, 1_000_000_000);
  } finally {
    closeSync(fd);
  }
  write('dist/new.js', 'abc');
  write('dist/sub/b.js', 'abc');
  write('dist/e.txt', 'xyz');
  write('dist/z', '');
  write('prior', 'ab');
  write('package.json', JSON.stringify({ scripts: { build: 'touch must-never-run' } }));
  const r = run('size', '--artifact', 'dist', '--compare', 'prior', '--max-bytes', '1000000000');
  assert.equal(r.code, 3);
  assert.equal(r.outcome, 'rejected');
  assert.equal(r.size.bytes, 1000000009);
  assert.equal(r.size.files, 5);
  assert.equal(r.size.baseline.changeBytes, 1000000007);
  assert.equal(r.size.duplicates.groups, 1);
  assert.equal(r.size.duplicates.logicalBytes, 3);
  assert.equal(r.size.largest[0].file, 'dist/app.bin');
  assert.deepEqual(r.size.duplicates.largest[0].examples, ['dist/new.js', 'dist/sub/b.js']);
  assert.ok(!existsSync(home) && !existsSync(join(root, 'must-never-run')));
  const ok = run(
    'size',
    '--artifact',
    'dist/app.bin',
    '--max-bytes',
    '1000000000',
    '--downloads',
    '100000',
    '--price-per-gb',
    '0.05',
    '--currency',
    'eur',
  );
  assert.equal(ok.code, 0);
  assert.equal(ok.size.cost.currency, 'EUR');
  assert.equal(ok.size.cost.before.total, 5000);
  assert.ok(!existsSync(home));
  assert.equal(guide(ok).actions.length, 0); // A generic binary cannot be repacked.
  assert.ok(helpData('size').flags['max-bytes N']);
});

test('build comparison finds the cause of growth even when a removal offsets it', (t) => {
  const { root, run, write, home } = setup(t);
  mkdirSync(join(root, 'prior', 'sub'), { recursive: true });
  write('prior/sub/main.js', 'a');
  write('dist/sub/main.js', 'a'.repeat(20));
  write('prior/removed.dat', 'x'.repeat(22));
  write('dist/new.css', 'abc');
  write('prior/stable', 'x');
  write('dist/stable', 'y');
  write('prior/zero', '');
  write('dist/empty', '');
  const report = run('size', '--artifact', 'dist', '--compare', 'prior');
  const { baseline } = report.size;
  assert.equal(report.code, 0);
  assert.equal(baseline.changeBytes, 0);
  assert.deepEqual(baseline.paths, {
    added: 2,
    removed: 2,
    resized: 1,
    sameSize: 1,
    increases: [
      { file: 'sub/main.js', before: 1, after: 20, changeBytes: 19 },
      { file: 'new.css', before: 0, after: 3, changeBytes: 3 },
    ],
    decreases: [{ file: 'removed.dat', before: 22, after: 0, changeBytes: -22 }],
  });
  assert.match(plain(render(guide(report), true)), /What changed/);
  const action = run(
    'size',
    '--artifact',
    'dist',
    '--max-bytes',
    '700',
    '--price-per-gb',
    '0.04',
    '--downloads',
    '900',
    '--currency',
    'eur',
  ).actions[0];
  assert.equal(action.effect, 'stage');
  assert.deepEqual(action.args, {
    artifact: 'dist',
    goal: 'size',
    maxBytes: 700,
    pricePerGb: 0.04,
    downloads: 900,
    currency: 'EUR',
    delivery: 'brotli',
  });
  assert.ok(!existsSync(home));
});

test('delivery separates transfer from stored bytes, verifies SHA-256, preserves every source and hides names in Studio', (t) => {
  const { root, run, write } = setup(t);
  const path = 'dist/sub/private-build-name.css';
  write(path, large);
  write('dist/notes.json', '{}');
  write('dist/untouched.exe', 'data');
  write('dist/sub/tiny.js', 'x');
  write('dist/sub/other.js', large);
  write('dist/sub/other.js.br', 'existing');
  write('dist/retained.dat', large);
  write('dist/retained2.dat', large);
  const snapshot = () =>
    readdirSync(join(root, 'dist'), { recursive: true, withFileTypes: true })
      .filter((x) => x.isFile())
      .map((x) => [x.name, sha(readFileSync(join(x.parentPath, x.name)))])
      .sort();
  const before = snapshot();
  const copy = run(
    'optimize',
    '--goal',
    'cost',
    '--artifact',
    'dist',
    '--delivery',
    'brotli',
    '--price-per-gb',
    '0.05',
    '--downloads',
    '100000',
    '--storage-per-gb',
    '0.1',
    '--months',
    '3',
    '--currency',
    'EUR',
  );
  assert.equal(copy.code, 0, JSON.stringify(copy.error));
  const s = copy.size;
  assert.equal(copy.outcome, 'verified');
  assert.equal(s.changed, 1);
  assert.equal(s.changes[0].file, path);
  const staged = readFileSync(join(s.output, path + '.br'));
  assert.equal(brotliDecompressSync(staged).toString(), large);
  assert.equal(s.changes[0].sourceSha256, sha(large));
  assert.equal(s.changes[0].outputSha256, sha(staged));
  assert.equal(s.bytes - s.after, large.length - staged.length);
  assert.equal(s.storedAfter, s.bytes + staged.length);
  assert.ok(s.cost.saving > 0 && s.cost.after.storage > s.cost.before.storage);
  assert.deepEqual(JSON.parse(readFileSync(s.manifest, 'utf8')).changes, s.changes);
  assert.deepEqual(snapshot(), before);
  // The machine response contains absolute execution arguments. Render the human actions.
  const out = render(guide(copy), true).split('\n').map(plain).join('\n');
  assert.match(out, /Estimated cost/);
  assert.match(out, /Stored with originals/);
  assert.deepEqual(
    // A path stays in one piece, so it can be copied.
    out.split('\n').filter((l) => columns(l) > 110 && !l.startsWith('  Copies   ')),
    [],
  );
  const page = readFileSync(run('studio').studio.path, 'utf8');
  assert.ok(page.includes('Delivery') && !page.includes('private-build-name'));
  assert.equal(run('history').history.length, 0);
  const net = run(
    'optimize',
    '--goal',
    'cost',
    '--artifact',
    path,
    '--delivery',
    'gzip',
    '--storage-per-gb',
    '0.03',
  );
  assert.equal(net.code, 3);
  assert.equal(net.size.changed, 0);
  assert.equal(net.size.output, undefined);
  assert.equal(net.size.cost.saving, 0);
  assert.deepEqual(snapshot(), before);
});

test('a private repack preserves data, skips signatures and leaves sensitive or ambiguous files in place', (t) => {
  const { run, root, write } = setup(t);
  const input = gzipSync(large, { level: 0 });
  write('dist/payload.tar.gz', input);
  write('dist/signed.gz', input);
  write('dist/signed.gz.asc', 'detached');
  write('dist/malformed.zip', 'garbage');
  mkdirSync(join(root, 'dist', 'Name.app'));
  write('dist/Name.app/assets.gz', input);
  const r = run('optimize', '--goal', 'size', '--artifact', 'dist');
  assert.equal(r.code, 0, JSON.stringify(r.error));
  assert.equal(r.size.changed, 1);
  assert.equal(r.size.after, r.size.storedAfter);
  const row = r.size.changes[0];
  assert.equal(row.file, 'dist/payload.tar.gz');
  assert.equal(gunzipSync(readFileSync(join(r.size.output, row.output))).toString(), large);
  assert.deepEqual(readFileSync(join(root, row.file)), input);
  const rejected = run('optimize', '--goal', 'size', '--artifact', 'dist/malformed.zip');
  assert.equal(rejected.code, 3);
  assert.equal(rejected.size.changed, 0);
  assert.ok(!rejected.size.output);
});

test('no full tree read, link traversal, project execution, mixed scope or invented pricing', async (t) => {
  const { run, write, root, area } = setup(t);
  write('entry.js', 'throw Error("executed")');
  write('dist/readme.txt', large);
  mkdirSync(join(area, 'private'));
  symlinkSync(join(area, 'private'), join(root, 'link'), process.platform === 'win32' ? 'junction' : 'dir');
  for (const args of [
    ['size'],
    ['size', '--artifact', '.'],
    ['size', '--artifact', '../private'],
    ['size', '--artifact', 'link'],
    ['size', '--artifact', 'dist', '--downloads', '1'],
    ['size', '--artifact', 'dist', '--price-per-gb', '-0.01'],
    ['size', '--artifact', 'dist', '--price-per-gb', 'NaN', '--downloads', '5'],
    ['size', '--artifact', 'dist', '--months', '5'],
    ['size', '--artifact', 'dist', '--delivery', 'brotli'],
    ['size', '--goal', 'memory', '--artifact', 'dist'],
    ['optimize', '--goal', 'cost', '--artifact', 'dist'],
    ['optimize', '--goal', 'size', '--artifact', 'dist', '--script', 'build'],
    ['optimize', '--goal', 'size', '--artifact', 'dist', '--compare', 'entry.js'],
    ['go', '--goal', 'cost'],
    ['scan', '--artifact', 'entry.js'],
    ['optimize', '--goal', 'speed', '--artifact', 'dist'],
    ['apply', '--artifact', 'dist'],
  ]) {
    const r = run(...args);
    assert.equal(r.code, 1, args.join(' '));
    assert.ok(r.error);
  }
  const state = await inspect(root, 'dist', () => {});
  write('dist/sub/new.txt', 'changed');
  await assert.rejects(recheck(root, state), /build changed/i);
  const ac = new AbortController();
  ac.abort();
  await assert.rejects(
    new Engine(root, undefined, ac.signal).execute('size', { artifact: 'dist' }),
    /abort/i,
  );
});

test('precompressed delivery compares verified Brotli to on-demand gzip, including extra storage', (t) => {
  const { run, write, root } = setup(t);
  const file = Buffer.from(large);
  write('dist/app.css', file);
  write('dist/app.bin', Buffer.alloc(500));
  const args = [
    'optimize',
    '--goal',
    'cost',
    '--artifact',
    'dist',
    '--delivery',
    'brotli',
    '--baseline-delivery',
    'gzip',
    '--downloads',
    '100000',
    '--price-per-gb',
    '0.05',
    '--storage-per-gb',
    '0.09',
  ];
  const v = run(...args);
  assert.equal(v.code, 0, JSON.stringify(v.error));
  const r = v.size;
  const gzip = gzipSync(file, { level: 9 }).length;
  assert.deepEqual(r.transferBaseline, { codec: 'gzip', bytes: 500 + gzip, encodedFiles: 1 });
  assert.equal(r.after, 500 + r.changes[0].after);
  assert.equal(r.changes[0].transferBefore, gzip);
  assert.equal(r.savedBytes, r.transferBaseline.bytes - r.after);
  assert.equal(r.storedAfter, 500 + file.length + r.changes[0].after);
  assert.equal(r.cost.before.gbMonths, (500 + file.length) / 1e9);
  assert.equal(r.cost.before.transferGb, ((500 + gzip) / 1e9) * 100000);
  assert.ok(r.cost.firstSavingDownload > 0);
  assert.deepEqual(brotliDecompressSync(readFileSync(join(r.output, 'dist', 'app.css.br'))), file);
  assert.deepEqual(readFileSync(join(root, 'dist', 'app.css')), file);
  assert.equal(run('size', '--artifact', 'dist', '--baseline-delivery', 'gzip').code, 1);
  write('dist/app.css.gz', gzipSync(file));
  assert.equal(run(...args).code, 1);
});
test('break-even uses the first strictly profitable download, even for decimal price ties', () => {
  const opts = { downloads: 3, pricePerGb: 0.1, storagePerGb: 0.3 };
  const tie = estimate(opts, 2, 1, 3);
  assert.equal(tie.saving, 0);
  assert.equal(tie.firstSavingDownload, 4);
  assert.ok(estimate({ ...opts, downloads: 4 }, 2, 1, 3).saving > 0);
  assert.equal(
    estimate({ ...opts, pricePerGb: 1e-8, storagePerGb: 0.3 }, 2, 1, 3).firstSavingDownload,
    30000001,
  );
});

test('a 1 GB to 400 MB change uses decimal pricing and the full download count only once', () => {
  const cost = estimate(
    { downloads: 100000, pricePerGb: 0.05, storagePerGb: 0.1, months: 2 },
    1e9,
    400e6,
    400e6,
  );
  assert.equal(cost.before.transferGb, 100000);
  assert.equal(cost.after.transferGb, 40000);
  assert.equal(cost.before.transfer - cost.after.transfer, 3000);
  assert.equal(cost.before.storage, 0.2);
  assert.ok(Math.abs(cost.saving - 3000.12) < 1e-8);
  assert.equal(estimate({}, 1e9, 0, 0), undefined);
});

test(
  'MCP exposes the same read-only inventory and verified sidecar with no code execution',
  { timeout: 60000 },
  async (t) => {
    const { root, env, write } = setup(t);
    write('dist/sub/α.css', large);
    const client = new Client({ name: 'package-size-test', version: '1' });
    t.after(() => client.close());
    await client.connect(
      new StdioClientTransport({ command: process.execPath, args: [cli, 'mcp', '--cwd', root], env }),
    );
    const list = (await client.listTools()).tools;
    const audit = list.find((x) => x.name === 'fast_size');
    assert.equal(audit.annotations.readOnlyHint, true);
    assert.ok(audit.inputSchema.required.includes('artifact'));
    const invoke = async (name, args) => {
      const out = await client.callTool({ name, arguments: args });
      assert.ok(!out.isError, JSON.stringify(out.content));
      return out.structuredContent;
    };
    const x = await invoke('fast_size', { artifact: 'dist', compact: true });
    assert.equal(x.size.bytes, large.length);
    const v = await invoke('fast_optimize', { artifact: 'dist', goal: 'size', delivery: 'gzip' });
    assert.equal(v.size.changed, 1);
    assert.equal(gunzipSync(readFileSync(join(v.size.output, v.size.changes[0].output))).toString(), large);
    assert.equal(readFileSync(join(root, 'dist/sub/α.css'), 'utf8'), large);
  },
);
