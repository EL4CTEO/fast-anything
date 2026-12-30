import { isUtf8 } from 'node:buffer';
import {
  chmodSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { copy } from '../checkout.js';
import { protectedSource, sourceSpelling } from '../languages.js';
import { idPattern } from '../meta.js';
import type { Attempt, Session } from '../model.js';
import { privateComponent } from '../private-files.js';
import { atomic, hash, nonce } from '../system.js';
import { safe, type Vault } from '../workspace.js';
import type { Host } from './state.js';

type Edit = { file: string; oldText: string; newText: string };
const limit = 2_000_000;

// Never accept a workspace path from the caller. Even a mounted dependency or an
// extra file placed in the copy must not turn this into a general file editor.
function location(v: Vault, s: Session, a: Attempt, file: string, dir = a.id + '/edit') {
  if (s.root !== v.root || !s.attempts.includes(a) || !idPattern.test(a.id))
    throw new Error('Choose a trial in this project.');
  if (
    (file !== a.focus.file && !a.additional?.some((h) => h.focus.file === file)) ||
    protectedSource(file) ||
    file.split('/').some(privateComponent)
  )
    throw new Error('Choose one of the prepared source files in this trial.');
  const state = v.dir(s.id);
  if (!lstatSync(safe(state, 'base/' + file)).isFile())
    throw new Error('Choose an existing source file in the snapshot.');
  return safe(state, dir + '/' + file);
}

function source(path: string) {
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.nlink !== 1 || stat.size > limit)
    throw new Error('Choose a regular, unlinked trial source file up to 2 MB.');
  const data = readFileSync(path);
  if (data.length > limit || data.includes(0) || !isUtf8(data))
    throw new Error('Only UTF-8 text sources up to 2 MB can be edited.');
  return { text: data.toString('utf8'), mode: stat.mode & 0o777 };
}

export function readDraftText(v: Vault, s: Session, a: Attempt, file: string): string {
  return source(location(v, s, a, sourceSpelling(file))).text;
}

export function editableDraft(s: Session, a: Attempt): boolean {
  return !s.applied && !s.delivery && a.result?.status !== 'keep';
}

function replace(text: string, { file, oldText, newText }: Edit) {
  // Many clients send LF even when the checkout uses CRLF. On mixed input,
  // never guess between two possible matches or rewrite the rest of the file.
  const crlf = (value: string) => value.replace(/(?<!\r)\n/g, '\r\n');
  const windows = crlf(oldText);
  const uniform = text.includes('\r\n') && !/(?<!\r)\n/.test(text);
  const hits = uniform || windows === oldText ? [windows] : [oldText, windows];
  const matches = hits.filter((candidate) => text.includes(candidate));
  const match = matches[0];
  if (!match) throw new Error('oldText was not found in ' + file + '. Read the trial source again.');
  const pos = text.indexOf(match);
  if (matches.length !== 1 || text.indexOf(match, pos + 1) !== -1)
    throw new Error('Ambiguous oldText in ' + file + '. Include more surrounding text.');
  const useCRLF = uniform || match.includes('\r\n');
  const next = useCRLF ? crlf(newText) : newText;
  if (match === next) throw new Error('The replacement leaves ' + file + ' unchanged.');
  const result = text.slice(0, pos) + next + text.slice(pos + match.length);
  if (Buffer.byteLength(result) > limit) throw new Error('Trial source would exceed 2 MB.');
  return result;
}

type Change = { file: string; before: string; after: string; mode: number };

function replacements(edits: Edit[], locate: (file: string) => string) {
  if (!edits.length || edits.length > 64) throw new Error('Supply 1 to 64 trial replacements.');
  const changes = new Map<string, Change>();
  let total = 0;
  for (const edit of edits) {
    const { oldText, newText } = edit;
    const file = sourceSpelling(edit.file);
    if (
      !oldText ||
      !oldText.isWellFormed() ||
      !newText.isWellFormed() ||
      oldText.includes('\0') ||
      newText.includes('\0')
    )
      throw new Error('Use UTF-8 text replacements with non-empty oldText.');
    total += Buffer.byteLength(oldText) + Buffer.byteLength(newText);
    if (total > 500_000) throw new Error('Keep combined replacements within 500,000 bytes.');
    let change = changes.get(file);
    if (!change) {
      const { text, mode } = source(locate(file));
      change = { file, before: text, after: text, mode };
      changes.set(file, change);
    }
    change.after = replace(change.after, edit);
  }
  for (const change of changes.values())
    if (change.after === change.before) throw new Error('Edits cancel out in ' + change.file + '.');
  return changes;
}

