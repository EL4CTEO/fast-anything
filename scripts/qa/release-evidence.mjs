import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';

// Pin the original records separately from the numerical checks. The archives
// do not contain the raw machine load traces or individual memory samples.
const pins = {
  trials: '26871a9fda8e5c6e702fc0b5b4dcd6e2195162a3a7316b9b01672befaf3da12f',
  projects: '112e83ffcefeb53ca9ff34116a5bd69430b8bfd56efa916081904b53560b1c35',
  'pull-requests': '9e28a10ba80f0e67dcc6ec317385c60ccc97bd01601ec5b1fea61e8cf35d8a65',
};
const read = (file) => readFileSync(new URL('../../' + file, import.meta.url), 'utf8');
const archive = (name) => {
  const data = JSON.parse(read('docs/benchmarks/v5-' + name + '.json'));
  assert.equal(
    createHash('sha256').update(JSON.stringify(data)).digest('hex'),
    pins[name],
    'Archive changed: ' + name,
  );
  return data;
};

function median(samples, runs) {
  assert.equal(samples.length, runs);
  assert.ok(samples.every((x) => Number.isFinite(x) && x > 0));
  return samples.toSorted((a, b) => a - b)[Math.floor(runs / 2)];
}

export function verifyEvidence(trials, projects, reviews, study) {
  assert.equal(trials.version, '5.0.0');
  assert.equal(trials.units, 'seconds');
  assert.match(study, /archived Windows x64 observations from a private 5\.0\.0 development build/i);
  assert.deepEqual(
    trials.comparisons.map((p) => p.id),
    ['duckdb', 'self', 'invoices'],
  );
  const rows = (text) => text.split(/\r?\n/).filter((line) => line.startsWith('| '));
  for (const project of trials.comparisons) {
    const n = project.id === 'invoices' ? 13 : 15;
    for (const r of [project.initial, project.repeat]) {
      assert.equal(r.stdout, 'exact');
      assert.equal(median(r.samples.base, n), r.before);
      assert.equal(median(r.samples.control, n), r.control);
      assert.equal(median(r.samples.trial, n), r.after);
      assert.ok(Math.abs(r.speedup - r.before / r.after) < 1e-10);
      assert.ok(0 < r.low && r.low <= r.speedup && r.speedup <= r.high);
      assert.ok(Number.isFinite(r.noise) && r.noise >= 0);
      assert.ok(Number.isFinite(r.memoryRatio) && r.memoryRatio > 0);
    }
    const r = project.repeat;
    const change = (r.memoryRatio - 1) * 100;
    const row = [
      '',
      project.project + ' · ' + project.task,
      r.before.toFixed(3) + ' s',
      r.after.toFixed(3) + ' s',
      '**' + r.speedup.toFixed(2) + '×**',
      r.low.toFixed(2) + '–' + r.high.toFixed(2) + '×',
      (change > 0 ? '+' : '') + change.toFixed(1) + '%',
      '',
    ]
      .join(' | ')
      .trim();
    assert.ok(rows(study).includes(row), 'Study needs ' + row);
  }

  assert.equal(projects.projects.length, 14);
  let observations = 0;
  for (const p of projects.projects) {
    assert.equal(p.output_checked, true);
    assert.equal(median(p.samples_s, p.runs), p.elapsed_s);
    observations += p.runs;
    const prefix = '| ' + p.project + ' | ' + p.version + ' | ' + p.task + ' | ';
    const row = rows(study).find((line) => line.startsWith(prefix));
    assert.ok(row, prefix);
    const [elapsed, cpu, memory] = row.slice(prefix.length).split(' |').map(parseFloat);
    assert.ok(Math.abs(elapsed - p.elapsed_s) <= 0.00050001, p.key);
    assert.ok(Math.abs(cpu - p.cpu_s) <= 0.00050001, p.key);
    assert.ok(Math.abs(memory - p.commit_bytes / 1048576) <= 0.050001, p.key);
  }
  assert.equal(observations, 64);
  assert.equal(reviews.results.length, 10);
  const counts = {};
  for (const r of reviews.results) counts[r.status] = (counts[r.status] ?? 0) + 1;
  assert.deepEqual(counts, reviews.counts);
}

if (import.meta.main) {
  verifyEvidence(
    archive('trials'),
    archive('projects'),
    archive('pull-requests'),
    read('docs/benchmarks/v5-study.md'),
  );
  console.log('Checked 6 archived comparisons, 64 recorded resource observations and 10 PR outcomes.');
}
