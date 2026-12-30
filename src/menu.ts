import { createInterface, emitKeypressEvents, type Key } from 'node:readline';
import { PassThrough } from 'node:stream';
import {
  amber,
  bold,
  clip,
  columns,
  coral,
  faint,
  interactive,
  ivory,
  muted,
  pad,
  plain,
  selected,
  width,
  wrap,
} from './terminal.js';

export type MenuItem = { value: string; label: string; hint?: string; keywords?: string };
type Indexed = { item: MenuItem; text: string };
const index = (item: MenuItem): Indexed => ({
  item,
  text: plain(
    [item.label, item.hint, item.keywords, /^\d+$/.test(item.value) ? '' : item.value]
      .filter(Boolean)
      .join(' '),
  ).toLowerCase(),
});

export class MenuState {
  cursor = 0;
  filter?: string;
  private initial: Indexed[];
  private all: Indexed[];
  visible: Indexed[];
  constructor(
    readonly title: string,
    items: MenuItem[],
    extra: MenuItem[] = [],
  ) {
    this.visible = this.initial = items.map(index);
    this.all = [...this.visible, ...extra.map(index)];
  }
  search(query?: string) {
    this.filter = query;
    const words = query?.trim().toLowerCase().split(/\s+/).filter(Boolean);
    this.visible = words?.length
      ? this.all.filter(({ text }) => words.every((w) => text.includes(w)))
      : this.initial;
    this.cursor = 0;
  }
  key(s: string | undefined, key: Key, step: number) {
    const name = key.name;
    if (key.ctrl && (name === 'c' || name === 'd')) return 'interrupt';
    if (name === 'escape') {
      if (this.filter === undefined) return 'back';
      this.search();
    } else if (name === 'return' || name === 'enter') {
      if (this.visible.length) return 'select';
    } else if (name === 'up' || (this.filter === undefined && s === 'k')) {
      if (this.visible.length) this.cursor = (this.cursor + this.visible.length - 1) % this.visible.length;
    } else if (name === 'down' || (this.filter === undefined && s === 'j')) {
      if (this.visible.length) this.cursor = (this.cursor + 1) % this.visible.length;
    } else if (name === 'home') this.cursor = 0;
    else if (name === 'end') this.cursor = Math.max(0, this.visible.length - 1);
    else if (name === 'pageup') this.cursor = Math.max(0, this.cursor - step);
    else if (name === 'pagedown')
      this.cursor = Math.max(0, Math.min(this.visible.length - 1, this.cursor + step));
    else if (this.filter !== undefined) {
      if (name === 'backspace') this.search(Array.from(this.filter).slice(0, -1).join(''));
      else if (key.ctrl && name === 'u') this.search('');
      else if (!key.meta && !key.ctrl && s && plain(s) === s && columns(this.filter) < 100)
        this.search(this.filter + s);
    } else if (s === '/' || (key.ctrl && name === 'f')) this.search('');
    else if (s && /^[1-9]$/.test(s) && Number(s) <= this.visible.length) this.cursor = Number(s) - 1;
    return 'redraw';
  }
  get current() {
    return this.visible[this.cursor]?.item;
  }
}