/** Call under the vault writer lock. Edits to one source are evaluated in order. */
export function editDraft(v: Vault, s: Session, a: Attempt, edits: Edit[], dir?: string): void {
  if (!editableDraft(s, a))
    throw new Error('Cannot edit an applied or verified trial. Prepare a new draft.');
  const locate = (file: string) => location(v, s, a, file, dir);
  const changes = replacements(edits, locate);
  writeDraft(changes, locate);
}

function writeDraft(changes: Map<string, Change>, locate: (file: string) => string) {
  // Never truncate an existing file. Check for concurrent editor saves again
  // immediately before publishing, including when rolling a partial batch back.
  function put({ file, mode, before, after }: Change, undo = false) {
    const path = locate(file);
    const suffix = '.' + nonce() + '.tmp';
    const tmp = path + suffix;
    writeFileSync(tmp, undo ? before : after, { mode, flag: 'wx' });
    try {
      chmodSync(tmp, mode);
      const current = source(locate(file));
      if (current.mode !== mode || current.text !== (undo ? after : before))
        throw new Error('Trial file changed while editing ' + file + '. Read the trial source again.');
      renameSync(tmp, path);
    } catch (error) {
      try {
        if (locate(file) === path) unlinkSync(tmp);
      } catch {
        // Preserve the write error if a directory is no longer safe.
      }
      throw error;
    }
  }

  const done: Change[] = [];
  try {
    for (const change of changes.values()) {
      put(change);
      done.push(change);
    }
  } catch (error) {
    const failed: string[] = [];
    for (const change of done.reverse())
      try {
        put(change, true);
      } catch {
        failed.push(change.file);
      }
    if (failed.length)
      throw new Error('Could not roll back trial files ' + failed.join(', ') + '. Review the draft.', {
        cause: error,
      });
    throw error;
  }
}

const pendingPath = (v: Vault, s: Session, a: Attempt) => safe(v.dir(s.id), a.id + '/draft-edits.json');

export function pendingDraft(v: Vault, s: Session, a: Attempt) {
  return a.workloadEdit && !!lstatSync(pendingPath(v, s, a), { throwIfNoEntry: false });
}

// Keep inline edits independent of checkout work. An insufficient budget
// or interrupted copy can be resumed using the same session and attempt.
export function stageDraft(v: Vault, s: Session, a: Attempt, edits: Edit[]) {
  atomic(pendingPath(v, s, a), JSON.stringify(edits));
}

export async function materializeDraft(engine: Host, s: Session, a: Attempt) {
  const v = engine.vault;
  const state = v.dir(s.id);
  const journal = pendingPath(v, s, a);
  const info = lstatSync(journal);
  if (!info.isFile() || info.nlink !== 1 || info.size > 4_000_000)
    throw new Error('Invalid saved draft edits.');
  const data = readFileSync(journal, 'utf8');
  const edits = JSON.parse(data) as Edit[];
  const key = hash(data);
  const edit = safe(state, a.id + '/edit');
  const marker = (checkout: string) => {
    const git = join(checkout, '.git');
    if (!lstatSync(git).isDirectory()) throw new Error('Invalid saved draft checkout.');
    return safe(git, 'fast-draft-edits');
  };
  if (lstatSync(edit, { throwIfNoEntry: false })) {
    if (readFileSync(marker(edit), 'utf8') !== key)
      throw new Error('The saved draft edits need recovery before this checkout can be verified.');
    unlinkSync(journal);
    return;
  }
  engine.signal?.throwIfAborted();
  engine.progress('Creating the saved draft checkout');
  const staged = a.id + '/draft-' + nonce();
  const tree = safe(state, staged);
  mkdirSync(tree, { mode: 0o700 });
  const { dev, ino } = lstatSync(tree, { bigint: true });
  const start = performance.now();
  try {
    await copy(v, s, tree, engine.progress, engine.signal, 'draft', { dev, ino });
    (s.scan.verificationCosts ??= {}).draft = (performance.now() - start) / 1000;
    engine.signal?.throwIfAborted();
    const locate = (file: string) => location(v, s, a, file, staged);
    let changes: Map<string, Change> | undefined;
    let invalid: unknown;
    try {
      changes = replacements(edits, locate);
    } catch (error) {
      invalid = error;
    }
    if (changes) writeDraft(changes, locate);
    atomic(marker(tree), key);
    renameSync(tree, safe(state, a.id + '/edit'));
    unlinkSync(journal);
    if (invalid) throw invalid;
  } finally {
    const current = lstatSync(tree, { throwIfNoEntry: false, bigint: true });
    if (
      current?.isDirectory() &&
      current.dev === dev &&
      current.ino === ino &&
      safe(state, staged) === tree
    )
      await rm(tree, { recursive: true, force: true, maxRetries: 3 }).catch(() => {});
  }
}
