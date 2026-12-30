import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { runService, renderService, serviceDriver } from '../dist/service/index.js';

const server = `import {createServer} from 'node:http';
import {writeFileSync, appendFileSync} from 'node:fs';
import {setTimeout as delay} from 'node:timers/promises';
const [host,port]=process.argv.slice(2);
if (host!=='127.0.0.1'||host!==process.env.HOST||port!==process.env.PORT) process.exit(5);
const temp=process.env.FAST_SERVICE_TMP;
writeFileSync(temp+'/scratch','PRIVATE scratch');
writeFileSync('running.json',JSON.stringify({pid:process.pid,temp}));
console.error('PRIVATE server diagnostics');
console.log('PRIVATE server output');
let count=0, probes=0, active=0;
createServer(async(req,res)=>{
  if (req.url==='/health') {
    res.writeHead(++probes===1 ? 503 : 204).end();
    return;
  }
  if(req.url==='/unready') return res.writeHead(503).end();
  if(req.url==='/hang') {
    const interval=setInterval(()=>res.write('x'),5);
    res.on('close',()=>clearInterval(interval));
    return;
  }
  if(req.url==='/changed') return res.end(String(++count));
  if(req.url==='/headers') {
    if (++count===1) res.setHeader('Cache-Control','private, no-store');
    return res.end('same');
  }
  if(req.url==='/large') return res.end(Buffer.alloc(1024));
  if(req.url==='/redirect')
    return res.writeHead(302,{Location:'http://127.0.0.1:1/PRIVATE'}).end();
  if(req.url==='/PRIVATE?q=PRIVATE') {
    appendFileSync('activity',String(++active));
    await delay(50);
    active--;
    return res.end('PRIVATE response');
  }
  if(req.url==='/echo' && req.method==='POST' && req.headers['content-type']==='application/json' &&
     req.headers['x-key']==='PRIVATE token') {
    let payload='';
    for await(const data of req) payload+=data;
    res.writeHead(201,{'content-type':'application/json'});
    return res.end(JSON.stringify(JSON.parse(payload)));
  }
  return res.writeHead(404).end('PRIVATE data');
}).listen(Number(port),host);`;

function fixture(t, options = {}) {
  const root = mkdtempSync(join(tmpdir(), 'fa service è-'));
  t.after(() => rmSync(root, { force: true, recursive: true, maxRetries: 5 }));
  const file = join(root, 'fast-service.json');
  writeFileSync(join(root, 'server.mjs'), server);
  const scenario = {
    start: [process.execPath, 'server.mjs', '{host}', '{port}'],
    warmup: 0,
    iterations: 1,
    requests: [{ name: 'lookup', path: '/PRIVATE?q=PRIVATE' }],
    ...options,
  };
  writeFileSync(file, JSON.stringify(scenario));
  function stopped() {
    const { temp, pid } = JSON.parse(readFileSync(join(root, 'running.json'), 'utf8'));
    assert.equal(existsSync(temp), false, 'disposable service state must be removed');
    assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
  }
  return { root, file, scenario, stopped };
}

test('a changing cache policy is observable even when status and body match', async (t) => {
  const { root, stopped } = fixture(t, { iterations: 2, requests: [{ name: 'policy', path: '/headers' }] });
  await assert.rejects(runService(root), /response changed/);
  stopped();
});

test('a service can launch through npm start without leaking child servers', async (t) => {
  const { root, stopped } = fixture(t, {
    start: ['npm', '--silent', 'start', '--', '{host}', '{port}'],
    timeoutMs: 15000,
  });
  writeFileSync(
    join(root, 'package.json'),
    JSON.stringify({ name: 'service-test', private: true, scripts: { start: 'node server.mjs' } }),
  );
  const result = await runService(root);
  assert.equal(result.requests, 1);
  stopped();
});

