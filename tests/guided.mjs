// Drives the guided menu with keys, in a fresh Node process so raw input cannot alter the test runner.
// Usage: node tests/guided.mjs noise|compare|back
import assert from 'node:assert/strict';
import { PassThrough } from 'node:stream';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { stripVTControlCharacters } from 'node:util';

const mode = process.argv[2];
const cli = fileURLToPath(new URL('../dist/cli.js', import.meta.url));
const box = mkdtempSync(join(tmpdir(), 'fa-guided-'));
const project = join(box, 'project');
mkdirSync(project);
writeFileSync(
  join(project, 'work.mjs'),
  'let s = 0;\nfor (let i = 0; i < 200000; i++) s += i % 7;\nconsole.log(s);\n',
);
process.env.FAST_ANYTHING_HOME = join(box, 'home');
process.on('exit', () => rmSync(box, { force: true, recursive: true, maxRetries: 4 }));

if (mode === 'compare') {
  // Compare needs two saved scans of one command.
  for (let i = 0; i < 2; i++) {
    const scan = spawnSync(
      process.execPath,
      [cli, '--cwd', project, 'scan', '--quick', '--', process.execPath, 'work.mjs'],
      {
        encoding: 'utf8',
        windowsHide: true,
        timeout: 60000,
      },
    );
    assert.equal(scan.status, 0, scan.stderr + scan.stdout);
  }
}

const input = new PassThrough();
const output = process.stdout;
input.isTTY = true;
input.isRaw = false;
input.setRawMode = function (value) {
  this.isRaw = value;
  return this;
};
Object.defineProperty(process, 'stdin', { value: input });
for (const [key, value] of Object.entries({ isTTY: true, rows: 24, columns: 100 }))
  Object.defineProperty(output, key, { value, writable: true });
process.env.TERM = 'xterm-256color';
process.env.FAST_ANYTHING_LOGO = 'plain';
process.env.NO_COLOR = '1';
delete process.env.FORCE_COLOR;

let screen = '';
// Each step waits for a prompt on the screen and then types its keys. `/word` searches the menu.
const steps =
  mode === 'noise'
    ? [
        ['What would you like to do?', '/proven\r'],
        ['What should we measure?', '\r'],
        ['Enter a command that finishes', 'node work.mjs\r'],
        ['Measure in a copy?', '\r'],
        ['What next?', '/quit\r'],
      ]
    : mode === 'back'
      ? [
          // Go back from every prompt twice, then leave from the first menu.
          ['What would you like to do?', '/fewer\r'],
          ['Which resource should we reduce?', '\r'],
          ['What should we measure?', '\r'],
          ['› ', '\r'],
          ['What should we measure?', '\r'],
          ['› ', 'node work.mjs' + ' long-argument'.repeat(9) + '\r'],
          ['Test changes in a copy', '2\r'],
          ['What should we measure?', '\x1b'],
          ['What would you like to do?', '/quit\r'],
        ]
      : [
          ['Last run', '/two scans\r'],
          ['What next?', '/quit\r'],
        ];
const deadline = setTimeout(() => {
  throw Error(
    'Missing keyboard step ' + steps[0]?.[0] + ': ' + stripVTControlCharacters(screen).slice(-900),
  );
}, 90000);
output.write = (chunk) => {
  const message = String(chunk);
  screen += message;
  if (!steps.length || !message.includes(steps[0][0])) return true;
  const [, keys] = steps.shift();
  setImmediate(() => {
    input.write(keys);
    if (!steps.length) clearTimeout(deadline);
  });
  return true;
};
// What a real terminal would still show, scrollback included.
function replay(text, cols) {
  const rows = [[]];
  let y = 0,
    x = 0;
  const row = () => (rows[y] ??= []);
  for (const [token, count, code] of text.matchAll(/\x1b\[\??([\d;]*)([A-Za-z])|[^\x1b]/gu)) {
    if (code === 'A') y = Math.max(0, y - Number(count || 1));
    else if (code === 'B') y += Number(count || 1);
    else if (code === 'C') x += Number(count || 1);
    else if (code === 'D') x = Math.max(0, x - Number(count || 1));
    else if (code === 'G') x = Number(count || 1) - 1;
    else if (code === 'J') {
      row().length = Math.min(row().length, x);
      rows.length = y + 1;
    } else if (code === 'K') row().length = count === '2' ? 0 : Math.min(row().length, x);
    else if (code) continue;
    else if (token === '\r') x = 0;
    else if (token === '\n') {
      y++;
      x = 0;
      row();
    } else {
      if (x >= cols) {
        y++;
        x = 0;
      }
      row()[x++] = token;
    }
  }
  return rows
    .map((r) =>
      Array.from(r, (c) => c ?? ' ')
        .join('')
        .trimEnd(),
    )
    .join('\n');
}
process.argv = [process.execPath, cli, '--cwd', project];
await import(pathToFileURL(cli).href);
process.on('beforeExit', () => {
  const text = stripVTControlCharacters(screen);
  assert.equal(steps.length, 0, 'unfinished steps: ' + steps.map((s) => s[0]));
  if (mode === 'noise') {
    // Compare is not offered before two scans are saved.
    assert.doesNotMatch(text.slice(0, text.indexOf('What should we measure?')), /Compare two scans/);
    assert.match(text, /Noise {2}\/ {2}63 runs/);
    assert.match(text, /Smallest gain/);
    assert.match(text, /Rating/);
  } else if (mode === 'back') {
    const left = replay(screen, 100);
    assert.match(left, /Fast Anything|FAST ANYTHING/i);
    assert.doesNotMatch(
      left,
      /No saved commands|Enter a command|Example|Keep a saving|Run {2}|trusted|›|long/,
    );
  } else {
    assert.match(text, /Total .* → .*/);
    assert.match(text, /Before {3}\S+/);
    assert.match(text, /After {4}\S+/);
    // The one caveat depends on what the machine did between the two scans.
    assert.match(text, /One scan each is not a\s+proof|not\s+called\s+faster\s+or\s+slower/);
  }
  assert.equal(input.isRaw, false);
  assert.equal(input.listenerCount('keypress'), 0);
});
