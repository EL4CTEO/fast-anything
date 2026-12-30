import { scopeId } from '../meta.js';
import { amber, clip, columns, ivory, mint, muted, pct } from '../terminal.js';
import { type Page } from './page.js';

export function plan({ v, w, details, add, prose, group, overview }: Page) {
  if (v.plan && !overview) {
    const p = v.plan;
    group(
      'Options  /  ' + (p.mode === 'native' ? 'same language' : p.mode === 'port' ? 'port' : 'automatic'),
    );
    prose(scopeId(p.focus) + (p.share ? '   ' + pct(p.share) : ''), 2, ivory);
    for (const target of p.additional ?? []) prose('Also   ' + scopeId(target.focus), 2, ivory);
    if (!v.scan) prose(p.reason.replaceAll('`', ''));
    if (p.advice) prose('Agent recommendation   ' + p.advice.strategy + ' · ' + p.advice.reason, 2, mint);
    const d = p.decision;
    if (d && (d.ports.length || p.mode === 'port')) {
      prose(
        'Keep ' + d.keep.language + ' · ' + d.keep.reason.replaceAll('`', ''),
        2,
        d.favors === 'keep' ? mint : ivory,
      );
      if (d.ports.length) prose('Or port to ' + d.ports.map((x) => x.language).join(', '), 2, ivory);
      prose(
        d.why +
          (d.ceiling
            ? ' With its own work at no cost, the whole run would be ' + d.ceiling.toFixed(2) + '× faster.'
            : ''),
        2,
        muted,
      );
    }
    for (const [i, c] of p.choices.entries()) {
      if (!details && i >= 5) {
        prose(p.choices.length - i + ' more. Add --details to compare them.', 2, muted);
        break;
      }
      const heading = c.rewrite?.title ?? c.strategy;
      const about = [c.language, c.rewrite ? c.strategy : '', !c.available ? 'missing ' + c.tool : '']
        .filter(Boolean)
        .join(' · ');
      const beside = columns(heading) + columns(about) + 12 <= w;
      add(
        '  ' +
          (c.available ? mint(String(i + 1).padStart(2, '0')) : muted('--')) +
          '  ' +
          clip(heading, w - 10) +
          (beside ? '   ' + muted(about) : ''),
      );
      if (!beside) prose(about, 6, muted);
      if (v.action === 'plan' || details)
        prose(c.available ? c.reason : c.reason.replace('Missing ' + c.tool + '. ', ''), 6);
    }
    for (const note of p.warnings) prose(note, 2, amber);
  }
}
