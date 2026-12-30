import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { SourceMap } from 'node:module';
import { transformSync } from 'esbuild';
import { parse } from '@babel/parser';
import { TraceMap, eachMapping } from '@jridgewell/trace-mapping';
import { mapEmitted } from '../dist/ts/emitted.js';
import { Vault } from '../dist/workspace.js';

const rt = new URL('../crates/fa-lang-node/rt/', import.meta.url);
const require = createRequire(new URL('probe.cjs', rt));
const { relayout, decode, encode } = require('./layout.cjs');
const wrap = require('./wrap.cjs');
const loader = pathToFileURL(createRequire(import.meta.url).resolve('tsx')).href;
const tmp = mkdtempSync(join(tmpdir(), 'source lines è-'));
process.env.FAST_ANYTHING_HOME = join(tmp, 'state');
test.after(() => rmSync(tmp, { recursive: true, force: true, maxRetries: 5 }));

// The source of a module that puts breaks where they could hurt.
const tricky = `type Row = { id: number; tags?: string[] };
export function find(rows: Row[], id: number): Row | undefined {
  for (const row of rows)
    if (
      row.id === id
    )
      return (
        row
      );
  return undefined;
}
export class Shop<T> {
  static
    #made = 0;
  get
    size() { return this.list.length; }
  constructor(private list: T[] = []) { Shop.#made++; }
  async *walk() {
    outer: for (const x of this.list) {
      for (let i = 0; i < 3; i++) {
        if (i
          > 1) continue outer;
        yield (
          [x, i]
        );
      }
    }
  }
}
const nested = (a: number) => \`<\${a}{;\${[a, a + 1]
  .map((n) => \`(\${n};
 \${n}\`)
  .join(',')}>;
{\`;
export const text = nested(4) + 'x;{y' + /[;{/]\\/;/g
  .source;
let n = 1;
export const steps = [
  n++,
  --n,
  -(-n),
  n / 2 / 1,
];
export const pick = async (v: Row) =>
  ({ ...v, tags: v.tags ??
    [] });
`;
const minify = (text, file) =>
  transformSync(text, {
    loader: 'ts',
    minifyWhitespace: true,
    keepNames: true,
    sourcemap: 'inline',
    sourcefile: file,
    target: 'node22',
  }).code;
const tokens = (text) =>
  parse(text, { sourceType: 'module', tokens: true })
    .tokens.filter((t) => !String(t.type).startsWith('Comment'))
    .map((t) => (t.type.label ?? t.type) + ' ' + String(t.value ?? ''));

test('a module printed on one line gets its lines back and stays the same program', async () => {
  const file = join(tmp, 'tricky.ts');
  const one = minify(tricky, file);
  assert.ok(one.split('\n').length < 12);
  const laid = relayout(file, one, '', wrap);
  assert.deepEqual(tokens(laid.text), tokens(one));
  const load = (text) => import('data:text/javascript;base64,' + Buffer.from(text).toString('base64'));
  const [before, after] = await Promise.all([load(one), load(laid.text)]);
  assert.deepEqual({ text: after.text, steps: after.steps }, { text: before.text, steps: before.steps });
  const all = async (m) => {
    const out = [];
    for await (const x of new m.Shop(['a', 'b']).walk()) out.push(x);
    return { out, row: m.find([{ id: 1 }, { id: 2 }], 2), pick: await m.pick({ id: 3 }) };
  };
  assert.deepEqual(await all(after), await all(before));

  // Each piece of the program is still mapped to the same place of the source.
  const places = (text) => {
    const lines = text.split('\n');
    const starts = lines.map(
      (
        (at) => (line) =>
          (at += line.length + 1) - line.length - 1
      )(0),
    );
    const bare = [...text]
      .map((c, i) => (c === '\n' ? 0 : 1))
      .reduce((sum, x) => (sum.push(sum.at(-1) + x), sum), [0]);
    const out = [];
    const url = /base64,(\S+)/.exec(text)[1];
    eachMapping(new TraceMap(Buffer.from(url, 'base64').toString()), (m) =>
      out.push([bare[starts[m.generatedLine - 1] + m.generatedColumn], m.originalLine, m.originalColumn]),
    );
    return out;
  };
  assert.deepEqual(places(laid.text), places(one));
  const row = laid.text.split('\n').findIndex((line) => line.includes('row.id===id')) + 1;
  assert.equal(laid.lines[row - 1], 5);
});

