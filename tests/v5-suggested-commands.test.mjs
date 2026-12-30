import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { action, printArg } from '../dist/commands.js';

const windows = process.platform === 'win32';

/** Prints its arguments as JSON in ASCII, so no console code page changes them. */
const echo = `console.log(JSON.stringify(process.argv.slice(2)).replace(/[^ -~]/g,
  (c) => '\\\\u' + c.charCodeAt(0).toString(16).padStart(4, '0')));`;

/** The arguments a program receives when the suggested line is run in Windows PowerShell. */
function received(t, line) {
  const root = mkdtempSync(join(tmpdir(), 'fa-line-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  writeFileSync(join(root, 'echo.js'), echo);
  // A byte order mark tells Windows PowerShell that the script is UTF-8.
  writeFileSync(join(root, 'line.ps1'), '\ufeff' + line('node echo.js') + '\r\n');
  const out = execFileSync(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', 'line.ps1'],
    { cwd: root, encoding: 'utf8', windowsHide: true },
  );
  return out.trim().split(/\r?\n/);
}

test('a file name with a quote in it cannot end the quoted argument', { skip: !windows }, (t) => {
  // PowerShell takes each of these as a single quote.
  const values = ["'", '\u2018', '\u2019', '\u201a', '\u201b'].map(
    (quote) => 'a' + quote + '; Write-Output INJECTED; #',
  );
  const out = received(t, (program) => program + ' ' + values.map(printArg).join(' '));
  assert.equal(out.length, 1, out.join('\n'));
  assert.deepEqual(JSON.parse(out[0]), values);
});

// `npm install` puts a fast.ps1 on PATH, and PowerShell prefers it to fast.cmd.
test('a suggested command reaches the fast.ps1 that npm installs as written', { skip: !windows }, (t) => {
  const args = [
    'scale',
    '--sizes',
    '100,200,400',
    '--',
    'node',
    '-p:Configuration=Release',
    '-Dfoo.bar=1',
    '@acme',
    '--',
    '{n}',
  ];
  const out = received(
    t,
    (program) =>
      'Set-Content shim.ps1 \'& node "$PSScriptRoot\\echo.js" $args\'\r\n./shim.ps1 ' +
      args.map(printArg).join(' '),
  );
  assert.deepEqual(JSON.parse(out[0]), args);
});

const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));

/** What `fast` says in an empty project. Every case here stops before a command could run. */
function said(t, ...args) {
  const root = mkdtempSync(join(tmpdir(), 'fa-said-'));
  const home = mkdtempSync(join(tmpdir(), 'fa-said-home-'));
  t.after(() => {
    rmSync(root, { recursive: true, force: true });
    rmSync(home, { recursive: true, force: true });
  });
  return spawnSync(process.execPath, [cli, ...args], {
    cwd: root,
    encoding: 'utf8',
    env: { ...process.env, FAST_ANYTHING_HOME: home },
  }).stderr;
}

test('a list that PowerShell joined with spaces is still a list', (t) => {
  const sizes = said(t, 'scale', '--sizes', '100 200 400');
  assert.match(sizes, /Add the command after --/);
  const compare = said(t, 'compare', 'abc def', 'ghi');
  assert.match(compare, /No session abc/);
});

test('a command that lost its -- says how to keep it', { skip: !windows }, (t) => {
  assert.match(said(t, 'scan', 'node', 'bench.mjs'), /fast scan "--" node bench\.mjs\. PowerShell drops/);
  assert.match(said(t, 'scan', 'node', '--expose-gc', 'bench.mjs'), /write "--" first/);
  assert.doesNotMatch(said(t, 'scan', '--qiuck'), /PowerShell/);
});

test('suggestions keep leading dashes in string values and leave the measured argv untouched', () => {
  const values = { workload: '-app', also: ['-x.ts', 'y.ts'] };
  const measure = ['node', 'bench.js', '--json'];
  const item = action('optimize', 'Measure', { ...values, argv: measure });
  const result = parseArgs({
    args: item.argv.slice(2),
    options: { workload: { type: 'string' }, also: { type: 'string', multiple: true } },
    allowPositionals: true,
  });
  assert.deepEqual({ ...result.values }, values);
  assert.deepEqual(result.positionals, measure);
  assert.deepEqual(item.args.argv, measure);
});
