import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { catalog, transform } from '../dist/ts/rewrites.js';

const source = `function outer(rows) {
  const inner = (list) => {
    let all = [];
    for (const row of list) all = all.concat(row);
    return all;
  };
  return inner(rows);
}
function other(rows) {
  let all = [];
  for (const row of rows) all = all.concat(row);
  return all;
}
module.exports = { outer, other };
`;
const file = { file: 'lists.js', name: '[workload]', line: 1 };

test('a file measured as a whole offers the edits of all its functions, each once', () => {
  const root = mkdtempSync(join(tmpdir(), 'fa-whole-'));
  try {
    writeFileSync(join(root, 'lists.js'), source);
    const hot = { symbol: file, known: true, self: 0, share: 0 };
    catalog({ hot: [hot], issues: [], notes: [] }, root);
    assert.deepEqual(
      hot.rewrites.map((r) => [r.id, r.line]),
      [
        ['loop-append', 4],
        ['loop-append', 11],
      ],
    );
    const rows = [1, [2, , 3], [[4]]];
    for (const rule of hot.rewrites) {
      const { source: next } = transform(source, file, rule, root);
      assert.notEqual(next, source);
      const run = (text) => {
        const module = {};
        Function('module', text)(module);
        return [module.exports.outer(rows), module.exports.other(rows)];
      };
      assert.deepEqual(run(next), run(source));
    }
    // The edit is made inside the function that holds the loop.
    assert.match(
      transform(source, file, hot.rewrites[0], root).source,
      /inner = \(list\) => \{\s+const append/,
    );
    // A timed function that took no time still offers nothing.
    const idle = { symbol: { file: 'lists.js', name: 'other', line: 9 }, known: true, self: 0, share: 0 };
    catalog({ hot: [idle], issues: [], notes: [] }, root);
    assert.equal(idle.rewrites, undefined);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
