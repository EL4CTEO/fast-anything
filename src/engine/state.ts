import { opportunity, priorities, repeatedInputs } from '../insights.js';
import { importSites } from '../python/import-sites.js';
import { driverLine } from '../python/driver-line.js';
import { caps } from '../limits.js';
import type { Opportunity, Options, Progress, Scan, Search, Session, View } from '../model.js';
import { choose, objective } from '../optimizer.js';
import { type Vault, safe } from '../workspace.js';
import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';

/** What the parts of the engine share: the project's copies, where progress goes and how a run is stopped. */
export type Host = {
  readonly vault: Vault;
  readonly progress: Progress;
  readonly signal?: AbortSignal;
  readonly budgetDeadline?: number;
  readonly budgetSignal?: AbortSignal;
};

export function best(s: Session) {
  return choose(s);
}
// A new keep can rank below an earlier one. Keep the requested trial in
// attempt, but let the summary and compact answer describe the actual winner.
export function verificationReply(s: Session, view: View): View {
  const { attempt, winner } = view;
  if (!winner || attempt?.result?.status !== 'keep' || attempt.id === winner) return view;
  return { ...view, attempts: [select(s, winner), attempt] };
}
export type Deadline = { start: number; timer: AbortController; search: Search; user?: AbortSignal };
export class VerificationTimeout extends Error {
  constructor() {
    super('Time budget exhausted before verification completed.');
  }
}

export function checkVerificationBudget(engine: Host, clock?: Deadline) {
  checkpoint(clock);
  engine.signal?.throwIfAborted();
  if (engine.budgetDeadline !== undefined && performance.now() >= engine.budgetDeadline)
    throw new VerificationTimeout();
}

// A synchronous planner or Git operation can occupy the event loop long
// enough to delay the timer. Check the monotonic clock at phase boundaries.
export function checkpoint(clock?: Deadline) {
  if (!clock) return;
  if (performance.now() - clock.start >= clock.search.budget * 1000) clock.timer.abort();
  clock.timer.signal.throwIfAborted();
}
export function elapsed(clock: Deadline) {
  return Math.round(performance.now() - clock.start) / 1000;
}
export function request(s: Session, state: string) {
  return {
    state,
    base: join(state, 'base'),
    argv: s.execution?.argv ?? s.request.argv,
    jsBuild: s.execution?.build,
    jsCheck: s.execution?.typecheck,
    jsImports: s.execution?.imports,
    jsConfig: s.execution?.config,
    jsLinks: s.modules,
    whole: s.request.whole || !!s.scan.callReplay,
    profileCommand: s.request.profileCommand,
    test: s.execution?.test ?? s.request.test,
    workload: s.request.workload,
    goal: s.objective?.goal ?? s.search?.goal,
    slowdown: (s.objective ?? s.search)?.slowdown,
  };
}
export { inherited } from '../optimizer.js';
export function requestedGoal(current: NonNullable<Session['objective']>, o: Options) {
  const gain = o.gain ?? current.gain;
  const next =
    !o.goal || (o.goal === current.goal && o.slowdown === undefined)
      ? { ...current, ...caps(o) }
      : { ...caps(current), ...objective(o) };
  return gain === undefined ? next : { ...next, gain };
}
/**
 * A line of code without what its texts say: a query, an address or a key belongs to the reader and is not
 * needed to see what the line does. A text that goes on in the next line is left out up to the end.
 */
export function withoutTexts(code: string) {
  let out = '';
  for (let at = 0; at < code.length;) {
    const mark = /^(?:"""|'''|["'`])/.exec(code.slice(at, at + 3))?.[0];
    // An apostrophe inside a word is no text: don't, Rust's lifetimes and digits as in 1'000.
    if (!mark || (mark === "'" && /[A-Za-z0-9_]{3}$|\d$|[<&]$/.test(code.slice(0, at)))) {
      out += code[at++];
      continue;
    }
    let end = at + mark.length;
    while (end < code.length && !code.startsWith(mark, end)) end += code[end] === '\\' ? 2 : 1;
    const text = code.slice(at + mark.length, end);
    const closed = code.startsWith(mark, end);
    out += mark + (text.length > 4 ? '…' : text) + (closed ? mark : '');
    at = closed ? end + mark.length : code.length;
  }
  return out;
}
/** Adds the text of the lines the time goes to. A file that cannot be read leaves the numbers. */
export function quote(base: string, rows: Opportunity[]) {
  const files = new Map<string, string[]>();
  for (const { focus, lines } of rows)
    for (const at of lines ?? []) {
      try {
        if (!files.has(focus.file)) {
          const path = safe(base, focus.file);
          files.set(
            focus.file,
            statSync(path).size > 4_000_000 ? [] : readFileSync(path, 'utf8').split('\n'),
          );
        }
        const text = files.get(focus.file)![at.line - 1]?.trim();
        const code = text && withoutTexts(text);
        if (code) at.code = code.length > 160 ? code.slice(0, 159) + '…' : code;
      } catch {
        files.set(focus.file, []);
      }
    }
}
export function currentAttempt(s: Session) {
  return s.currentAttempt ? s.attempts.find((a) => a.id === s.currentAttempt) : s.attempts.at(-1);
}
export function select(s: Session, id?: string) {
  const a = id ? s.attempts.find((a) => a.id === id) : currentAttempt(s);
  if (!a)
    throw new Error(
      id && s.attempts.length
        ? 'No trial ' + id + ' in this session. It has ' + s.attempts.map((a) => a.id).join(', ') + '.'
        : 'No trial in this session yet. Run fast prepare to get a copy to edit.',
    );
  return a;
}
/** `base` is the private copy the scan measured: the text of a line is read there, never saved. */
export function visibleScan(data: Scan, base?: string, argv?: string[]) {
  const { flame: _, links: _links, importSites: _imports, repeatedInputs: _repeated, ...other } = data;
  const hot = data.hot.slice(0, 12);
  const primary = data.level === 'workload' ? [] : priorities(data).slice(0, 5);
  for (const h of primary) if (!hot.includes(h)) hot.push(h);
  const opportunities = primary.map((h) => opportunity(data, h));
  if (base) quote(base, opportunities);
  for (const row of data.hot.slice(12))
    if (hot.length < 18 && row.rewrites?.length && !hot.includes(row)) hot.push(row);
  const imports = base && importSites(data, base);
  const driver = driverLine(data, argv);
  const repeated = repeatedInputs(data);
  return {
    ...other,
    ...(driver ? { notes: [driver, ...data.notes] } : {}),
    ...(imports ? { importSites: imports } : {}),
    ...(repeated ? { repeatedInputs: repeated } : {}),
    flame: [],
    hot,
    opportunities,
    issues: data.issues.slice(0, 10),
  };
}
