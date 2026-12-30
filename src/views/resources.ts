import { limitText } from '../limits.js';
import { type Metric, labels, memoryScope, quantity } from '../measurements.js';
import { amber, bold, clip, coral, mint, muted, pad } from '../terminal.js';
import { type Page } from './page.js';

export function resources({ v, w, details, add, prose, group }: Page) {
  if (!v.resources) return;
  const report = v.resources;
  group('Resources  /  ' + report.runs + ' runs');
  if (report.limits) {
    const { status, checks } = report.limits;
    const verdict =
      status === 'exceeded'
        ? 'Resource limit exceeded'
        : status === 'inconclusive'
          ? 'Could not verify every limit'
          : 'All limits met';
    prose(verdict, 2, status === 'pass' ? mint : status === 'exceeded' ? coral : amber);
    for (const check of checks) prose(limitText(check), 2, check.status === 'pass' ? muted : amber);
  }
  prose('Output checks passed on every run.', 2, mint);
  const rows = Object.keys(labels) as Metric[];
  const range = w >= 67;
  if (w >= 41)
    add('\n  ' + muted('Metric'.padEnd(21) + 'Median'.padStart(12) + (range ? '     Observed range' : '')));
  function reading(label: string, m: NonNullable<typeof report.metrics.memory>) {
    const value = quantity(m.median, m.unit);
    const bounds =
      quantity(Math.min(...m.samples), m.unit) + ' – ' + quantity(Math.max(...m.samples), m.unit);
    if (w >= 41)
      add(
        '  ' +
          pad(label, 21) +
          bold(value.padStart(12)) +
          (range ? '     ' + muted(clip(bounds, w - 40)) : ''),
      );
    else prose(label + '  ' + value);
    if (details && !range) prose('Range ' + bounds, 4, muted);
  }
  reading('Elapsed time', { median: report.seconds, samples: report.samples, unit: 'seconds' });
  for (const key of rows) {
    const m = report.metrics[key];
    if (m) reading(labels[key], m);
  }
  add('');
  const missing = rows.filter(
    (k) =>
      !report.metrics[k] &&
      k !== 'resident' &&
      k !== 'gpu' &&
      k !== 'vram' &&
      !report.limits?.checks.some((c) => c.metric === k && c.status === 'unavailable'),
  );
  if (missing.length)
    prose('Unavailable for this command · ' + missing.map((k) => labels[k]).join(', '), 2, muted);
  if (report.metrics.resident) prose(memoryScope, 2, muted);
  if (report.directGpu) {
    group('Graphics  /  direct process only');
    prose(
      'Child processes are excluded. These readings cannot verify savings for the whole command.',
      2,
      amber,
    );
    for (const key of ['gpu', 'vram'] as const) {
      const m = report.directGpu[key];
      if (m) reading(labels[key], m);
      else prose(labels[key] + ' unavailable.', 2, muted);
    }
    if (details)
      prose(
        'Processes observed per run   ' +
          report.directGpu.processCounts.map((n) => n ?? 'unknown').join(' · '),
        2,
        muted,
      );
  } else if (!report.metrics.gpu && !report.metrics.vram) {
    if (details)
      prose('No process GPU readings. For graphics work, run the GPU executable directly.', 2, muted);
  } else {
    for (const key of ['gpu', 'vram'] as const)
      if (!report.metrics[key]) prose(labels[key] + ' unavailable.', 2, muted);
    prose('Graphics counters are sampled on the directly launched process.', 2, muted);
  }
  if (report.scope.io && details) prose(report.scope.io, 2, muted);
  if (details) prose([report.scope.memory, report.scope.cpu].filter(Boolean).join(' · '), 2, muted);
}
