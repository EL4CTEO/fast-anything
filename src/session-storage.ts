import { existsSync, unlinkSync } from 'node:fs';
import { join } from 'node:path';
import type { Session } from './model.js';
import { atomic, read } from './system.js';

const ordinary = 'session.json';
const gated = 'session-confirmation.json';

// The policy persists across resumed searches, fresh drafts and direct verification.
export function confirmationRequired(s: Session) {
  return !!(s.request?.confirm || s.search?.confirm || s.confirmation);
}

export function sessionFile(dir: string) {
  return [ordinary, gated].map((name) => join(dir, name)).find(existsSync);
}

export function readSession(dir: string) {
  for (const name of [ordinary, gated]) {
    try {
      const session = read<Session>(join(dir, name));
      if (name === gated && !confirmationRequired(session))
        throw new Error('The saved session is missing its confirmation policy.');
      return session;
    } catch (error) {
      // The writer can retire the ordinary file while a reader is opening it.
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
    }
  }
}

export function saveSession(dir: string, session: Session) {
  const legacy = join(dir, ordinary);
  const isolated = join(dir, gated);
  const confirm = confirmationRequired(session);
  if (!confirm && !existsSync(legacy) && existsSync(isolated))
    throw new Error('The saved session is missing its confirmation policy.');
  atomic(confirm ? isolated : legacy, JSON.stringify(session, null, 2));
  // Both versions hold the same project writer lock. Retiring the old name is
  // the commit point when converting an existing session: before it, readers
  // see the previous state. After it, 4.0.1 can neither find nor apply the session.
  if (confirm && existsSync(legacy)) unlinkSync(legacy);
}
