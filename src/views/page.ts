import { basename } from 'node:path';
import { commandLabel } from '../meta.js';
import type { Attempt, HotLine, View } from '../model.js';
import { bold, brandLine, clip, columns, faint, muted, pad, pct, width, wrap } from '../terminal.js';

type Paint = (text: string) => string;

/** What a section needs to draw itself: the result, the room there is and a few ways to write. */
export type Page = {
  v: View;
  w: number;
  details: boolean;
  guided: boolean;
  lines: string[];
  add(line: string): void;
  prose(text: string, indent?: number, color?: Paint): void;
  group(title: string): void;
  /** A command as it was typed, broken between arguments and never inside one that fits a line. */
  command(text: string, color?: Paint): void;
  /** A name in a narrow column and what is known about it. */
  fact(name: string, text: string, color?: Paint): void;
  results: Attempt[];
  win?: Attempt;
  /** The one trial the page is about, if there is one. */
  featured?: Attempt;
  showTrials: boolean;
  overview: boolean;
};

/** The lines of a function that take the time, with what is written there. */
export function hotLines(add: (line: string) => void, lines: HotLine[] | undefined, w: number) {
  if (!lines?.length) return;
  const digits = Math.max(...lines.map((at) => String(at.line).length));
  for (const at of lines)
    add(
      '  ' +
        pct(at.share).padStart(6) +
        '   ' +
        muted(String(at.line).padStart(digits)) +
        '  ' +
        clip(at.code ?? (at.call ? at.call + '()' : ''), w - digits - 15),
    );
}

export function factLines(name: string, text: string, w: number, color: Paint = (s) => s) {
  const column = Math.max(15, columns(name) + 2);
  if (w < 56) return wrap(name + ' · ' + text, w - 4).map((part) => '  ' + color(part));
  return wrap(text, w - column - 4).map(
    (part, i) => '  ' + muted(pad(i ? '' : name, column)) + color(part),
  );
}

export function page(v: View, details: boolean, guided: boolean): Page {
  const w = width();
  const lines: string[] = [];
  const add = (line: string) => {
    lines.push(line);
  };
  const prose = (text: string, indent = 2, color: Paint = (s) => s) => {
    for (const part of wrap(text, w - indent - 2)) add(' '.repeat(indent) + color(part));
  };
  const group = (title: string) => {
    // `Result  /  unique`: the subject in front, what it is about after it.
    const [name = '', ...about] = clip(title, w - 7).split('  /  ');
    const label = bold(name) + (about.length ? muted('  /  ' + about.join('  /  ')) : '');
    const spaced = /(^|\n)$/.test(lines.at(-1) ?? '');
    add(
      (spaced ? '' : '\n') + '  ' + label + '  ' + faint('─'.repeat(Math.max(0, w - columns(label) - 6))),
    );
  };
  const fact = (name: string, text: string, color: Paint = (s) => s) => {
    for (const line of factLines(name, text, w, color)) add(line);
  };
  const command = (text: string, color: Paint = muted) => {
    const parts = wrap(commandLabel(text), w - 4);
    // Three lines tell two commands apart. The rest is in the saved session.
    if (parts.length > 3 && !details) parts.splice(3, parts.length, '…');
    for (const part of parts) add('  ' + color(part));
  };
  const context = [v.action, details && v.session ? v.session : v.root ? basename(v.root) : '']
    .filter(Boolean)
    .join('  /  ');
  add('\n' + brandLine(context, w) + '\n');
  const results = (v.attempts ?? (v.attempt ? [v.attempt] : [])).filter((a) => !v.busy || a.result);
  const win = results.find((a) => a.id === v.winner);
  const showTrials =
    results.length > 0 && v.action !== 'diff' && v.action !== 'undo' && v.action !== 'apply';
  const overview = showTrials && !details && !v.busy;
  const featured = win ?? (results.length === 1 ? results[0] : undefined);
  return {
    v,
    w,
    details,
    guided,
    lines,
    add,
    prose,
    group,
    command,
    fact,
    results,
    win,
    featured,
    showTrials,
    overview,
  };
}