export function menuFrame(state: MenuState, w: number, rows: number) {
  const max = Math.min(88, Math.max(12, w));
  const size = Math.max(1, rows - 1);
  const { visible, cursor, filter } = state;
  const count = visible.length;
  const at = count ? cursor + 1 + ' / ' + count : '0 matches';
  const lines: string[] = [];
  const headline = filter === undefined ? state.title : '/ ' + (filter || 'Search') + '▏';
  const footer =
    filter === undefined
      ? [
          '↑↓ Move    1–9 Jump    Enter Choose    / Search    Esc Back',
          '↑↓ Move   Enter Choose   / Search   Esc Back',
          '↑↓ Move  ↵ Pick  / Find  Esc Back',
          '↑↓  ↵ Pick  / Find  Esc',
        ]
      : [
          '↑↓ Move    Enter Choose    Backspace Delete    Esc Clear search',
          '↑↓ Move   Enter Choose   Esc Clear search',
          '↑↓ Move  ↵ Pick  Esc Clear',
          '↵ Pick   Esc Clear',
        ];
  const help = footer.find((s) => columns(s) <= max - 3) ?? '↑↓  ↵  /';
  const titleSpace = max - 5 - columns(at);
  if (size >= 3) {
    const header =
      filter === undefined && size >= 10 && titleSpace >= 14 ? wrap(headline, titleSpace) : [headline];
    if (header.length > 3) header.splice(2, header.length - 2, header.slice(2).join(' '));
    lines.push(
      titleSpace < 6
        ? '  ' + bold(clip(headline, max - 2))
        : '  ' +
            bold(pad(header[0] ?? '', titleSpace)) +
            '  ' +
            (filter === undefined ? muted(at) : coral(at)),
    );
    for (const part of header.slice(1)) lines.push('  ' + bold(clip(part, max - 3)));
  }
  if (size >= 7) lines.push('  ' + faint('─'.repeat(max - 3)));
  const showGuide = size >= 4;
  // On narrow screens give the selected option its full width below the list.
  // Reserve the same space across cursor moves so the menu does not jump.
  const below = max >= 57 || size < 8 ? 0 : size >= 11 && max < 42 ? 2 : 1;
  const limit = Math.min(12, size - lines.length - Number(showGuide) - below - Number(size >= 10));
  const start = Math.max(0, Math.min(count - limit, cursor - Math.floor(limit / 2)));
  const page = visible.slice(start, start + limit);
  const digits = String(Math.max(9, count)).length;
  const body = max - 6 - digits;
  const split = Math.min(Math.max(22, ...page.map((i) => columns(i.item.label))), Math.floor(body * 0.57));
  for (const [i, { item }] of page.entries()) {
    const n = i + start;
    const active = n === cursor;
    const number = String(n + 1).padStart(digits);
    const detail = max >= 57 && item.hint;
    const label = pad(item.label, detail ? split : body);
    const right = detail ? '  ' + pad(detail, body - split - 2) : '';
    lines.push(
      active
        ? ' ' + selected('› ' + number + '  ' + label + right + ' ')
        : '   ' + muted(number) + '  ' + ivory(right ? label : label.trimEnd()) + muted(right.trimEnd()),
    );
  }
  if (!count) lines.push('  ' + amber(clip('No matches. Press Esc to clear.', max - 2)));
  if (below) {
    const active = state.current;
    const full = active && columns(active.label) > body ? active.label : '';
    const info = wrap([full, active?.hint].filter(Boolean).join(' · '), max - 3);
    for (let i = 0; i < below; i++) {
      const text = i === below - 1 ? info.slice(i).join(' ') : (info[i] ?? '');
      lines.push('  ' + muted(clip(text, max - 3)));
    }
  }
  if (size >= 10) lines.push('');
  if (showGuide) lines.push('  ' + muted(help));
  return { lines, limit };
}

export class MenuInterrupt extends Error {
  constructor() {
    super('Operation cancelled.');
  }
}

// Windows can still have a pending console read after an isolated Esc.
// Switching the console mode at that point can strand the next read.
// Own raw mode for the whole interactive session, including running jobs.
export async function withKeyboard<T>(run: () => Promise<T>) {
  const input = process.stdin;
  const raw = !!input.isRaw;
  emitKeypressEvents(input);
  if (!raw) input.setRawMode(true);
  try {
    return await run();
  } finally {
    input.pause();
    if (!raw) input.setRawMode(false);
  }
}

// Keep keys typed during a long scan out of the following confirmation.
export function watchStop(cancel: () => void) {
  const input = process.stdin;
  const raw = !!input.isRaw;
  emitKeypressEvents(input);
  const stop = (_s: unknown, key: Key) => {
    if (key.ctrl && (key.name === 'c' || key.name === 'd')) cancel();
  };
  if (!raw) input.setRawMode(true);
  input.on('keypress', stop);
  input.once('end', cancel);
  input.resume();
  return () => {
    input.off('keypress', stop);
    input.off('end', cancel);
    input.pause();
    if (!raw) input.setRawMode(false);
  };
}

const rowsOf = (lengths: number[], cols: number) =>
  lengths.reduce((total, len) => total + Math.max(1, Math.ceil(len / cols)), 0);