test('local HTTP scenarios retry readiness, overlap ordered lanes and exclude warmup and private data', async (t) => {
  const { root, stopped } = fixture(t, {
    warmup: 1,
    iterations: 6,
    concurrency: 3,
    requests: [
      { name: 'lookup', path: '/PRIVATE?q=PRIVATE', expect: { text: 'PRIVATE response' } },
      {
        name: 'create',
        method: 'POST',
        path: '/echo',
        headers: { 'X-Key': 'PRIVATE token' },
        json: { value: 'PRIVATE', id: 4 },
        expect: {
          status: 201,
          json: { id: 4, value: 'PRIVATE' },
          headers: { 'Content-Type': 'application/json' },
        },
      },
      { name: 'redirect', path: '/redirect', expect: { status: 302, text: '' } },
    ],
  });
  const steps = [];
  const report = await runService(root, { progress: (step) => steps.push(step) });
  stopped();
  assert.equal(report.requests, 18);
  assert.equal(report.concurrency, 3);
  assert.equal(report.warmup, 1);
  assert.deepEqual(
    report.routes.map((row) => row.status),
    [200, 201, 302],
  );
  assert.ok(
    report.routes.every((row) => row.requests === 6 && row.p95Ms >= row.medianMs && row.medianMs > 0),
  );
  assert.ok(report.medianMs > 0 && report.p95Ms >= report.medianMs);
  assert.equal(report.requestsPerSecond, (report.requests * 1000) / report.elapsedMs);
  assert.ok(report.startupMs > 0);
  assert.match(report.checksum, /^[a-f0-9]{64}$/);
  const activity = readFileSync(join(root, 'activity'), 'utf8');
  assert.equal(activity.length, 7);
  assert.match(activity, /3/);
  const output = renderService(report);
  assert.doesNotMatch(output, /SHA-256/);
  assert.match(renderService(report, true), /SHA-256/);
  assert.match(output, /p95/);
  assert.match(output, /HTTP 302/);
  assert.doesNotMatch(output + JSON.stringify({ report, steps }), /PRIVATE/);
});

test('the verifier driver prints only stable evidence and binds it to the scenario', async (t) => {
  const { root, stopped, scenario } = fixture(t);
  const report = await runService(root);
  function run(file) {
    const [executable, ...args] = serviceDriver(file);
    const result = spawnSync(executable, args, {
      cwd: root,
      encoding: 'utf8',
      windowsHide: true,
      timeout: 10000,
      env: { ...process.env, NODE_USE_ENV_PROXY: '1', HTTP_PROXY: 'http://127.0.0.1:1', NO_PROXY: '' },
    });
    assert.equal(result.status, 0, result.stderr);
    assert.doesNotMatch(result.stderr, /PRIVATE/);
    stopped();
    return result.stdout.trim();
  }
  assert.equal(run(), 'service-sha256 ' + report.checksum);
  writeFileSync(join(root, 'second.json'), JSON.stringify({ ...scenario, iterations: 2 }));
  assert.notEqual(run('second.json'), 'service-sha256 ' + report.checksum);
});

test('rejects invalid targets and budgets before executing any server code', async (t) => {
  const { root, file, scenario } = fixture(t);
  const route = scenario.requests[0];
  const requests = (props) => ({ requests: [{ ...route, ...props }] });
  for (const invalid of [
    { ready: 'https://PRIVATE/' },
    { ready: '//PRIVATE' },
    requests({ path: '//PRIVATE' }),
    requests({ path: '/\\PRIVATE' }),
    requests({ path: '/a\r\nPRIVATE' }),
    requests({ path: 'http://PRIVATE/' }),
    requests({ headers: { Host: 'PRIVATE' } }),
    requests({ headers: { 'Transfer-Encoding': 'PRIVATE' } }),
    requests({ headers: { 'X-T': 'PRIVATE\r\n' } }),
    requests({ method: 'GET', json: null }),
    requests({ expect: { status: 100 } }),
    { concurrency: 17 },
    { iterations: 0 },
    { timeoutMs: 200000 },
    { requests: [route, route] },
    { PRIVATE: 'unexpected' },
    { iterations: 1000, requests: Array.from({ length: 11 }, (_, i) => ({ ...route, name: 'r' + i })) },
  ]) {
    writeFileSync(file, JSON.stringify({ ...scenario, ...invalid }));
    await assert.rejects(runService(root), (error) => {
      assert.doesNotMatch(error.message, /PRIVATE/);
      return true;
    });
  }
  writeFileSync(file, '{"PRIVATE"');
  await assert.rejects(runService(root), /valid UTF-8 JSON/);
  await assert.rejects(runService(root, { scenario: '../PRIVATE.json' }), /project-relative/);
  assert.equal(existsSync(join(root, 'running.json')), false);
});

