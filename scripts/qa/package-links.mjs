import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { posix, resolve } from 'node:path';

export function brokenLinks(files, text) {
  const missing = new Set();
  for (const path of files) {
    if (!/\.md$/i.test(path)) continue;
    const source = text(path).replace(/^\x60\x60\x60[^\n]*\n[\s\S]*?^\x60\x60\x60.*$/gm, '');
    for (const match of source.matchAll(/\]\(\s*<?([^\s)>]+)|\b(?:href|src|srcset)=["']([^"']+)/gi)) {
      const link = (match[1] ?? match[2]).split(/[?#]/)[0];
      if (!link || /^(?:[a-z][\w+.-]*:|\/\/)/i.test(link)) continue;
      const target = posix.join(posix.dirname(path), decodeURIComponent(link)).replace(/\/$/, '');
      if (files.has(target) || [...files].some((file) => file.startsWith(target + '/'))) continue;
      missing.add(path + ' -> ' + link);
    }
  }
  return [...missing];
}

if (import.meta.main) {
  const archive = resolve(process.argv[2]);
  const tar = (mode, ...files) =>
    execFileSync('tar', [mode, archive, ...files], {
      encoding: 'utf8',
      windowsHide: true,
      maxBuffer: 16 * 1024 * 1024,
    });
  const entries = tar('-tf').split(/\r?\n/).filter(Boolean);
  assert.ok(
    entries.every((file) => file.startsWith('package/')),
    'Expected an npm archive',
  );
  const files = new Set(entries.map((file) => file.slice('package/'.length)));
  assert.ok(files.has('README.md') && files.has('docs/cli.md'), 'Missing package documentation');
  // Read only the Markdown bytes from the actual tarball. Never extract paths into the checkout.
  const missing = brokenLinks(files, (path) => tar('-xOf', 'package/' + path));
  assert.deepEqual(missing, [], 'Broken local package links\n' + missing.join('\n'));
  console.log(
    'Checked local links in ' +
      [...files].filter((path) => /\.md$/i.test(path)).length +
      ' Markdown files.',
  );
}
