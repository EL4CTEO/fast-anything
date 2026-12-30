// Render the checked-in vectors once. The CLI has no native graphics dependency.
// One byte per pixel holds the ink (ivory or orange) and 8 levels of coverage.
import { readFileSync, writeFileSync } from 'node:fs';
import { deflateRawSync } from 'node:zlib';
import { Resvg } from '@resvg/resvg-js';

function raster(name, width) {
  const svg = readFileSync(new URL('../docs/assets/' + name + '.svg', import.meta.url));
  const r = new Resvg(svg, { fitTo: { mode: 'width', value: width } }).render();
  const p = r.pixels;
  const bytes = new Uint8Array(r.width * r.height);
  for (let i = 0; i < bytes.length; i++) {
    const [red, green, , alpha] = p.subarray(4 * i, 4 * i + 4);
    const amount = Math.round((alpha * 8) / 255);
    if (amount > 0) bytes[i] = amount + (green * 1.5 < red ? 8 : 0);
  }
  return { width: r.width, height: r.height, bytes };
}

function rle(text) {
  return text.replace(/(.)\1{3,}/g, (run) => '!' + run.length + run[0]);
}
// Encode six vertical pixels per byte. Each color plane begins at the
// left edge of the current band. Empty pixels keep the terminal background.
function sixel(image) {
  const { width, height, bytes } = image;
  const bands = [];
  for (let start = 0; start < height; start += 6) {
    const planes = [];
    for (let color = 1; color <= 16; color++) {
      let data = '';
      for (let x = 0; x < width; x++) {
        let bits = 0;
        for (let bit = 0; bit < 6; bit++) if (bytes[(start + bit) * width + x] === color) bits |= 1 << bit;
        data += String.fromCharCode(63 + bits);
      }
      data = data.replace(/\?+$/, '');
      if (data) planes.push('#' + color + rle(data));
    }
    bands.push(planes.join('$'));
  }
  const command = '"1;1;' + width + ';' + height;
  return { size: command, data: deflateRawSync(bands.join('-'), { level: 9 }).toString('base64') };
}
const art = {
  large: sixel(raster('wordmark-gap', 540)),
  normal: sixel(raster('wordmark-gap', 380)),
  small: sixel(raster('wordmark-gap', 260)),
  mark: sixel(raster('mark', 58)),
};
const source = [
  '// Generated from docs/assets by npm run brand. Do not edit by hand.',
  'export const graphics = {',
  ...Object.entries(art).map(([k, v]) => `  ${k}: { size: '${v.size}', data: '${v.data}' },`),
  '} as const;',
  '',
].join('\n');
writeFileSync(new URL('../src/brand.generated.ts', import.meta.url), source);