test(
  'rejects changed or unexpected results and always reaps the service',
  { timeout: 30000 },
  async (t) => {
    const { root, file, scenario, stopped } = fixture(t);
    const route = (path, expect) => ({ requests: [{ name: 'lookup', path, expect }] });
    for (const [options, expected] of [
      [{ ...route('/changed'), warmup: 1 }, /changed between iterations/],
      [route('/missing'), /expected HTTP 200, received 404/],
      [route('/PRIVATE?q=PRIVATE', { text: 'PRIVATE wrong' }), /text body mismatch/],
      [route('/changed', { json: 2 }), /JSON body mismatch/],
      [route('/changed', { sha256: 'a'.repeat(64) }), /SHA-256 mismatch/],
      [{ ...route('/large'), maxResponseBytes: 32 }, /exceeds 32 bytes/],
      [{ ready: '/unready', readyTimeoutMs: 900 }, /readiness timed out/],
      [{ ...route('/hang'), requestTimeoutMs: 120 }, /request timed out/],
      [{ ...route('/hang'), timeoutMs: 850 }, /scenario timed out/],
    ]) {
      writeFileSync(file, JSON.stringify({ ...scenario, ...options }));
      await assert.rejects(runService(root), (error) => {
        assert.match(error.message, expected);
        assert.doesNotMatch(error.message, /PRIVATE/);
        return true;
      });
      stopped();
    }
  },
);

test('cancellation ends concurrent in-flight requests and cleans private scratch storage', async (t) => {
  const { root, stopped } = fixture(t, {
    iterations: 16,
    concurrency: 16,
    requests: [{ name: 'stream', path: '/hang' }],
  });
  const controller = new AbortController();
  await assert.rejects(
    runService(root, {
      signal: controller.signal,
      progress: (step) => {
        if (step.startsWith('Measuring')) setTimeout(() => controller.abort(), 50);
      },
    }),
    /cancelled/,
  );
  stopped();
  await assert.rejects(runService(root, { signal: controller.signal }), /cancelled/);
});

test('launch failures and early exits disclose no diagnostics or arguments', async (t) => {
  const { root, file, scenario } = fixture(t, { start: ['PRIVATE-missing-executable'] });
  await assert.rejects(runService(root), /Check the start command/);
  writeFileSync(
    file,
    JSON.stringify({
      ...scenario,
      start: [process.execPath, '-e', "console.error('PRIVATE'); process.exit(7)"],
    }),
  );
  await assert.rejects(runService(root), /exited early \(exit 7\)/);
});

test(
  'the SQLite example and its index patch produce identical observations',
  { timeout: 30000 },
  async (t) => {
    const { root } = fixture(t);
    cpSync(resolve('examples/v4-service'), root, { recursive: true });
    const before = await runService(root);
    assert.equal(before.requests, 48);
    assert.deepEqual(
      before.routes.map((row) => row.status),
      [200, 200, 200, 422],
    );
    const run = (exe, args) => execFileSync(exe, args, { cwd: root, windowsHide: true, stdio: 'pipe' });
    run('git', ['init', '-q']);
    run('git', ['apply', 'index.patch']);
    assert.match(readFileSync(join(root, 'orders.mjs'), 'utf8'), /CREATE INDEX/);
    run(process.execPath, ['check.mjs']);
    const after = await runService(root);
    assert.equal(before.checksum, after.checksum);
  },
);
