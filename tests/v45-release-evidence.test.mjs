import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { brokenLinks } from '../scripts/qa/package-links.mjs';
import { verifyEvidence } from '../scripts/qa/release-evidence.mjs';

const read = (file) => readFileSync(new URL('../' + file, import.meta.url), 'utf8');
const inputs = () => [
  ...['trials', 'projects', 'pull-requests'].map((name) =>
    JSON.parse(read('docs/benchmarks/v5-' + name + '.json')),
  ),
  read('docs/benchmarks/v5-study.md'),
];

test('the published figures agree with historical samples and cannot be relabeled', () => {
  verifyEvidence(...inputs());
  for (const change of [
    (args) => {
      args[0].comparisons[0].initial.samples.base.pop();
    },
    (args) => {
      args[0].comparisons[1].repeat.after *= 0.9;
    },
    (args) => {
      args[1].projects[1].elapsed_s *= 2;
    },
    (args) => {
      args[2].counts.pass++;
    },
    (args) => {
      args[3] = args[3].replace('6.47×', '9.90×');
    },
    (args) => {
      args[3] = args[3].replace('private 5.0.0', 'published 4.5.0');
    },
  ]) {
    const args = inputs();
    change(args);
    assert.throws(() => verifyEvidence(...args));
  }
});

test('release links resolve in the archive including relative, encoded and HTML paths', () => {
  const files = new Set(['docs/ref.md', 'docs/a b.json', 'img.svg', 'examples/x/file']);
  const source =
    '[data](a%20b.json#x) [examples](../examples/) [site](https://example.com) <img src="../img.svg">';
  assert.deepEqual(
    brokenLinks(files, () => source),
    [],
  );
  assert.deepEqual(
    brokenLinks(files, () => source + ' [a](missing.md) <img src="Missing.svg">'),
    ['docs/ref.md -> missing.md', 'docs/ref.md -> Missing.svg'],
  );
});
