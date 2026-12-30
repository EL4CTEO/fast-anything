import { axisLabels } from '../decision.js';
import { confirmationText } from '../confirmation.js';
import { coverageText } from '../engine/coverage.js';
import { labels, quantity, targetMetric } from '../measurements.js';
import { subject, trialName } from '../meta.js';
import { amber, clip, columns, coral, ivory, mint, muted, pct, time } from '../terminal.js';
import { difference, why } from './format.js';
import { type Page } from './page.js';
import { trial } from './trial.js';

export function featuredTrial({
  v,
  w,
  details,
  add,
  prose,
  group,
  command,
  results,
  win,
  featured,
  showTrials,
  overview,
}: Page) {
  // A copy that was just made has no result. What to edit and what to run next are said below.
  if (showTrials && featured && v.action !== 'prepare') {
    group('Result  /  ' + (featured.additional?.length ? 'Combined changes' : subject(featured.focus)));
    if (overview && v.scan) command(v.scan.command);
    add(trial(featured, v.winner, details, v.tradeoffs?.axes));
  }
  if (
    showTrials &&
    v.decision &&
    !v.busy &&
    (v.tradeoffs?.excluded.length || v.tradeoffs?.frontier.length)
  ) {
    const d = v.decision;
    const axisText = v.tradeoffs?.axes.map((axis) => axisLabels[axis]).join(' + ') ?? '';
    const wide = columns(axisText) + 26 <= w;
    group('Selected goals' + (wide ? '  /  ' + axisText : ''));
    if (!wide && axisText) prose(axisText, 2, muted);
    prose(d.headline, 2, d.kind === 'preferred' ? mint : amber);
    if (!win && (!featured || d.kind === 'preferred'))
      for (const row of d.measurements) prose(row, 2, ivory);
    for (const note of d.details) prose(note, 2, muted);
    if (details && d.method) prose(d.method, 2, muted);
    if (!v.search && d.stop) prose(d.stop, 2, muted);
  }
  if (v.search) {
    const r = v.search;
    if (details || !featured) group((r.autonomous ? 'Autonomous search' : 'Search') + '  /  ' + r.goal);
    prose(
      [
        r.tried + (r.tried === 1 ? ' trial' : ' trials'),
        r.elapsed.toFixed(1) + 's of ' + r.budget + 's',
        {
          running: 'running',
          exhausted: 'all choices tried',
          budget: 'time budget reached',
          limit: 'trial limit reached',
          'needs-edit': results.find((a) => a.id === v.currentAttempt)?.result
            ? 'draft prepared'
            : 'custom edit needed',
          cancelled: 'interrupted',
        }[r.stop],
      ].join('  ·  '),
      2,
      muted,
    );
    if (r.coverage) prose(coverageText(r.coverage), 2, muted);
    if (r.splitTrials)
      prose('Split a rejected group into smaller trials. Each edit still needs its own checks.', 2, muted);
    if (r.memory)
      prose(
        r.memory.matched +
          ' matching edits from ' +
          r.memory.sessions +
          (r.memory.sessions === 1 ? ' earlier session. ' : ' earlier sessions. ') +
          (r.memory.moved ? 'Trial order updated.' : 'Original order kept.'),
        2,
        muted,
      );
  }
  if (v.confirmation && details && !v.delivery)
    prose(confirmationText(v.confirmation, v.winner), 2, v.winner ? mint : muted);
}

export function trials({ v, w, details, add, prose, group, results, win, featured, showTrials }: Page) {
  const timed = results.filter((a) => a.result?.timing);
  const table = showTrials && w >= 72 && timed.length > 1;
  if (table) {
    group('Comparison  /  whole workload');
    const field = (s: string, n: number) => {
      const label = clip(s, n);
      return label + ' '.repeat(n - columns(label));
    };
    const hasResource = timed.some((a) => targetMetric(a.result?.timing));
    const nameWidth = w - 55;
    const row = (name: string, before: string, after: string, ratio: string, interval: string) =>
      '  ' +
      field(name, nameWidth) +
      ' ' +
      before.padStart(10) +
      '  ' +
      after.padStart(10) +
      '  ' +
      ratio.padStart(7) +
      '  ' +
      interval.padStart(16);
    add(muted(row('Trial', 'Before', 'After', hasResource ? 'Ratio' : 'Speedup', '95% interval')));
    for (const a of timed) {
      const t = a.result!.timing!;
      const goal = targetMetric(t);
      const resource = goal ? t.resources?.[goal] : undefined;
      const metric = goal ? resource : t;
      const ratio = goal
        ? resource && resource.after > 0
          ? resource.before / resource.after
          : undefined
        : t.speedup;
      const paint =
        a === win
          ? mint
          : a.result?.status === 'inconclusive'
            ? amber
            : a.result?.status === 'rejected'
              ? coral
              : ivory;
      add(
        paint(
          row(
            a.id + '  ' + trialName(a),
            goal ? (resource ? quantity(resource.before, resource.unit) : '—') : time(t.before),
            goal ? (resource ? quantity(resource.after, resource.unit) : '—') : time(t.after),
            ratio == null ? '—' : ratio.toFixed(2) + '×',
            metric?.low == null || metric.high == null
              ? '—'
              : metric.low.toFixed(2) + '–' + metric.high.toFixed(2) + '×',
          ),
        ),
      );
      const note =
        a === win
          ? 'Verified winner'
          : a.result?.status === 'keep'
            ? 'Passed checks'
            : (a.result?.status === 'inconclusive' ? 'Inconclusive' : 'Rejected') +
              '   ·   ' +
              why(a.result!);
      const evidence = [
        goal ? labels[goal] : hasResource ? 'Elapsed time' : '',
        metric
          ? difference(metric.before, metric.after, (n) =>
              resource ? quantity(n, resource.unit) : time(n),
            )
          : 'Unavailable',
        note,
        !details || metric?.noise == null ? '' : 'noise ' + pct(metric.noise),
        goal ? 'Time ' + time(t.before) + ' → ' + time(t.after) : '',
      ].filter(Boolean);
      prose(evidence.join('   ·   '), 4, muted);
    }
    if (hasResource) prose('Ratio = before / after for each target. Above 1× means less used.', 4, muted);
  }
  const others = results.filter((a) => a !== featured && (!table || details || !a.result?.timing));
  if (showTrials && others.length) {
    group(win ? 'Other trials' : 'Trials');
    for (const a of others) add(trial(a, v.winner, details));
  }
}
