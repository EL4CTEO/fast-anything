import { execFileSync, spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const python = ['python3', 'python'].find(
  (p) => spawnSync(p, ['-I', '-S', '-B', '-c', 'import ast'], { windowsHide: true }).status === 0,
);
const rt = fileURLToPath(new URL('../crates/fa-lang-python/rt/', import.meta.url));

test(
  'Python census preserves only complete hashes before a budget cutoff',
  { skip: !python && 'requires Python' },
  () => {
    execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-', rt], {
      windowsHide: true,
      timeout: 10000,
      input: `
import gc, json, os, sys, weakref
sys.path.insert(0, sys.argv[1])
import fast_probe as fp

names = ['bounded', 'short', 'unique', 'novel', 'opaque', 'complete', 'partial']
targets = [{'name': name, 'file': 'example.py'} for name in names]
probe = fp.Probe({'root': os.getcwd(), 'mode': 'census', 'targets': targets})
c = fp.Census(probe)
# A row and its single field cost two reads. Fail during the next row.
c.left[0][0] = 2 * 64 + 1
c.left[1][0] = 2 * 63 + 1
c.left[6][0] = 0
fp._DISTINCT_CAP = 250
c.spare = 0
for name in names:
    exec(compile('def ' + name + '(x): pass', os.path.abspath('example.py'), 'exec'))
c.start()

class Row:
    def __init__(self, value):
        self.value = value

refs = []
for i in range(300):
    row = Row('secret-' + str(i % 4))
    refs.append(weakref.ref(row))
    bounded(row)
    short(row)
    unique(i)
    novel([i] * 50)
    opaque(object() if i == 70 else i % 4)
    complete(i % 4)
    partial(i % 4)
del row
# A resumed generator can lose a parameter. Its partial hash cannot certify a prefix.
c._count(6, sys._getframe(), ('missing_parameter',))
partial([])
gc.collect()
assert all(r() is None for r in refs)

def rows():
    report = {'functions': [], 'notes': []}
    c.fill(report)
    assert 'secret-' not in json.dumps(report)
    return {f['name']: (f['calls'], f['distinct_args'], f.get('input_prefix')) for f in report['functions']}

assert rows() == {
    'bounded': (300, None, {'calls': 64, 'distinct': 4}),
    'short': (300, None, None),
    'unique': (300, None, {'calls': 250, 'distinct': 250}),
    'novel': (300, None, {'calls': 200, 'distinct': 200}),
    'opaque': (300, None, None),
    'complete': (300, 4, None),
    'partial': (302, None, None),
}, rows()
assert all(not seen for i, seen in enumerate(c.seen) if i != 5)
c.reset()
assert all(row == (0, 0, None) for row in rows().values())
`,
    });
  },
);
