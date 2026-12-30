import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { collect } from '../dist/calls/index.js';
import { Engine } from '../dist/engine.js';
import { worker } from '../dist/system.js';

const root = mkdtempSync(join(tmpdir(), 'fa-probes-'));
process.env.FAST_ANYTHING_HOME = join(root, 'artifacts');
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
const driver = "process.stdout.write(require('node:fs').readFileSync(0, 'utf8') || 'empty');";

test('only paired probe and checkout names can run command replay', async () => {
  const state = join(root, 'state');
  const probe = (folder, leaf) => {
    const base = join(state, folder, leaf);
    mkdirSync(join(base, '.git'), { recursive: true });
    writeFileSync(join(base, 'read.cjs'), driver);
    writeFileSync(join(state, folder, 'input.jsonl'), '["ok"]\n');
    const argv = [process.execPath, 'read.cjs'];
    return worker(
      {
        op: 'calls',
        state,
        base,
        argv,
        whole: true,
        calls: { mode: 'replay', driver: argv, transport: 'text' },
      },
      () => {},
    );
  };
  await probe('probe-Yh71Za', 'checkout');
  const short = probe('p-Yh71Za', 't');
  if (process.platform === 'win32') await short;
  else await assert.rejects(short, /expected a private probe checkout/);
  for (const [folder, leaf] of [
    ['p-Aa1234', 'checkout'],
    ['probe-Bb4321', 't'],
    ['p-Cc123', 't'],
    ['p-Dd----', 't'],
  ])
    await assert.rejects(probe(folder, leaf), /expected a private probe checkout/);
});

for (const mode of ['inputs', 'calls']) {
  test(
    'required --' + mode + ' identifies a failed probe build without disclosing its output',
    async () => {
      const dir = join(root, mode);
      mkdirSync(dir);
      const argv = [process.execPath, 'read.cjs'];
      writeFileSync(join(dir, 'read.cjs'), driver);
      writeFileSync(join(dir, 'fast.toml'), '[checks]\nbuild = ["node", "build.cjs"]\n');
      writeFileSync(
        join(dir, 'build.cjs'),
        "const leaf = process.platform === 'win32' ? 't' : 'checkout';\n" +
          "if (require('node:path').basename(process.cwd()) === leaf) {\n" +
          "  console.error('private build diagnostic'); process.exit(1);\n}",
      );
      const options = { argv, focus: 'read.cjs' };
      if (mode === 'inputs') {
        writeFileSync(join(dir, 'cases.json'), '["example"]');
        options.inputs = 'cases.json';
      } else {
        const target = {
          file: 'read.cjs',
          name: 'read',
          line: 1,
          parameters: ['string'],
          run: argv,
          transport: 'text',
          cases: [['example']],
        };
        writeFileSync(join(dir, 'fast-replay.json'), JSON.stringify({ version: 1, targets: [target] }));
        options.calls = true;
      }
      const engine = new Engine(dir);
      await assert.rejects(engine.execute('scan', options), (error) => {
        assert.match(error.message, /No usable calls recorded.*probe.*failed to build/i);
        assert.doesNotMatch(error.message, /private build diagnostic/);
        return true;
      });
      assert.equal(engine.vault.list().length, 0);
    },
  );
}

async function rustProbe(name, checks) {
  const dir = join(root, name);
  mkdirSync(dir);
  writeFileSync(join(dir, 'main.rs'), 'fn plus(x: u32) -> u32 { x + 1 }\n');
  writeFileSync(join(dir, 'fast.toml'), '[checks]\n' + checks);
  const { vault } = new Engine(dir);
  const session = {
    ...(await vault.snapshot()),
    request: { focus: 'main.rs::plus', argv: [process.execPath, '-e', 'console.log(2)'] },
    scan: { level: 'workload', hot: [], notes: [] },
  };
  return { vault, session };
}

test('a failed optional probe keeps workload evidence and removes the private checkout', async () => {
  const { vault, session } = await rustProbe('optional', 'build = ["node", "-e", "process.exit(1)"]\n');
  const steps = [];
  await collect({ vault, session, progress: (message) => steps.push(message) });
  assert.ok(steps.includes('Building an isolated call probe'));
  assert.equal(session.scan.level, 'workload');
  assert.equal(session.scan.callReplay, undefined);
  assert.match(session.scan.notes.join(' '), /Verification will use the complete workload/);
  assert.ok(!readdirSync(vault.dir(session.id)).some((name) => /^(?:p|probe)-/.test(name)));
});

test('a required probe distinguishes a build timeout from a failed build', async () => {
  const { vault, session } = await rustProbe(
    'timeout',
    'build = ["node", "-e", "setTimeout(() => {}, 30000)"]\ntimeout = "500ms"\n',
  );
  session.request.calls = true;
  await assert.rejects(collect({ vault, session, progress() {} }), /probe build timed out/);
});
