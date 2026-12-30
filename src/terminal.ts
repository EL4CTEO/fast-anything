import { graphic, blockIcon, logoMode } from './brand.js';
import { stripVTControlCharacters } from 'node:util';
import { version } from './meta.js';
import { clean } from './system.js';

export const ansi = Boolean(process.stdout.isTTY && !process.env.NO_COLOR && process.env.TERM !== 'dumb');
export const interactive = Boolean(process.stdout.isTTY && process.env.TERM !== 'dumb');
const light = Number(process.env.COLORFGBG?.split(';').at(-1)) >= 7;
export const width = () => Math.min(104, Math.max(28, (process.stdout.columns ?? 92) - 2));
const paint = (n: string) => (s: string) => (ansi ? '\x1b[' + n + 'm' + s + '\x1b[0m' : s);
export const coral = paint(light ? '38;2;184;65;13' : '38;2;255;106;43'),
  ivory = paint(light ? '38;2;18;18;18' : '38;2;243;240;231'),
  mint = paint(light ? '38;2;5;112;88' : '38;2;83;217;174'),
  muted = paint(light ? '38;2;79;87;93' : '38;2;161;165;169'),
  // Rules and the empty part of a bar: there to guide the eye, never to be read.
  faint = paint(light ? '38;2;196;200;204' : '38;2;74;78;83'),
  bold = paint('1'),
  amber = paint(light ? '38;2;150;83;0' : '38;2;255;196;101');
export const selected = paint(
  light ? '1;48;2;255;233;221;38;2;127;45;12' : '1;48;2;62;36;25;38;2;255;191;156',
);
export function pad(text: string, n: number) {
  const label = clip(text, n);
  return label + ' '.repeat(Math.max(0, n - columns(label)));
}
export function brandLine(context?: string, w = width()) {
  const title = ivory('FAST ') + coral('ANYTHING');
  const detail = context ? '  ' + muted('/') + '  ' + ivory(clip(context, w - 21)) : '';
  const tag = 'v' + version;
  const room = w - columns(title + detail) - tag.length - 4;
  return '  ' + title + detail + (room >= 3 ? ' '.repeat(room) + muted(tag) : '');
}
export const plain = (s: string) => clean(stripVTControlCharacters(s)).replace(/[\r\n\t]+/g, ' ');
const wide =
  /[\u1100-\u115F\u2E80-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE10-\uFE6F\uFF01-\uFF60\uFFE0-\uFFE6\u{1F300}-\u{1FAFF}\u{20000}-\u{3FFFF}]/u;
let segmenter: Intl.Segmenter | undefined;
function glyphs(s: string) {
  if (!/[\p{M}\u200D\u{1F1E6}-\u{1F1FF}\u{1F3FB}-\u{1F3FF}]/u.test(s)) return Array.from(s);
  segmenter ??= new Intl.Segmenter(undefined, { granularity: 'grapheme' });
  return Array.from(segmenter.segment(s), (p) => p.segment);
}
const cells = (c: string) =>
  wide.test(c) || /[\uFE0F\u{1F1E6}-\u{1F1FF}]/u.test(c) ? 2 : /^[\p{M}\u200D\u200B]+$/u.test(c) ? 0 : 1;
