import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { catalogPython, transformPython } from '../dist/python/index.js';

const root = mkdtempSync(join(tmpdir(), 'fa lexer '));
test.after(() => rmSync(root, { recursive: true, force: true, maxRetries: 4 }));
const python = ['python', 'python3'].find(
  (exe) => spawnSync(exe, ['-I', '-S', '-c', 'import ast']).status === 0,
);
const check = (title, fn) => test(title, { skip: !python && 'requires Python' }, fn);
const id = 'python-regex-dispatch';
const source = `import re
class Stream:
    def tokens(self, text):
        """Yield matches and misses."""
        offset = 0
        rules = self.states[0]
        while True:
            for attempt, emit, state in rules:
                match = attempt(text, offset)
                if match:
                    yield from emit(self, match)
                    offset = match.end()
                    if state is not None:
                        rules = self.states[state]
                    break
            else:
                if offset == len(text):
                    break
                yield offset, text[offset], attempt
                offset += 1
`;

async function catalog(sources, overrides = [], dir = root) {
  const hot = sources.map((text, i) => {
    const file = 'syntax' + i + '.py';
    writeFileSync(join(dir, file), text);
    const lines = text.split('\n');
    return {
      symbol: { file, line: lines.findIndex((s) => s.includes('def tokens')) + 1, name: 'Stream.tokens' },
      self: 0.4,
      total: 0.5,
      lines: [[lines.findIndex((s) => s.includes('match = attempt')) + 1, 0.3]],
      calls: 1,
      known: true,
      pure: false,
      sampled: true,
      ...overrides[i],
    };
  });
  await catalogPython({ hot }, dir);
  return hot.map(({ symbol, rewrites }) => ({ symbol, rule: rewrites?.find((r) => r.id === id) }));
}

async function rewrite(text) {
  const [{ symbol, rule }] = await catalog([text]);
  assert.ok(rule);
  const edited = await transformPython(text, symbol, rule);
  assert.ok(edited?.includes('_fa_candidates(rules, text, offset)'));
  return { symbol, rule, edited };
}

function compare(text, edited, checks) {
  const literal = (s) => JSON.stringify(s.replace(/^\ufeff/, ''));
  const input = `import re
before, after = {}, {}
exec(${literal(text)}, before)
exec(${literal(edited)}, after)
def padding():
    return [(re.compile('((Z))').match, None, None)] * 16
def stream(namespace, *states):
    obj = namespace['Stream']()
    obj.states = states
    return obj
${checks}`;
  execFileSync(python, ['-I', '-S', '-B', '-bb', '-X', 'utf8', '-'], {
    cwd: root,
    input,
    encoding: 'utf8',
    timeout: 20000,
  });
}

check('one measured generator call can spend most of a run trying lexer rules', async () => {
  const text = '\ufeff' + source.replaceAll('    ', '\t').replaceAll('\n', '\r\n');
  const { symbol, rule, edited } = await rewrite(text);
  assert.equal(rule.line, 9);
  assert.equal(rule.strategy, id);
  assert.ok(edited.startsWith(text.slice(0, text.indexOf('while True:'))));
  assert.ok(edited.endsWith(text.slice(text.indexOf('match = attempt'))));
  assert.ok(!edited.replaceAll('\r\n', '').includes('\n'));
  assert.doesNotMatch(edited, /[ \t]+\r\n/);
  assert.equal(await transformPython(edited, symbol, rule), undefined);
  assert.equal(await transformPython(text, symbol, { ...rule, line: 8 }), undefined);
  const misses = [
    { lines: undefined },
    { lines: [[8, 0.4]] },
    { calls: 4000, lines: [[9, 0.009]] },
    { calls: null },
    { calls: 0 },
    { sampled: false },
    { self: 0 },
    { known: false },
  ];
  for (const { rule } of await catalog(
    misses.map(() => source),
    misses,
  ))
    assert.equal(rule, undefined);
});

check(
  'ordered matches keep captures, token identity, state changes, pauses and generator close',
  async () => {
    const { edited } = await rewrite(source);
    compare(
      source,
      edited,
      String.raw`
text = 'Aa]z?\n' * 180
first = re.compile(r'(?i)((a)(a))(?=\])')
bracket = re.compile(r'([]()\]])')
tail = re.compile(r'(?<=\])(z)')
token = object()
def exercise(ns):
    events = []
    def emit(obj, m):
        assert obj is scanner and m.string is text
        events.append((m.regs, m.pos, m.endpos, m.lastindex, m.groups()))
        try:
            if m.re is first:
                assert m.expand(r'\3\2') == 'aA'
                yield m.start(2), m[2], token
                yield m.start(3), m[3], token
            else:
                assert m.re is (bracket if m[0] == ']' else tail)
                yield m.start(), m[0], token
        finally:
            events.append(m.end())
    last = re.compile('a', re.I).match
    rules = padding() + [(first.match, emit, 1), (last, None, None)]
    nested = tuple(padding() + [(bracket.match, emit, None), (tail.match, emit, 0)])
    scanner = stream(ns, rules, nested)
    gen = scanner.tokens(text)
    for i, char in enumerate(text):
        p, value, kind = next(gen)
        assert p == i and value == char and kind is (last if char in '?\n' else token)
        if i == 0:
            assert len(events) == 1
            if ns is after:
                # The selector has one trailing marker per branch, never the
                # nested captures that would inflate the backtracking stack.
                selector = gen.gi_frame.f_locals['_fa_plans'][0][1][1].__self__
                assert selector.groups == len(rules) and selector.pattern.endswith(')()')
    assert next(gen, None) is None
    gen = scanner.tokens(text)
    next(gen)
    gen.close()
    assert events[-1] == 2
    return events
assert exercise(before) == exercise(after)
`,
    );
  },
);

