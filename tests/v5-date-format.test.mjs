import { strict as assert } from 'node:assert';
import { mkdtempSync, rmSync, writeFileSync, readFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { stripTypeScriptTypes } from 'node:module';
import { catalog, transform } from '../dist/ts/rewrites.js';

const symbol = { file: 'clock.mjs', name: 'parts', line: 1 };
const source = `export function parts(timestamp, locale, zone, month, extras) {
  const format = { month, hour: "2-digit" };
  if (zone) format.timeZone = zone;
  const settings = { year: "numeric", ...format, ...extras };
  return new Intl.DateTimeFormat(locale, settings).formatToParts(new Date(timestamp));
}`;
function rewrite(text = source, target = symbol) {
  const result = transform(text, target);
  assert.equal(result?.rule.id, 'intl-date-format');
  assert.equal(result.rule.strategy, 'cache');
  assert.equal(transform(result.source, target), undefined);
  return result;
}

const compile = (text, intl = Intl) =>
  Function('Intl', '"use strict";' + text.replace('export ', '') + '\nreturn parts;')(intl);
function call(fn, ...args) {
  try {
    return fn(...args);
  } catch (e) {
    return [e.name, e.message];
  }
}

test('date format reuse retains the full locale, date, time zone and options semantics', () => {
  const before = compile(source);
  const after = compile(rewrite().source);
  const sample = Date.UTC(2025, 2, 30, 1);
  for (const time of [0, sample - 1, sample, NaN]) {
    for (const locale of ['en-US', 'de-DE', 'zh-CN', 'xx-ZZ', undefined, ['el-GR'], null]) {
      for (const zone of ['UTC', 'Asia/Tokyo', 'Europe/Rome', 'America/New_York', 'invalid', null]) {
        for (const extra of [
          {},
          { numberingSystem: 'arab' },
          { hour12: true },
          { timeZoneName: 'short' },
        ]) {
          const values = [time, locale, zone, 'long', extra];
          assert.deepEqual(call(after, ...values), call(before, ...values));
        }
      }
    }
  }
  assert.notStrictEqual(after(0, 'en', 'UTC', 'short'), after(0, 'en', 'UTC', 'short'));
});

test('date format reuse bypasses hooks, boxed objects and replacements of the standard constructor', () => {
  const text = rewrite().source;
  const count = (fn) => {
    let reads = 0;
    const obj = {
      get timeZoneName() {
        reads++;
        return 'short';
      },
    };
    const zone = {
      toString() {
        reads++;
        return 'UTC';
      },
    };
    const opt = {
      toString() {
        reads++;
        return 'numeric';
      },
    };
    const locale = {
      get length() {
        reads++;
        return 1;
      },
      0: 'en-US',
    };
    const values = [];
    for (let i = 0; i < 2; i++) {
      values.push(fn(i, locale, 'UTC', 'long', obj));
      values.push(fn(i, 'de-DE', zone, 'long', obj));
      values.push(fn(i, 'it-IT', 'UTC', opt, obj));
    }
    return { reads, values };
  };
  assert.deepEqual(count(compile(text)), count(compile(source)));
  let n = 0;
  const ctrl = compile(text, {
    DateTimeFormat: class {
      constructor() {
        this.id = ++n;
      }
      formatToParts() {
        return this.id;
      }
    },
  });
  assert.equal(ctrl(0, 'de', 'UTC', 'long'), 1);
  assert.equal(ctrl(0, 'de', 'UTC', 'long'), 2);
});

test('a preinstalled Intl proxy can deny inspection without masking errors from the original call', () => {
  const text = rewrite().source;
  const original = globalThis.Intl;
  let ctor = original.DateTimeFormat;
  let reads = 0;
  let probes = 0;
  try {
    globalThis.Intl = new Proxy(original, {
      getOwnPropertyDescriptor(target, key) {
        if (key === 'DateTimeFormat') {
          probes++;
          throw new Error('inspection denied');
        }
        return Reflect.getOwnPropertyDescriptor(target, key);
      },
      get(target, key) {
        if (key !== 'DateTimeFormat') return Reflect.get(target, key);
        reads++;
        return ctor;
      },
    });
    const before = compile(source);
    const after = compile(text);
    for (const [timestamp, zone] of [
      [0, 'UTC'],
      [0, 'invalid'],
      [NaN, 'UTC'],
    ]) {
      const args = [timestamp, 'en-US', zone, 'long'];
      assert.deepEqual(call(after, ...args), call(before, ...args));
    }
    assert.equal(reads, 6);
    const failure = new Error('formatter failed');
    let attempts = 0;
    ctor = class {
      constructor() {
        attempts++;
        throw failure;
      }
    };
    assert.throws(
      () => after(0, 'en-US', 'UTC', 'long'),
      (error) => error === failure,
    );
    assert.equal(attempts, 1);
    assert.equal(probes, 1);
  } finally {
    globalThis.Intl = original;
  }
});

test('date formatting preserves constructor errors and falls back without reading custom WeakRef hooks', () => {
  const before = compile(source);
  const after = compile(rewrite().source);
  const check = () => {
    const args = [0, 'en-US', 'UTC', 'long', {}];
    assert.deepEqual(call(after, ...args), call(before, ...args));
  };
  const original = Object.getOwnPropertyDescriptor(Intl, 'DateTimeFormat');
  const weak = Object.getOwnPropertyDescriptor(globalThis, 'WeakRef');
  let reads = 0;
  try {
    for (const value of [undefined, {}, () => {}, class {}]) {
      Object.defineProperty(Intl, 'DateTimeFormat', { configurable: true, value });
      check();
    }
    Object.defineProperty(Intl, 'DateTimeFormat', {
      configurable: true,
      get() {
        ++reads;
        return original.value;
      },
    });
    check();
    assert.equal(reads, 2);
    Object.defineProperty(Intl, 'DateTimeFormat', original);
    Object.defineProperty(globalThis, 'WeakRef', {
      configurable: true,
      get() {
        ++reads;
        throw new Error('unavailable');
      },
    });
    check();
    assert.equal(reads, 2);
  } finally {
    Object.defineProperty(Intl, 'DateTimeFormat', original);
    Object.defineProperty(globalThis, 'WeakRef', weak);
  }
});

test('date format reuse needs an immediate nonescaping receiver, a private module and fresh plain options', () => {
  for (const unsafe of [
    source.replace('export ', ''),
    source.replace('locale, settings', 'locale, extras'),
    source.replace('const settings', 'let settings'),
    source.replace('...extras', 'get foo() { throw Error() }'),
    source.replace('...extras', '__proto__: extras'),
    source.replace('const settings', 'const Intl=extras; const settings'),
    source.replace('return new', 'observe(settings); return new'),
    source.replace('return new', 'return eval("other") || new'),
    source
      .replace('return new', 'const value = new')
      .replace('.formatToParts', '; return value.formatToParts'),
    source.replace('formatToParts', 'resolvedOptions'),
    source + '\nconst Map = null;',
    source + '\nIntl.DateTimeFormat.prototype.formatToParts = something;',
  ]) {
    assert.equal(transform(unsafe, symbol), undefined, unsafe);
  }
});

test('the measured catalog and the patch agree and typed modules still parse', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'fa clock '));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, symbol.file), source);
  const hot = [{ symbol, known: true, calls: 12, self: 0.25 }];
  catalog({ hot, issues: [] }, dir);
  assert.deepEqual(hot[0].rewrites, [rewrite().rule]);
  const ts = source
    .replace(
      'timestamp, locale, zone, month, extras',
      'timestamp: number, locale: string, zone: string, month: "long", extras: Intl.DateTimeFormatOptions',
    )
    .replace('const format =', 'const format: Intl.DateTimeFormatOptions =')
    .replace('const settings =', 'const settings: Intl.DateTimeFormatOptions =')
    .replaceAll('\n', '\r\n');
  const next = rewrite(ts, { ...symbol, file: 'clock.ts' }).source;
  assert.ok(!next.replaceAll('\r\n', '').includes('\n'));
  assert.deepEqual(
    compile(stripTypeScriptTypes(next))(0, 'ar', 'Asia/Tokyo', 'long', {}),
    compile(source)(0, 'ar', 'Asia/Tokyo', 'long', {}),
  );
  writeFileSync(join(dir, 'before.ts'), ts);
  writeFileSync(join(dir, 'after.ts'), next);
  const tsc = fileURLToPath(new URL('../node_modules/typescript/bin/tsc', import.meta.url));
  const result = spawnSync(
    process.execPath,
    [
      tsc,
      '--ignoreConfig',
      '--target',
      'ES2020',
      '--strict',
      '--noUncheckedIndexedAccess',
      '--skipLibCheck',
      '--declaration',
      '--emitDeclarationOnly',
      '--rootDir',
      '.',
      '--outDir',
      'declarations',
      'before.ts',
      'after.ts',
    ],
    { cwd: dir, encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const declaration = (name) => readFileSync(join(dir, 'declarations', name + '.d.ts'), 'utf8');
  assert.equal(declaration('after'), declaration('before'));
});