export const columns = (text: string) => {
  const s = plain(text);
  return /^[\x20-\x7e]*$/.test(s) ? s.length : glyphs(s).reduce((n, c) => n + cells(c), 0);
};
export function clip(text: string, n = width() - 4) {
  const s = plain(text);
  if (n < 1) return '';
  if (columns(s) <= n) return s;
  let used = 0,
    out = '';
  for (const c of glyphs(s)) {
    used += cells(c);
    if (used > n - 1) break;
    out += c;
  }
  return out + '…';
}
export function wrap(text: string, size = width() - 4) {
  let current = '';
  const lines: string[] = [];
  for (let word of plain(text).trim().split(/\s+/)) {
    if (current && columns(current + ' ' + word) > size) {
      lines.push(current);
      current = '';
    }
    while (columns(word) > size) {
      let part = '';
      for (const c of glyphs(word)) {
        if (columns(part + c) > size) break;
        part += c;
      }
      if (!part) break;
      // A path breaks after a separator when one sits in the second half of the line, so a file name
      // is not cut in two.
      const at = Math.max(part.lastIndexOf('\\'), part.lastIndexOf('/'));
      if (at >= part.length / 2 && at < part.length - 1) part = part.slice(0, at + 1);
      lines.push(part);
      word = word.slice(part.length);
    }
    current = current ? current + ' ' + word : word;
  }
  if (current) lines.push(current);
  return lines;
}
export const pct = (n: number) => (n * 100).toFixed(1) + '%';
export const time = (s: number) =>
  s >= 1 ? s.toFixed(2) + ' s' : s >= 0.001 ? (s * 1000).toFixed(1) + ' ms' : (s * 1e6).toFixed(1) + ' µs';
export function bar(share: number, w = 16, color = coral) {
  const value = Math.min(1, Math.max(0, share));
  const filled = Math.min(w, Math.max(value > 0 ? 1 : 0, Math.round(value * w)));
  return ansi
    ? color('━'.repeat(filled)) + faint('─'.repeat(w - filled))
    : '█'.repeat(filled) + '░'.repeat(w - filled);
}

// Keep the function visible when a deep package path would fill the row.
export function location(file: string, name: string, n: number) {
  const full = file + '::' + name;
  if (columns(full) <= n) return plain(full);
  const leaf = '…/' + file.split('/').at(-1) + '::' + name;
  if (columns(leaf) <= n) return plain(leaf);
  const short = name.split('.<locals>.').at(-1) ?? name;
  return clip(short, n);
}

export function sampleBar(share: number, w: number) {
  if (ansi) {
    // Keep air between rows, even in terminals whose block glyphs touch.
    const units = Math.round(Math.max(0, Math.min(1, share)) * w * 2);
    const mark =
      units === 0 && share > 0 ? '·' : '━'.repeat(Math.floor(units / 2)) + (units % 2 ? '╸' : '');
    return coral(mark) + faint('─'.repeat(w - mark.length));
  }
  const n = Math.min(w * 8, Math.max(share > 0 ? 1 : 0, Math.round(share * w * 8)));
  const mark = '█'.repeat(Math.floor(n / 8)) + (n % 8 ? '▏▎▍▌▋▊▉'[(n % 8) - 1] : '');
  return mark + '░'.repeat(w - Math.ceil(n / 8));
}
export function logo(context?: string, large = false, path?: string) {
  const w = width();
  const mode = logoMode(process.env, ansi, path !== undefined);
  const label = context ?? 'Measure, optimize and verify';
  const versionLabel = 'v' + version;
  const location = path ? '  ' + muted(clip(path, w - 4)) + '\n' : '';
  const caption = muted(versionLabel) + '   ' + ivory(clip(label, w - versionLabel.length - 7));
  if (mode === 'sixel' && w >= 41) {
    const variant = w >= 80 && large ? 'large' : w >= 58 ? 'normal' : 'small';
    return '\n  ' + graphic(variant, light) + '\n  ' + caption + '\n' + location;
  }
  const title = ivory('FAST ') + coral('ANYTHING');
  if (mode === 'blocks' && w >= 44 && (process.stdout.rows ?? 30) >= 20) {
    const lines = blockIcon(light);
    const space = w - 19;
    const side = [
      bold(ivory('FAST ')) + bold(coral('ANYTHING')) + '  ' + muted(versionLabel),
      ivory(clip(label, space)),
      path ? muted(clip(path, space)) : '',
    ];
    return '\n' + lines.map((s, i) => '  ' + s + (side[i] ? '    ' + side[i] : '')).join('\n') + '\n';
  }
  return (
    '\n  ' +
    title +
    (w >= 41 ? '   ' + muted(versionLabel) : '') +
    '\n  ' +
    muted(clip(label, w - 4)) +
    '\n' +
    location
  );
}
