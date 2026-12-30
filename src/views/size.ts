import { quantity } from '../measurements.js';
import { money } from '../size/cost.js';
import { amber, bar, bold, clip, coral, ivory, mint, muted, pct, plain } from '../terminal.js';
import { type Page } from './page.js';

const counted = (n: number, word: string) => n.toLocaleString('en-US') + ' ' + word + (n === 1 ? '' : 's');

export function size({ v, w, details, add, prose, group }: Page) {
  if (!v.size) return;
  const r = v.size;
  const bytes = (value: number) => quantity(value, 'bytes');
  group(r.delivery ? 'Download size  /  ' + r.delivery : 'Build size');
  prose(
    r.artifact + '  ·  ' + r.files.toLocaleString('en-US') + (r.files === 1 ? ' file' : ' files'),
    2,
    ivory,
  );
  if (r.baseline)
    prose('Previous build   ' + bytes(r.baseline.bytes) + '  ·  ' + r.baseline.artifact, 2, muted);
  const before = r.baseline?.bytes ?? r.transferBaseline?.bytes ?? r.bytes;
  if (r.transferBaseline)
    prose(
      'Reference   gzip level 9 on demand · ' + counted(r.transferBaseline.encodedFiles, 'smaller file'),
      2,
      muted,
    );
  if (r.changed || r.baseline || r.transferBaseline) {
    const tone = r.after < before ? mint : r.after > before ? amber : ivory;
    const long = Math.max(before, r.after, 1);
    const n = Math.min(32, w - 36);
    if (n >= 8) add('  Before   ' + bar(before / long, n, muted) + '   ' + bytes(before));
    if (n >= 8) add('  After    ' + bar(r.after / long, n, tone) + '   ' + tone(bytes(r.after)));
    else prose(bytes(before) + ' → ' + bytes(r.after), 2, tone);
    const delta = before - r.after;
    prose(
      delta === 0
        ? 'Same byte count'
        : bytes(Math.abs(delta)) +
            (delta > 0 ? ' less' : ' more') +
            (before ? '  ·  ' + pct(Math.abs(delta) / before) : ''),
      2,
      tone,
    );
  } else {
    const exact = r.bytes < 1024 ? '' : '  ·  ' + r.bytes.toLocaleString('en-US') + ' bytes';
    prose(bytes(r.bytes) + exact, 2, bold);
  }
  const paths = r.baseline && 'paths' in r.baseline ? r.baseline.paths : undefined;
  if (paths) {
    group('What changed');
    prose(
      paths.added +
        ' added  ·  ' +
        paths.removed +
        ' removed  ·  ' +
        paths.resized +
        ' resized  ·  ' +
        paths.sameSize +
        ' same size',
    );
    for (const row of [
      ...paths.increases.slice(0, details ? 12 : 4),
      ...paths.decreases.slice(0, details ? 12 : 4),
    ])
      prose(
        (row.changeBytes > 0 ? '+' : '-') + bytes(Math.abs(row.changeBytes)) + '   ' + row.file,
        2,
        row.changeBytes > 0 ? amber : mint,
      );
  }
  if (r.budget)
    prose(
      'Limit ' + bytes(r.budget.limit) + '  ·  ' + (r.budget.passed ? 'within budget' : 'over budget'),
      2,
      r.budget.passed ? mint : coral,
    );
  if (r.delivery) prose('Stored with originals   ' + bytes(r.storedAfter));
  if (r.cost) {
    const c = r.cost;
    const amount = (n: number) => money(n, c.currency);
    group('Estimated cost  /  supplied rates');
    if (c.downloads)
      prose(c.downloads.toLocaleString('en-US') + ' downloads  ·  ' + amount(c.pricePerGb!) + ' per GB');
    if (c.months)
      prose(
        c.months +
          (c.months === 1 ? ' month' : ' months') +
          '  ·  ' +
          amount(c.storagePerGb!) +
          ' per GB per month',
      );
    prose(amount(c.before.total) + (r.baseline || r.changed ? ' → ' + amount(c.after.total) : ''), 2, bold);
    if (c.saving !== 0)
      prose(
        amount(Math.abs(c.saving)) + (c.saving > 0 ? ' less' : ' more') + ' over the period',
        2,
        c.saving > 0 ? mint : amber,
      );
    if (c.firstSavingDownload)
      prose(
        'Net savings start at ' +
          c.firstSavingDownload.toLocaleString('en-US') +
          ' full downloads over this period.',
        2,
        ivory,
      );
    prose(c.assumptions, 2, muted);
  }
  if (r.changes.length) {
    group('Verified copies  /  ' + r.changed);
    for (const row of r.changes.slice(0, details ? 20 : 5))
      prose(
        row.file +
          '  ·  ' +
          bytes(row.transferBefore ?? row.before) +
          ' → ' +
          bytes(row.after) +
          '  ·  ' +
          row.codec,
      );
    // One piece, so it can be copied.
    add('  Copies   ' + ivory(plain(r.output!)));
    if (details) prose('Checksums   ' + r.manifest);
  }
  if (r.files > 1 && (details || !r.changed)) {
    group('Largest files');
    for (const a of r.largest.slice(0, details ? 12 : 5))
      add('  ' + bytes(a.bytes).padStart(10) + '   ' + muted(clip(a.file, w - 17)));
  }
  if (r.duplicates.groups) {
    group('Duplicate content');
    prose(bytes(r.duplicates.logicalBytes) + ' repeated across ' + counted(r.duplicates.groups, 'group'));
    for (const g of r.duplicates.largest.slice(0, details ? 12 : 3))
      prose(g.copies + ' × ' + bytes(g.bytes) + '   ' + g.examples.join(' · '), 2, muted);
  }
  for (const note of r.notes) prose(note, 2, muted);
}
