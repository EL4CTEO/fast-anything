import { headline, type Change, type Comparison, type Moved } from './compare.js';
import { amber, clip, ivory, location, mint, muted, pad, time } from './terminal.js';

type Paint = (text: string) => string;
// The drawing helpers of render in ui.ts, so this section matches the others.
type Screen = {
  w: number;
  details: boolean;
  add(line: string): void;
  prose(text: string, indent?: number, color?: Paint): void;
  group(title: string): void;
};
const groups: [Change, string, Paint][] = [
  ['slower', 'Slower', amber],
  ['faster', 'Faster', mint],
  ['new', 'New', ivory],
  ['gone', 'Gone', muted],
];
const day = (when: string) => when.slice(0, 16).replace('T', ' ') + ' UTC';
const scans = (side: Comparison['before']) =>
  side.sessions ? '   ' + side.sessions.length + ' scans added up' : '';

// A total that no function explains needs one explanation, not three. --details and JSON keep every note.
const minor = (note: string, all: string[]) =>
  /^\d+ functions? moved less than/.test(note) ||
  (/^The clean runs differ by|not a proof\. Use guard/.test(note) &&
    all.some((other) => /^The total moved/.test(other)));

export function compareLines(c: Comparison, { w, details, add, prose, group }: Screen) {
  add('');
  prose(
    headline(c),
    2,
    c.total.verdict === 'unclear' ? ivory : c.total.verdict === 'slower' ? amber : mint,
  );
  add('  ' + muted(clip(c.command.join(' '), w - 4)));
  add(
    '  ' +
      muted(clip('Before   ' + c.before.session + '   ' + day(c.before.when) + scans(c.before), w - 4)),
  );
  add(
    '  ' + muted(clip('After    ' + c.after.session + '   ' + day(c.after.when) + scans(c.after), w - 4)),
  );
  if (c.evidence && details)
    add(
      '  ' +
        muted(
          clip(
            'Sampled  ' +
              c.evidence.samples.before +
              ' before · ' +
              c.evidence.samples.after +
              ' after · one sample is about ' +
              time(c.evidence.sample),
            w - 4,
          ),
        ),
    );
  // Name, then before → after, then the signed difference.
  const room = w - 40;
  const row = (f: Moved, paint: Paint) => {
    const [file, ...rest] = f.id.split('::');
    const before = f.change === 'new' ? '—' : time(f.before);
    const after = f.change === 'gone' ? '—' : time(f.after);
    const delta = (f.delta > 0 ? '+' : f.delta < 0 ? '-' : '') + time(Math.abs(f.delta));
    if (room < 20) {
      prose(f.id, 2, ivory);
      prose(before + ' → ' + after + '   ' + delta, 4, paint);
    } else
      add(
        '  ' +
          pad(location(file!, rest.join('::'), room), room) +
          muted(before.padStart(10) + ' → ' + after.padStart(10)) +
          paint(delta.padStart(12)),
      );
  };
  const list = (title: string, rows: Moved[], paint: Paint) => {
    if (!rows.length) return;
    group(title + '  /  self time');
    const shown = rows.slice(0, details ? rows.length : 5);
    for (const f of shown) row(f, paint);
    if (shown.length < rows.length)
      prose(rows.length - shown.length + ' more. Add --details to see them.', 2, muted);
  };
  for (const [change, title, paint] of groups)
    list(
      title,
      c.functions.filter((f) => f.change === change),
      paint,
    );
  if (details)
    list(
      'Too close to tell apart',
      c.functions.filter((f) => f.change === 'same'),
      muted,
    );
  const notes = details ? c.notes : c.notes.filter((note) => !minor(note, c.notes));
  if (notes.length) add('');
  for (const note of notes) prose(note, 2, amber);
}
