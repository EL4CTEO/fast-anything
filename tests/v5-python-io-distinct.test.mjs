import { execFileSync, spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const python = ['python', 'python3'].find(
  (p) => spawnSync(p, ['-I', '-S', '-B', '-c', 'import ast'], { windowsHide: true }).status === 0,
);
const rt = fileURLToPath(new URL('../crates/fa-lang-python/rt/', import.meta.url));

test(
  'Python I/O counts stay exact at capacity until an unseen fingerprint arrives',
  { skip: !python && 'requires Python' },
  () => {
    execFileSync(python, ['-I', '-S', '-B', '-X', 'utf8', '-', rt], {
      windowsHide: true,
      timeout: 10000,
      input: `
import sys
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
import fast_probe as fp

probe = SimpleNamespace(funcs=SimpleNamespace(site_of=lambda frame: ('app.py', 'run', 1, 2)))
assert fp._DISTINCT_CAP == 10000
for kind in ('sql', 'http', 'file-read', 'file-write', 'subprocess', 'sleep'):
    table = fp.IoTable(probe)
    def hit(token):
        return table.hit(kind, 'key', 1.0, object(), token, 'example')
    def check(count, distinct):
        row, = table.report()
        assert row['count'] == count and row['total_s'] == count
        assert row['distinct'] == distinct, (kind, count, row['distinct'])

    for i in range(9999):
        hit(i)
    check(9999, 9999)
    hit(9999)
    check(10000, 10000)
    hit(0)
    hit(9999)
    check(10002, 10000)
    hit(10000)
    check(10003, None)
    hit(0)
    hit(10001)
    check(10005, None)
    table.add_time(hit(0), 0.25)
    table.hit(kind, 'independent', 1.0, object(), 0, 'example')
    rows = {r['key']: r for r in table.report()}
    assert rows['key']['total_s'] == 10006.25 and rows['key']['distinct'] is None
    assert rows['independent']['distinct'] == 1

    table = fp.IoTable(probe)
    for i in range(10001):
        hit(i)
    check(10001, None)

# Drivers may send unhashable SQL argument lists. Keep the existing fallback.
fp._DISTINCT_CAP = 2
table = fp.IoTable(probe)
for token in ([0], [1], [1]):
    table.hit('sql', 'key', 0, None, token, 'example')
assert table.report()[0]['distinct'] == 2
table.hit('sql', 'key', 0, None, [2], 'example')
assert table.report()[0]['distinct'] is None
table = fp.IoTable(probe)
table.hit('sql', 'key', 0, None, None, 'example')
assert table.report()[0]['distinct'] is None
`,
    });
  },
);
