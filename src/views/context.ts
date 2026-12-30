import { costName } from '../insights.js';
import { clean } from '../system.js';
import { symbolId } from '../meta.js';
import { amber, ivory, mint, muted, pct, time } from '../terminal.js';
import { hotLines, type Page } from './page.js';

export function context({ v, w, details, add, prose, group }: Page) {
  if (v.draftSource) {
    const { file, start, end, total, text } = v.draftSource;
    group('Trial source');
    prose(clean(file) + ' · ' + start + '–' + end + ' of ' + total);
    for (const [i, line] of text.split('\n').entries())
      add('  ' + (start + i) + '  ' + clean(line.replace(/\r$/, '')));
    return;
  }
  if (v.context) {
    const { opportunity: o, measured: m, facts: f, checks, constraints, alternatives, runtime } = v.context;
    group('Focus  /  ' + costName(o.kind));
    prose(symbolId(o.focus) + '   ·   line ' + o.focus.line, 2, ivory);
    prose(o.evidence, 2, muted);
    if (m) prose(time(m.self) + ' self   ·   ' + time(m.total) + ' with callees', 2, muted);
    if (runtime) prose('Runs as ' + symbolId(runtime), 2, muted);
    hotLines(add, o.lines, w);
    group('What to try');
    prose(o.suggestion, 2, mint);
    prose(o.caution);
    if (o.operation) {
      for (const row of [o.operation.experiment, o.operation.validation])
        if (row !== o.suggestion && row !== o.caution) prose(row);
      prose('The sample shares overlap. Time the entire command to measure any saving.', 2, muted);
    }
    if (f) {
      if (f.callers.length || f.callees.length) {
        group('Sampled calls');
        for (const [caption, rows] of [
          ['From', f.callers],
          ['Into', f.callees],
        ] as const) {
          for (const row of rows.slice(0, details ? 5 : 2))
            prose(caption + '   ' + symbolId(row.symbol) + '   ·   ' + time(row.seconds));
        }
      }
      const sites = f.sites.filter((s) => s.target || s.loopDepth || s.awaited || details);
      if (sites.length || (details && f.imports.length)) {
        group('Source dependencies');
        for (const site of sites.slice(0, details ? 8 : 3))
          prose(
            [
              'L' + site.line,
              site.target ?? site.name,
              site.loopDepth ? 'in loop' : '',
              site.awaited ? 'awaited' : '',
            ]
              .filter(Boolean)
              .join('   ·   '),
          );
        if (details && f.imports.length)
          prose('File imports   ' + f.imports.map((i) => i.file ?? i.module).join(', '), 2, muted);
      }
    }
    group('Verification');
    if (checks.length) prose('Project checks   ' + checks.join('  ·  '), 2, ivory);
    for (const text of constraints) prose(text, 2, amber);
    if (!constraints.length) prose('Compare behavior and full command timing before applying.', 2, muted);
    if (details && alternatives.length) {
      group('Other measured functions');
      for (const row of alternatives) prose(symbolId(row.focus) + '   ·   ' + pct(row.selfShare) + ' self');
    }
  }
}

export function architecture({ v, details, prose, group }: Page) {
  if (v.architecture && (details || v.action === 'scan' || v.action === 'context' || v.action === 'plan')) {
    const focus = v.context?.opportunity.focus ?? v.plan?.focus;
    const items = v.architecture.opportunities.filter(
      (r) =>
        !focus ||
        [r.focus, ...r.related].some((s) => symbolId(s) === symbolId(focus) && s.line === focus.line),
    );
    if (items.length) group('Across functions');
    for (const row of items.slice(0, details ? 5 : 1)) {
      prose(row.title, 2, ivory);
      prose(row.evidence, 2, muted);
      prose(row.experiment, 2, mint);
      if (details) {
        prose(row.caution);
        prose(row.validation, 2, muted);
      }
    }
    if (details && items.length) for (const note of v.architecture.notes) prose(note, 2, muted);
  }
}