// Only redraw this menu's lines. Keep previous results and the user's shell history intact.
// Notes explain the question. They leave the screen with it, so going back never piles them up.
export async function choose(
  title: string,
  items: MenuItem[],
  extra: MenuItem[] = [],
  keepRows = 0,
  notes: string[] = [],
): Promise<string | undefined> {
  const input = process.stdin,
    output = process.stdout;
  const state = new MenuState(title, items, extra);
  const raw = !!input.isRaw;
  const noteRows = rowsOf(notes.map(columns), Math.max(1, output.columns ?? 92));
  // Too tall to redraw with the menu: print the notes once so none of them is cut.
  const fits = interactive && noteRows + 11 <= (output.rows ?? 24) - keepRows;
  if (!fits) for (const line of notes) console.log(line);
  const head = fits ? notes : [];
  let previous: number[] = [],
    step = 1;
  const erase = () => {
    if (!interactive) return previous.length ? '\n' : '';
    if (!previous.length) return '';
    const cols = Math.max(1, output.columns ?? 92);
    const rows = rowsOf(previous, cols);
    const n = Math.max(0, Math.min(rows - 1, (output.rows ?? 24) - 1));
    return '\r' + (n ? '\x1b[' + n + 'A' : '') + '\x1b[J';
  };
  const paint = () => {
    const height = output.rows ?? 24;
    const available = Math.min(height, Math.max(6, height - keepRows - (fits ? noteRows : 0)));
    const frame = menuFrame(state, Math.min(width(), (output.columns ?? 92) - 1), available);
    const lines = [...head, ...frame.lines];
    const next = erase() + lines.join('\n');
    previous = lines.map(columns);
    step = frame.limit;
    output.write(next);
  };
  let keypress: ((s: string | undefined, key: Key) => void) | undefined;
  let interrupted: (() => void) | undefined;
  let settled = false;
  try {
    emitKeypressEvents(input);
    if (!raw) input.setRawMode(true);
    if (interactive) output.write('\x1b[?25l');
    return await new Promise<string | undefined>((resolve, reject) => {
      interrupted = () => {
        settled = true;
        reject(new MenuInterrupt());
      };
      keypress = (s, key) => {
        if (settled) return;
        const action = state.key(s, key, step);
        if (action === 'interrupt') return interrupted?.();
        if (action === 'redraw') return paint();
        settled = true;
        resolve(action === 'select' ? state.current?.value : undefined);
      };
      input.on('keypress', keypress);
      input.once('end', interrupted);
      process.once('SIGINT', interrupted);
      process.once('SIGTERM', interrupted);
      process.once('SIGHUP', interrupted);
      output.on('resize', paint);
      input.resume();
      paint();
    });
  } finally {
    output.off('resize', paint);
    if (keypress) input.off('keypress', keypress);
    if (interrupted) {
      input.off('end', interrupted);
      process.off('SIGINT', interrupted);
      process.off('SIGTERM', interrupted);
      process.off('SIGHUP', interrupted);
    }
    input.pause();
    try {
      if (!raw) input.setRawMode(false);
    } finally {
      output.write(erase() + (interactive ? '\x1b[?25h' : ''));
    }
  }
}

const cancel = Symbol('back');
export function isCancel(value: unknown): value is typeof cancel {
  return value === cancel;
}
export async function confirm({
  message,
  initialValue,
  notes = [],
}: {
  message: string;
  initialValue: boolean;
  notes?: string[];
}): Promise<boolean | typeof cancel> {
  const yes = { value: 'yes', label: 'Yes' },
    no = { value: 'no', label: 'No' };
  // Never clip the substance of an approval on a small screen.
  const separate = wrap(message, width() - 13).length > 3 || (process.stdout.rows ?? 24) < 11;
  const id = await choose(
    separate ? 'Continue?' : message,
    initialValue ? [yes, no] : [no, yes],
    [],
    0,
    separate ? [...notes, ...wrap(message).map((part) => '  ' + ivory(part))] : notes,
  );
  return id === undefined ? cancel : id === 'yes';
}
type Question = {
  message: string;
  placeholder?: string;
  defaultValue?: string;
  validate?: (v: string) => string | undefined;
};

// Let readline handle editing, paste, Unicode and Windows paths. No history is persisted.
export async function text(q: Question): Promise<string | typeof cancel> {
  // Give readline its own stream. Closing a text field must not switch
  // Windows out of raw mode while another terminal read is pending.
  const input = new PassThrough(),
    output = process.stdout;
  const rl = createInterface({ input, output, terminal: interactive, historySize: 0 });
  const cols = () => Math.max(1, output.columns ?? 92);
  let rows = 0;
  const print = (line: string) => {
    console.log(line);
    rows += rowsOf([columns(line)], cols());
  };
  const escape = (_s: unknown, key: Key) => {
    if (key.name === 'escape') {
      rows += rl.getCursorPos().rows;
      rl.close();
    }
  };
  if (interactive) input.on('keypress', escape);
  process.stdin.pipe(input);
  try {
    const hint = q.defaultValue
      ? 'Enter for ' + q.defaultValue
      : q.placeholder
        ? 'Example  ' + q.placeholder
        : '';
    for (const line of wrap(q.message)) print('  ' + bold(line));
    if (hint) for (const line of wrap(hint)) print('  ' + muted(line));
    return await new Promise<string | typeof cancel>((resolve, reject) => {
      rl.once('SIGINT', () => reject(new MenuInterrupt()));
      rl.once('close', () => resolve(cancel));
      const ask = () =>
        rl.question('  ' + coral('› '), (answer) => {
          rows += Math.floor((4 + columns(answer)) / cols()) + 1;
          const value = answer.trim() || q.defaultValue;
          if (!value) return resolve(cancel);
          const warning = q.validate?.(value);
          if (!warning) return resolve(value);
          for (const line of wrap(warning)) print('  ' + amber(line));
          ask();
        });
      ask();
    });
  } finally {
    process.stdin.unpipe(input);
    input.off('keypress', escape);
    rl.close();
    input.destroy();
    // The answer shows up in the next step, so the question leaves the screen like a menu does.
    const up = Math.min(rows, (output.rows ?? 24) - 1);
    if (interactive) output.write('\r' + (up ? '\x1b[' + up + 'A' : '') + '\x1b[J');
  }
}
