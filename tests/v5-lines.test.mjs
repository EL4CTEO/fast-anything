import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const cli = resolve('dist/cli.js');
const has = (tool, arg) => spawnSync(tool, [arg]).status === 0;
const python = ['python3', 'python'].find((tool) => has(tool, '--version'));

const programs = {
  node: {
    argv: [process.execPath, 'app.mjs'],
    files: {
      'app.mjs': `function find(list, wanted) {
  for (const item of list) if (item === wanted) return true;
  return false;
}
function work(size) {
  const list = Array.from({ length: size }, (_, i) => i);
  let count = 0;
  for (const item of list) {
    if (find(list, item)) count++;
  }
  return count;
}
console.log(work(20000));
`,
    },
    // The loop itself, and in the caller the line with the call.
    hot: { find: 2, work: 9 },
  },
  python: {
    skip: !python,
    argv: [python, 'app.py'],
    files: {
      'app.py': `def find(items, wanted):
    for item in items:
        if item == wanted:
            return True
    return False


def work(size):
    items = list(range(size))
    count = 0
    for item in items:
        if find(items, item):
            count += 1
    return count


print(work(5000))
`,
    },
    hot: { find: [2, 3], work: 12 },
  },
  go: {
    skip: !has('go', 'version'),
    argv: ['go', 'run', '.'],
    files: {
      'go.mod': 'module lines\n\ngo 1.24\n',
      'main.go': `package main

import "fmt"

func find(list []int, wanted int) bool {
	for _, item := range list {
		if item == wanted {
			return true
		}
	}
	return false
}

func main() {
	list := make([]int, 60000)
	for i := range list {
		list[i] = i
	}
	count := 0
	for _, item := range list {
		if find(list, item) {
			count++
		}
	}
	fmt.Println(count)
}
`,
    },
    hot: { find: [6, 7], main: 21 },
  },
};

for (const [name, { skip, argv, files, hot }] of Object.entries(programs))
  test('a scan names the lines that take the time · ' + name, { skip }, (t) => {
    const box = mkdtempSync(join(tmpdir(), 'fast lines '));
    t.after(() => rmSync(box, { recursive: true, force: true, maxRetries: 5 }));
    const root = mkdtempSync(join(box, 'app '));
    for (const [file, text] of Object.entries(files)) writeFileSync(join(root, file), text);
    for (const args of [
      ['init', '-q'],
      ['add', '-A'],
      ['-c', 'user.name=t', '-c', 'user.email=t@example.invalid', 'commit', '-qm', 'x'],
    ])
      assert.equal(spawnSync('git', args, { cwd: root }).status, 0);
    const env = { ...process.env, FAST_ANYTHING_HOME: join(box, 'home') };
    const run = (...args) =>
      spawnSync(process.execPath, [cli, ...args], { cwd: root, encoding: 'utf8', env });
    const done = run('scan', '--json', '--', ...argv);
    assert.equal(done.status, 0, done.stderr);
    const { scan, session } = JSON.parse(done.stdout);
    for (const [fn, lines] of Object.entries(hot)) {
      const row = scan.hot.find((h) => h.symbol.name === fn);
      assert.ok([lines].flat().includes(row.lines[0][0]), fn + ': ' + JSON.stringify(row));
      assert.ok(row.lines[0][1] > row.share * 0.3 && row.lines[0][1] <= 1, JSON.stringify(row));
    }
    const first = scan.opportunities.find((o) => o.focus.name === 'find');
    const file = Object.values(files).at(-1).split('\n');
    assert.equal(first.lines[0].code, file[first.lines[0].line - 1].trim());
    const shown = run('context', '--session', session, '--focus', first.focus.file + '::find').stdout;
    assert.ok(shown.includes(first.lines[0].code), shown);
    // The text of the program is shown and not kept.
    const saved = readFileSync(join(box, 'home', ...findSession(join(box, 'home'), session)), 'utf8');
    assert.ok(!saved.includes(first.lines[0].code), 'the session holds source text');
  });

function findSession(home, id) {
  const { stdout } = spawnSync(
    process.execPath,
    [
      '-e',
      `console.log(JSON.stringify(require('fs').readdirSync(process.argv[1], { recursive: true })))`,
      home,
    ],
    { encoding: 'utf8', maxBuffer: 1 << 26 },
  );
  const path = JSON.parse(stdout).find((p) => p.includes(id) && /session\.json$/.test(p));
  assert.ok(path, 'no saved session');
  return [path];
}
