import { inflateRawSync } from 'node:zlib';
import { graphics } from './brand.generated.js';

export type RenderMode = 'sixel' | 'blocks' | 'plain';
export function logoMode(env: NodeJS.ProcessEnv, colors: boolean, menu = false): RenderMode {
  if (!colors || env.FAST_ANYTHING_LOGO === 'plain') return 'plain';
  if (env.FAST_ANYTHING_LOGO === 'blocks' || env.TMUX || env.STY) return 'blocks';
  if (env.FAST_ANYTHING_LOGO === 'sixel') return 'sixel';
  if (menu) return 'blocks';
  if (env.TERM?.includes('sixel')) return 'sixel';
  if (
    process.platform === 'win32' &&
    env.WT_SESSION &&
    !env.TERM_PROGRAM &&
    !env.TERM?.startsWith('screen')
  )
    return 'sixel';
  return 'blocks';
}
function color(index: number, light: boolean) {
  const paper = light ? 250 : 12;
  const ink = index > 8 ? [255, 106, 43] : light ? [18, 18, 18] : [243, 240, 231];
  const opacity = index > 8 ? (index - 8) / 8 : index / 8;
  return ink.map((channel) => Math.round(paper + (channel - paper) * opacity));
}
// The vector raster is compressed before shipping. Color dependent pixels
// use the original brand colors and a small set of blended edge shades.
export function graphic(size: keyof typeof graphics, light: boolean) {
  const image = graphics[size];
  const palette = Array.from(
    { length: 16 },
    (_, i) =>
      '#' +
      (i + 1) +
      ';2;' +
      color(i + 1, light)
        .map((c) => Math.round((100 * c) / 255))
        .join(';'),
  ).join('');
  return (
    '\x1bP0;1;0q' +
    image.size +
    palette +
    inflateRawSync(Buffer.from(image.data, 'base64')).toString('ascii') +
    '\x1b\\'
  );
}

// Half blocks preserve the slant of the mark in three rows without painting
// a background. These glyphs occupy one cell in a monospace terminal.
export function blockIcon(light: boolean) {
  const ink = light ? '18;18;18' : '243;240;231';
  const accent = light ? '184;65;13' : '255;106;43';
  return ['  ▄████████▀', ' ▄█████▀', '▄██▀'].map(
    (bar, i) => '\x1b[38;2;' + (i === 2 ? accent : ink) + 'm' + bar.padEnd(12) + '\x1b[0m',
  );
}
