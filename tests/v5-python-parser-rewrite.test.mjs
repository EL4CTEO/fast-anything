import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'fa parser '));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const kind = 'python-delimited-scan';

async function catalog(sources, dir = root) {
  const hot = sources.map((source, i) => {
    const file = 'parser' + i + '.py';
    const line = source.split('\n').findIndex((line) => line.trimStart().startsWith('def scan(')) + 1;
    writeFileSync(join(dir, file), source);
    return { symbol: { file, line, name: 'scan' }, sampled: true, known: true, self: 0.6, total: 0.7 };
  });
  await catalogPython({ hot }, dir);
  return hot.map(({ symbol, rewrites }) => ({ symbol, rule: rewrites?.find((r) => r.id === kind) }));
}

async function rewrite(source) {
  const [{ symbol, rule }] = await catalog([source]);
  assert.ok(rule, source);
  const edited = await transformPython(source, symbol, rule);
  assert.ok(edited && edited.includes('_fa_scanner.finditer('), source);
  return { symbol, rule, edited };
}

function compare(source, edited, body) {
  const literal = (text) => JSON.stringify(text.replace(/^\ufeff/, ''));
  const input = `before, after = {}, {}
exec(${literal(source)}, before)
exec(${literal(edited)}, after)
${body}`;
  execFileSync(python, ['-I', '-S', '-B', '-bb', '-X', 'utf8', '-'], {
    cwd: root,
    input,
    encoding: 'utf8',
    timeout: 20000,
  });
}

const lazy = String.raw`from math import *
_rx = None
def scan(text, limit=None):
    """Keep offsets, including the final empty field."""
    global _rx
    if _rx is None:
        import re
        _rx = re.compile(r"(.*?(?:\r\n|\n|\r|$))")
    rows = []
    for numéro, token in enumerate(_rx.finditer(text), 1):  # ordered
        if limit is not None and numéro > limit:
            break
        rows.append((token[0], token.group(1), token.span()))
    return rows
`;
const lexer = String.raw`import re
rx = re.compile('.*?\n')
def scan(text):
    for item in rx.finditer(text):
        yield item.start(), item.group(), item.end()
`;

check('lazy parser preserves captures, limits, CRLF and the original shared pattern', async () => {
  const source = '\ufeff' + lazy.replaceAll('\n', '\r\n');
  const { symbol, rule, edited } = await rewrite(source);
  assert.equal(rule.line, 10);
  assert.ok(edited.startsWith(source.slice(0, source.indexOf('    for numéro'))));
  assert.ok(
    edited.endsWith(source.slice(source.indexOf('    for numéro')).replace('_rx.', '_fa_scanner.')),
  );
  assert.ok(!edited.replaceAll('\r\n', '').includes('\n'));
  assert.equal(await transformPython(edited, symbol, rule), undefined);
  assert.equal(await transformPython(source, symbol, { ...rule, line: 9 }), undefined);
  compare(
    source,
    edited,
    String.raw`
import itertools, re, sys
seen = []
def inspect(frame, event, result):
    if event == 'return' and frame.f_code is after['scan'].__code__:
        seen.append(frame.f_locals['_fa_scanner'])
sys.setprofile(inspect)
after['scan']('a\nb')
sys.setprofile(None)
assert seen[0].pattern.startswith('([^') and seen[0] is not after['_rx']
for n in range(6):
    for chars in itertools.product('a\r\n\f\u2028雪', repeat=n):
        text = ''.join(chars)
        for limit in (None, -1, 0, 1, 4):
            assert before['scan'](text, limit) == after['scan'](text, limit), (text, limit)
assert before['_rx'] is after['_rx']
def custom(iterator, start):
    for i, token in enumerate(iterator, start):
        assert token.re is after['_rx']
        yield i, token
after['enumerate'] = custom
assert before['scan']('a\r\nb') == after['scan']('a\r\nb')
`,
  );
});

check(
  'lexer keeps positions, unmatched tails and fallback for other flags or custom matchers',
  async () => {
    for (const pattern of [String.raw`.*?\n`, '(.*?)(?:,|;|$)', '.*?:']) {
      const source = lexer.replace(String.raw`.*?\n`, pattern);
      const { edited } = await rewrite(source);
      compare(
        source,
        edited,
        String.raw`
import itertools, re
def check(text):
    def outcome(ns):
        try:
            return list(ns['scan'](text))
        except Exception as e:
            return type(e), str(e)
    assert outcome(before) == outcome(after), text
for n in range(5):
    for chars in itertools.product('x,;:\n\r\ud800', repeat=n):
        check(''.join(chars))
for text in (None, b'wrong type', '😀\nlast', 'a' * 2000 + ';'):
    check(text)
class Custom:
    def __getattr__(self, name):
        raise AssertionError(name)
    def finditer(self, text):
        return re.finditer(r'x+', text)
for other in (Custom(), re.compile(before['rx'].pattern, re.S), re.compile(r'[,:]+')):
    before['rx'] = after['rx'] = other
    check('xx\n,;:xx\n')
    assert after['rx'] is other
`,
      );
    }
  },
);

check('rejects uncertain delimiters, escaping matches, altered bindings and shadowed re', async () => {
  const sources = [
    ...[String.raw`.*?\r\n`, '.*?(?:a|bc)', '.*?(?:x|)', '.*?[^x]', '.*?$', '.+?,', '.*?a.*?b'].map(
      (pattern) => lexer.replace(String.raw`.*?\n`, pattern),
    ),
    lexer.replace("')", "', re.S)"),
    lexer.replace('item.group()', 'item'),
    lexer.replace('item.group()', 'item.re.pattern'),
    lexer.replace('item.group()', 'locals()'),
    lexer.replace('item.group()', 'keep(item)'),
    lexer.replace('item.group()', 'item.group'),
    lexer.replace('    for item', '    global item\n    for item'),
    lexer.replace('scan(text)', 'scan(text, _fa_scanner)'),
    lexer.replace('scan(text)', 'scan(text, rx)'),
    lexer.replace('import re', 'import re\nre.compile = custom'),
    lexer.replace('    for item', '    _fa_re = custom\n    for item'),
    lazy.replace('import re', 'import re as other'),
    lazy.replace('limit=None', 'limit=None, enumerate=custom'),
    lazy.replace('_rx = None', '_rx = other'),
    lazy.replace('global _rx', 'global _rx, token'),
  ];
  const result = await catalog(sources);
  result.forEach(({ rule }, i) => assert.equal(rule, undefined, sources[i]));
  const dir = join(root, 'shadowed');
  mkdirSync(dir);
  writeFileSync(join(dir, 're.py'), 'raise AssertionError()\n');
  assert.equal((await catalog([lexer], dir))[0].rule, undefined);
});