test('text put in front of a module gets a line of its own', () => {
  const file = join(tmp, 'lead.ts');
  const laid = relayout(file, minify('export const a = 1;\nexport const b = 2;\n', file), 'lead();', wrap);
  assert.match(laid.text, /^lead\(\);\n/);
  assert.equal(laid.lines[0], 0);
  assert.equal(laid.find(1, 3), 0);
  const second = laid.text.split('\n').findIndex((line) => line.includes('b=2')) + 1;
  assert.equal(laid.find(second, 0), 2);
});

test('a module without a map of its own is left alone', () => {
  const file = join(tmp, 'other.ts');
  const own = minify('export const a = 1;\nexport const b = 2;\n', file);
  assert.equal(relayout(join(tmp, 'elsewhere.ts'), own, '', wrap), null);
  assert.equal(relayout(file, own.replace(/\/\/# source[\s\S]*/, ''), '', wrap), null);
  assert.equal(relayout(file, minify('export const a = 1, b = 2;', file), '', wrap), null);
  const mapping = 'AAAA,SAASA,EAAEC;;ACAF,gBgCAiC';
  assert.equal(encode(decode(mapping)), mapping);
  assert.deepEqual(decode('AAAA;AACA')[1], [[0, 0, 1, 0]]);
  assert.ok(new SourceMap({ version: 3, sources: ['a'], names: [], mappings: mapping }));
});

function profile(name, files, entry) {
  const root = join(tmp, name);
  const out = join(root, 'out');
  mkdirSync(out, { recursive: true });
  for (const [file, text] of Object.entries(files)) writeFileSync(join(root, file), text);
  const spec = join(out, 'spec.json');
  writeFileSync(
    spec,
    JSON.stringify({ version: 1, mode: 'profile', root, out_dir: out, interval_s: 0.0005 }),
  );
  const run = spawnSync(process.execPath, ['--import', loader, entry], {
    cwd: root,
    encoding: 'utf8',
    env: {
      ...process.env,
      FAST_PROBE_SPEC: spec,
      TSX_DISABLE_CACHE: '1',
      NODE_OPTIONS:
        '--require ' + JSON.stringify(fileURLToPath(new URL('probe.cjs', rt)).replaceAll('\\', '/')),
    },
  });
  assert.equal(run.status, 0, run.stderr);
  const report = readdirSync(out)
    .filter((file) => file.startsWith('probe-'))
    .map((file) => JSON.parse(readFileSync(join(out, file), 'utf8')))
    .sort((a, b) => b.functions.length - a.functions.length)[0];
  return { report, stdout: run.stdout };
}
const busy = `export type Sum = { value: number };

// The line that does the work is the ninth.
export function spin(
  times: number,
): Sum {
  let value = 0;
  for (let i = 0; i < times; i++) {
    value = Math.imul(value ^ i, 16777619) + ((value >>> 13) % 7);
  }
  return { value };
}
`;
for (const type of ['module', 'commonjs'])
  test('the lines of a TypeScript function run by tsx are those of its source: ' + type, () => {
    const { report, stdout } = profile(
      type,
      {
        'package.json': JSON.stringify({ type }),
        'work.ts': busy,
        'main.ts':
          "import { spin } from './work';\nconsole.log(spin(9e7).value !== 0.5);\nconsole.log(new Error('x').stack!.includes('main.ts:3:'));\n",
      },
      'main.ts',
    );
    assert.equal(stdout, 'true\ntrue\n');
    const fn = report.functions.find((f) => f.name === 'spin');
    assert.equal(fn.file, 'work.ts');
    assert.equal(fn.line, 4);
    assert.ok([8, 9].includes(fn.lines[0][0]), JSON.stringify(fn.lines));
    assert.ok(
      fn.lines.every(([line]) => line >= 4 && line <= 12),
      JSON.stringify(fn.lines),
    );
    const sum = fn.lines.reduce((all, [, seconds]) => all + seconds, 0);
    assert.ok(Math.abs(sum - fn.self_s) < 1e-6 + fn.self_s * 0.02, `${sum} of ${fn.self_s}`);
  });

test('the lines of a built file are moved to its TypeScript source', async () => {
  const root = join(tmp, 'built');
  mkdirSync(join(root, 'src'), { recursive: true });
  const source = `export type A = string;

export function active(
  items: string[],
) {
  let n = 0;
  for (const item of items) n += item.length;
  return n;
}
`;
  writeFileSync(join(root, 'src/index.ts'), source);
  const { base } = await new Vault(root).snapshot();
  mkdirSync(join(base, 'dist'));
  const emit = (minifyWhitespace) => {
    const built = transformSync(source, {
      loader: 'ts',
      sourcemap: true,
      sourcefile: '../src/index.ts',
      minifyWhitespace,
    });
    writeFileSync(join(base, 'dist/index.js'), built.code + '//# sourceMappingURL=index.js.map\n');
    writeFileSync(join(base, 'dist/index.js.map'), built.map);
    return built.code.split('\n');
  };
  const scan = (line, lines) => {
    const hot = [{ symbol: { file: 'dist/index.js', name: 'active', line }, known: true, lines }];
    const found = { level: 'replay', built: true, hot, issues: [], notes: [] };
    mapEmitted(found, base);
    return found.hot[0];
  };
  const code = emit(false);
  const at = (text) => code.findIndex((line) => line.includes(text)) + 1;
  const moved = scan(at('function active'), [
    [at('+='), 0.5],
    [at('let n'), 0.1],
  ]);
  assert.equal(moved.mapping, 'sourcemap');
  assert.deepEqual(moved.lines, [
    [7, 0.5],
    [6, 0.1],
  ]);
  // All on one line: nothing can be said about any of them.
  emit(true);
  const flat = scan(1, [[1, 0.6]]);
  assert.equal(flat.mapping, 'sourcemap');
  assert.equal(flat.lines, undefined);
});

test('the constructor V8 names after its class is found as that constructor', () => {
  const file = join(tmp, 'ctor.cjs');
  writeFileSync(
    file,
    `function busy() {
  const end = performance.now() + 80;
  let n = 0;
  while (performance.now() < end) for (let i = 0; i < 1000; i++) n += i;
  return n;
}
class Box {
  items = [];
  constructor() {
    const end = performance.now() + 120;
    while (performance.now() < end) for (let i = 0; i < 1000; i++) this.total = i;
  }
}
class Plain {
  value = busy();
}
function Old() {
  const end = performance.now() + 120;
  while (performance.now() < end) for (let i = 0; i < 1000; i++) this.total = i;
}
const inspector = require('node:inspector');
const session = new inspector.Session();
session.connect();
session.post('Profiler.enable', () =>
  session.post('Profiler.start', () => {
    new Box();
    new Plain();
    new Old();
    session.post('Profiler.stop', (error, { profile }) => {
      const frames = profile.nodes.map((node) => node.callFrame);
      const ours = frames.filter((frame) => frame.url.endsWith('ctor.cjs'));
      console.log(JSON.stringify(ours.map((frame) => [frame.functionName, frame.lineNumber + 1])));
    });
  }),
);
`,
  );
  const done = spawnSync(process.execPath, [file], { encoding: 'utf8' });
  assert.equal(done.status, 0, done.stderr);
  const names = JSON.parse(done.stdout).map(([name, line]) => wrap.qualify(file, name, line));
  assert.ok(names.includes('Box.constructor'), done.stdout);
  // A plain function, and a class with no constructor to point at, keep their own names.
  assert.ok(names.includes('Old') && names.includes('busy'), done.stdout);
  assert.ok(!names.includes('Plain.constructor'), done.stdout);
});
