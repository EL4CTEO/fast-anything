import { quantity } from '../measurements.js';
import { amber, bold, coral, mint, muted } from '../terminal.js';
import { type Page } from './page.js';

export function leaks({ v, w, details, add, prose, group }: Page) {
  if (!v.leaks) return;
  const r = v.leaks;
  const tone = r.status === 'growth' ? coral : r.status === 'stable' ? mint : amber;
  const resident = r.runtime === 'resident';
  group(
    resident
      ? 'Process memory  /  ' + (r.counter === 'private' ? 'Private bytes' : 'Resident size')
      : 'Retained memory  /  ' + (r.runtime === 'node' ? 'Node.js' : 'Python'),
  );
  prose(
    r.status === 'growth'
      ? resident
        ? 'Sustained process memory growth'
        : 'Possible memory leak'
      : r.status === 'stable'
        ? 'No sustained growth observed'
        : 'Memory trend uncertain',
    2,
    tone,
  );
  prose(r.reason);
  const unit = r.mode === 'function' ? 'call' : 'request';
  prose(
    'Two fresh processes · 10 measured batches each · ' +
      r.callsPerBatch +
      ' ' +
      unit +
      (r.callsPerBatch === 1 ? '' : 's') +
      ' per batch',
    2,
    muted,
  );
  prose(
    resident
      ? 'OS readings for the directly launched server. Child processes are excluded.'
      : (r.runtime === 'node' ? 'JavaScript heap and external memory' : 'Python traced allocations') +
          ' after garbage collection',
    2,
    muted,
  );
  const all = r.passes.flatMap((p) => p.checkpoints.map((c) => c.bytes));
  const min = Math.min(...all),
    span = Math.max(...all) - min;
  for (const [i, p] of r.passes.entries()) {
    const points = p.checkpoints;
    const graph = points
      .map(
        (c) =>
          '▁▂▃▄▅▆▇█'[Math.round(((c.bytes - min) * 7) / Math.max(1, span, r.thresholdBytes ?? 131072))],
      )
      .join('');
    const label =
      'Run ' +
      (i + 1) +
      '   ' +
      quantity(points[0]!.bytes, 'bytes') +
      ' → ' +
      quantity(points.at(-1)!.bytes, 'bytes');
    if (w >= 50) add('  ' + tone(graph) + '   ' + label);
    else prose(label);
  }
  if (r.status === 'growth') {
    prose('Estimated growth per ' + unit + '   ' + quantity(r.bytesPerCall, 'bytes'), 2, bold);
    if (r.sites.length) group('Where to look  /  both runs');
    for (const s of r.sites.slice(0, details ? 8 : 4))
      prose(s.file + ':' + s.line + '   ' + (s.name ? s.name + '   ' : '') + quantity(s.bytes, 'bytes'));
    if (!r.sites.length && !resident)
      prose(
        'No recurring allocation site was captured. Review retained references along this path.',
        2,
        muted,
      );
  }
  if (details) {
    group('Memory by batch');
    if (r.thresholdBytes)
      prose('Minimum sustained growth   ' + quantity(r.thresholdBytes, 'bytes'), 2, muted);
    if (w >= 41) add('  ' + muted('Batch'.padEnd(10) + 'Run 1'.padStart(13) + 'Run 2'.padStart(14)));
    for (let i = 0; i < r.passes[0]!.checkpoints.length; i++) {
      const label = i ? String(i) : 'Warmup';
      const values = r.passes.map((p) => quantity(p.checkpoints[i]!.bytes, 'bytes'));
      if (w >= 41) add('  ' + label.padEnd(10) + values[0]!.padStart(13) + values[1]!.padStart(14));
      else prose(label + '  ' + values.join(' · '));
    }
  }
}
