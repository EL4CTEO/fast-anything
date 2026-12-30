import { growthText, shortName, steep } from '../scale.js';
import { amber, columns, coral, ivory, location, muted, pad, pct, time } from '../terminal.js';
import { type Page } from './page.js';

export function scale({ v, w, details, add, prose, group }: Page) {
  if (!v.scale) return;
  const r = v.scale;
  const first = r.sizes[0]!,
    last = r.sizes.at(-1)!;
  group('Growth with input size  /  ' + r.sizes.length + ' sizes');
  prose(r.command.join(' ') + '   ·   n = ' + r.sizes.join(', '), 2, muted);
  // Keep the end of `file::<module>`: the name is what the file does not say.
  const tail = (text: string, n: number) =>
    text.length > n ? '…' + text.slice(text.length - n + 1) : text;
  const share = (values: number[]) => pct(values[0]!) + ' → ' + pct(values.at(-1)!);
  const span = (values: number[]) => time(values[0]!) + ' → ' + time(values.at(-1)!);
  const rows = [
    ...r.functions.map((f) => {
      const at = f.id.lastIndexOf('::');
      return {
        file: f.id.slice(0, at),
        name: f.id.slice(at + 2),
        // A module-level function has no name of its own. Keep its file, or the rows look alike.
        alone: shortName(f.id),
        row: f,
        change: share(f.share),
      };
    }),
    { file: '', name: 'Whole run', alone: 'Whole run', row: r.program, change: span(r.program.seconds) },
  ];
  const tone = (label: string) =>
    steep(label) ? coral : label === 'flat' || label === 'unclear' ? muted : ivory;
  // The first column takes what the others leave: they are as wide as their widest text here,
  // so short labels give the room to the names.
  const heading = 'Share at ' + first + ' → ' + last;
  const labelWidth = Math.max(6, ...rows.map(({ row }) => row.label.length)) + 3;
  const rangeWidth = Math.max(11, ...rows.map(({ row }) => growthText(row).length)) + 3;
  const shareWidth = Math.max(heading.length, ...rows.map(({ change }) => columns(change)));
  const room = w - 2 - labelWidth - rangeWidth - shareWidth;
  // When the time did not rise with n, no growth is reported: the warning below says why.
  if (r.program.rises) {
    if (room >= 14) {
      add('');
      add(
        '  ' +
          muted(
            pad('Function', room) + pad('Growth', labelWidth) + pad('n^k (range)', rangeWidth) + heading,
          ),
      );
      // One form for the whole column. When a file does not fit in one row, every row shows the
      // name alone: a table that names the file of one function and not of the next reads as if
      // they were in different files.
      const full = rows.map(({ file, name }) => (file ? location(file, name, room - 2) : name));
      const whole = rows.every(({ file }, i) => !file || full[i]!.includes('::'));
      for (const [i, { file, alone, row, change }] of rows.entries()) {
        add(
          '  ' +
            pad(!file || whole ? full[i]! : tail(alone, room - 2), room) +
            tone(row.label)(pad(row.label, labelWidth)) +
            pad(growthText(row), rangeWidth) +
            (file ? change : muted(change)),
        );
      }
    } else
      for (const { alone, row, change } of rows) {
        prose(alone + ' · ' + row.label, 2, tone(row.label));
        prose(growthText(row) + ' · ' + change, 4, muted);
      }
    add('');
    if (details)
      for (const f of r.functions)
        prose(f.id + '   ' + f.seconds.map((s) => (s > 0 ? time(s) : '—')).join(' · '), 2, muted);
    if (r.unfitted.length) prose('Too small to measure · ' + r.unfitted.join(', '), 2, muted);
    if (details)
      prose(
        'The range is the exponent plus or minus two standard errors, from the noise assumed in each time and how far the points sit from the line. A label is given only when the whole range fits it. A value at 10× is a projection.',
        2,
        muted,
      );
  }
  for (const warning of r.warnings) prose(warning, 2, amber);
}
