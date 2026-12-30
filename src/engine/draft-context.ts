import { lstatSync, readFileSync } from 'node:fs';
import type { Attempt, Session, View } from '../model.js';
import { privateComponent } from '../private-files.js';
import { safe, type Vault } from '../workspace.js';

// Check only a named source, never a project-wide diff or a caller-provided path.
// The original can contain unrelated work. Do not copy it or expose its text.
export function missingEdit(
  v: Vault,
  s: Session,
  a: Attempt,
  file: string,
): NonNullable<View['missingEdit']> {
  const targets = [a.focus, ...(a.additional ?? []).map((h) => h.focus)];
  if (!targets.some((t) => t.file === file) || file.split('/').some(privateComponent)) return { file };
  try {
    const live = safe(v.root, file);
    const base = safe(v.dir(s.id), 'base/' + file);
    const regular = (path: string) => {
      const st = lstatSync(path);
      return st.isFile() && st.nlink === 1 && st.size <= 2_000_000;
    };
    if (regular(live) && regular(base) && !readFileSync(live).equals(readFileSync(base)))
      return { file, projectChanged: true };
  } catch {
    // Missing or inaccessible files cannot establish drift.
  }
  return { file };
}

export async function excerpt(v: Vault, s: Session, a: Attempt, range: string, file = a.focus.file) {
  const [start = 0, last = 0] = range.split(':').map(Number);
  if (start < 1 || last < start || last - start >= 100)
    throw new Error('Use --lines START:END with 1 to 100 lines, starting at line 1 or later.');
  const { readDraftText, editableDraft } = await import('./draft.js');
  const source = readDraftText(v, s, a, file);
  const lines = source.split('\n');
  if (lines.at(-1) === '' && lines.length > 1) lines.pop();
  if (start > lines.length)
    throw new Error('Draft has only ' + lines.length + ' lines. Choose an earlier range.');
  const end = Math.min(last, lines.length);
  // Keep internal endings intact, but omit the entire final line separator.
  const text = lines
    .slice(start - 1, end)
    .join('\n')
    .replace(/\r$/, '');
  if (Buffer.byteLength(text) > 16000) throw new Error('Draft excerpt exceeds 16 KB. Request fewer lines.');
  return { attempt: a.id, editable: editableDraft(s, a), file, start, end, total: lines.length, text };
}
