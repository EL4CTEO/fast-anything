import type { Attempt, Options, Session } from '../model.js';
import { evidenceDigest, freshOrder } from '../confirmation.js';
import { shortlist } from '../optimizer.js';
import { best, checkVerificationBudget, type Host, type Deadline } from './state.js';
import { verify } from './verification.js';

// Select once. There is no loop over runners-up if the fresh comparison
// fails. Only after both results are checked do we expose the winner.
export async function confirmSelection(
  engine: Host,
  s: Session,
  attempts: Attempt[],
  o: Options,
  clock?: Deadline,
) {
  const c = s.confirmation;
  if (!c || c.status !== 'pending') return;
  const chosen = shortlist(s, attempts);
  if (!chosen) {
    c.status = 'no-winner';
    return;
  }
  const a: Attempt = chosen;
  c.attempt = a.id;
  c.patch = a.patch;
  s.currentAttempt = a.id;
  if (!a.patch || !freshOrder(a.result?.timing)) {
    c.status = 'inconclusive';
    c.reason = 'Confirmation needs a sealed patch and a fresh random order. Check for a fixed proof.seed.';
    return;
  }
  // Persist the choice while application is still blocked. Failure or
  // interruption leaves neither the provisional winner nor a substitute.
  engine.vault.save(s);
  checkVerificationBudget(engine, clock);
  engine.progress('Confirming ' + a.id + ' on fresh copies · ' + c.runs + ' runs per side');
  await verify(engine, s, a, { ...o, runs: c.runs }, clock, c.patch);
  checkVerificationBudget(engine, clock);
  if (a.result?.status !== 'keep') {
    c.status = a.result?.status === 'rejected' ? 'rejected' : 'inconclusive';
    c.reason = a.result?.reason ?? 'No verdict from the confirmation run.';
    return;
  }
  // Check a provisional in-memory view first. No on-disk success is
  // visible before all eligibility and evidence checks have passed.
  const final = { ...c, status: 'passed' as const, evidence: evidenceDigest(a) };
  const comparison = [a.id];
  if (best({ ...s, confirmation: final, comparison })?.id !== a.id) {
    c.status = 'inconclusive';
    c.reason =
      'The two comparisons must verify the same patch, checks and replay coverage in separate random orders.';
    return;
  }
  checkVerificationBudget(engine, clock);
  s.confirmation = final;
  s.comparison = comparison;
}