check('a callback or a consumer can replace rules without comparing user objects', async () => {
  const { edited } = await rewrite(source);
  compare(
    source,
    edited,
    String.raw`
matcher = re.compile('x').match
class Emit:
    def __eq__(self, other):
        raise AssertionError('compared callbacks')
    def __call__(self, scanner, match):
        yield self
        if self is first:
            scanner.states[0][0] = (matcher, second, None)
first, second, third = Emit(), Emit(), Emit()
for ns in (before, after):
    rules = [(matcher, first, None)] + padding()
    it = stream(ns, rules).tokens('x' * 1024)
    assert next(it) is first and next(it) is second
    rules[0] = (matcher, third, None)
    assert next(it) is third
    rules.insert(0, (matcher, second, None))
    assert next(it) is second
    del rules[0]
    assert next(it) is third
    it.close()
`,
  );
});

check(
  'ambiguous regex syntax, custom dispatch, oversized plans and other inputs use the old loop',
  async () => {
    const { edited } = await rewrite(source);
    compare(
      source,
      edited,
      String.raw`
def emit(obj, m):
    yield m.re, m[0]
def fallback(rows, text='x' * 1024):
    def first(ns):
        g = stream(ns, rows).tokens(text)
        result = next(g)
        if ns is after:
            assert not any(plan for _, plan in g.gi_frame.f_locals['_fa_plans'])
        g.close()
        return result
    assert first(before) == first(after)
for pattern in [r'(x)\1', r'(x)(?(1)x|y)', r'(?P<n>x)(?P=n)', r'(?x)x x', r'(?a)\w',
                r'(?i)(?m)xx', r'\N{LATIN SMALL LETTER X}', 'x' * 16001, '(x)' * 97]:
    fallback(padding() + [(re.compile(pattern).match, emit, None)])
rx = re.compile('x')
row = (rx.match, emit, None)
fallback([row] * 15)
fallback([row] * 97)
fallback([row] * 16, 'x' * 65537)
fallback([row] * 16, 'x' * 1023)
fallback([(re.compile(b'x').match, emit, None)] * 16, b'x' * 1024)
fallback([(rx.search, emit, None)] * 16)
fallback([[rx.match, emit, None]] * 16)
class Words(str): pass
class Rules(list): pass
fallback([row] * 16, Words('x' * 1024))
fallback(Rules([row] * 16))
class Matcher:
    def __getattribute__(self, name):
        raise AssertionError(name)
    def __call__(self, text, pos):
        calls.append(pos)
        return rx.match(text, pos)
calls = []
fallback([(Matcher(), emit, None)] + padding())
assert calls == [0, 0]
`,
    );
  },
);

check(
  'rejects altered loop control, hidden bindings, shadowed libraries and extra matcher arguments',
  async () => {
    const invalid = [
      source.replace('import re', 'import re as alternate'),
      source.replace('import re', 'import re\nre.compile = other'),
      source.replace('import re', 'import re\nfrom extension import *'),
      source.replace('import re', 'import re\nmap = callback'),
      source.replace('offset = 0', 'offset = _fa_prepare()'),
      source.replace('offset = 0', 'offset = locals()["offset"]'),
      source.replace('offset = 0', 'offset = 1'),
      source.replace('offset = 0', 'global offset\n        offset = 0'),
      source.replace('attempt(text, offset)', 'attempt(text, offset, end)'),
      source.replace('if match:', 'if match and emit:'),
      source.replace('offset = match.end()', 'offset += 1'),
      source.replace('break', 'continue'),
      source.replace('yield from emit', 'continue\n                    yield from emit'),
      source.replace('match = attempt', 'count()\n                match = attempt'),
      source.replace('attempt, emit, state', 'attempt, emit, emit'),
      source.replace('in rules:', 'in get_rules():'),
    ];
    const entries = await catalog(invalid);
    entries.forEach(({ rule }, i) => assert.equal(rule, undefined, invalid[i]));
    for (const file of ['operator.py', 're.py']) {
      const dir = join(root, 'shadow-' + file);
      mkdirSync(dir);
      writeFileSync(join(dir, file), '');
      assert.equal((await catalog([source], [], dir))[0].rule, undefined);
    }
  },
);
