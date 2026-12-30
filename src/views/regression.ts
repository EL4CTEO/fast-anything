import { labels, quantity } from '../measurements.js';
import { amber, bar, bold, coral, mint, muted, pct, time } from '../terminal.js';
import { type Page } from './page.js';

const revision = (id: string) => (id === 'WORKTREE' ? 'your working files' : id.slice(0, 12));

/** One comparison with a Git revision: the answer, then the numbers behind it. */
export function regression({ v, w, add, prose, group, fact }: Page) {
  const r = v.regression;
  const tip = r?.comparisons[0];
  if (!r || !tip) return;
  const ok = r.status === 'pass';
  const tone = ok ? mint : r.status === 'inconclusive' ? amber : coral;
  const verdict = {
    pass: '✓ Within the limit',
    regression: '✗ Regression',
    mismatch: '✗ Different behavior',
    inconclusive: '? Not settled',
  }[r.status];
  const { change, before, after } = tip;
  const moved =
    change === undefined
      ? ''
      : // Inside the noise a difference is not a gain or a loss.
        Math.abs(change) <= (tip.noise ?? 0) || (tip.low! < 0 && tip.high! > 0)
        ? 'no clear change in time'
        : pct(Math.abs(change)) + (change < 0 ? ' less time' : ' more time');
  group('Result  /  ' + revision(r.candidate) + ' against ' + revision(r.baseline));
  add('  ' + bold(tone(verdict)) + (moved ? '   ' + tone(moved) : ''));
  prose(tip.reason, 2, muted);
  if (before !== undefined && after !== undefined) {
    const longest = Math.max(before, after);
    const n = Math.min(32, w - 26);
    if (n >= 10 && longest > 0)
      for (const [name, value, paint] of [
        ['Before   ', before, muted],
        ['After    ', after, tone],
      ] as const)
        add(
          (name === 'Before   ' ? '\n' : '') +
            '  ' +
            name +
            bar(value / longest, n, paint) +
            '   ' +
            time(value),
        );
    add('');
    fact(
      'Certainty',
      'Between ' + signed(tip.low!) + ' and ' + signed(tip.high!) + ' (95%) · noise ' + pct(tip.noise!),
      muted,
    );
  } else add('');
  const more = tip.resource;
  if (more)
    fact(
      labels[more.goal],
      more.change === undefined
        ? more.reason
        : quantity(more.before!, more.unit) +
            ' → ' +
            quantity(more.after!, more.unit) +
            ' · ' +
            signed(more.change) +
            ' · ' +
            more.status,
      more.status === 'pass' ? muted : more.status === 'regression' ? coral : amber,
    );
  fact(
    'Limit',
    'At most ' +
      pct(r.slowdown) +
      ' more time' +
      (r.goal ? ' · ' + pct(r.growth!) + ' more ' + labels[r.goal] : ''),
    muted,
  );
  if (tip.samples) fact('Runs', tip.samples.base.length + ' per side', muted);
  if (tip.testCounts) {
    const c = tip.testCounts;
    fact('Passing tests', c.before + ' → ' + (c.after ?? 'unconfirmed') + ' · ' + c.runner, muted);
  }
  if (r.workload !== 'adhoc') fact('Workload', r.workload, muted);
  if (r.comparisons.length > 1) {
    group('Commits checked');
    for (const row of r.comparisons.slice(1))
      prose(
        row.candidate.slice(0, 12) +
          ' · ' +
          row.status +
          ' · ' +
          (row.change === undefined ? row.reason : signed(row.change)),
        2,
        row.status === 'pass' ? muted : row.status === 'inconclusive' ? amber : coral,
      );
  }
  if (r.culprit) prose('Likely introduced by ' + r.culprit.slice(0, 12) + ' · ' + r.subject, 2, coral);
  else if (r.incomplete && r.range)
    prose('Search incomplete · ' + r.range.commits + ' commits remain', 2, amber);
  for (const file of (r.files ?? []).slice(0, 4)) prose(file, 4, muted);
  if ((r.fileCount ?? 0) > 4) prose('and ' + (r.fileCount! - 4) + ' more files', 4, muted);
}
const signed = (n: number) => (n > 0 ? '+' : n < 0 ? '−' : '') + pct(Math.abs(n));
