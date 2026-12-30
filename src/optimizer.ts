import { allocationBytes, savesStorage } from './insights.js';
import type {
  Attempt,
  Choice,
  Options,
  Objective,
  Plan,
  Scan,
  Search,
  Session,
  SymbolRef,
} from './model.js';
import { symbolId } from './meta.js';
import { confirmedTiming } from './calibration.js';
import { confirmationRequired, separateMeasurements, validCoverage } from './confirmation.js';
import { architecture } from './architecture.js';
import { consistentReview, passedReview } from './checks/binding.js';
import { tradeoffs } from './tradeoffs.js';
import { nativePlans, plan } from './planner.js';
import { caps, sameCaps, trialLimits } from './limits.js';

// A resumed run inherits the saved request. A new explicit scope or mode
// replaces the saved group and the strategy named for the previous scope.
export function resumeOptions(saved: Options, o: Options, scan?: Scan): Options {
  const out: Options = { ...saved, ...o, agent: o.agent };
  // A file can narrow collection. Replay plans instead need a measured symbol.
  // Resolve only the inherited, unambiguous file selector from a saved scan.
  // Leave explicit requests, whole-file trials and ambiguity to the planner.
  if (o.session && !o.focus && out.focus && scan?.level === 'replay') {
    const matches = scan.hot.filter((h) => h.symbol.file === out.focus);
    if (
      matches.length === 1 &&
      matches[0]?.known &&
      !scan.hot.some((h) => h.symbol.name === out.focus || symbolId(h.symbol) === out.focus)
    )
      out.focus = symbolId(matches[0].symbol);
  }
  if (o.target && !o.mode) out.mode = 'port';
  if (o.mode && !o.target) delete out.target;
  if (o.focus || o.bundle || o.also || o.mode === 'port' || o.target) {
    out.also = o.also;
    out.bundle = o.bundle;
  }
  if (o.focus || o.bundle || o.also || o.mode || o.target) out.strategy = o.strategy;
  return out;
}

export type Experiment = { plan: Plan; choice: Choice; batch?: boolean };
export type Verified = Attempt & {
  result: { status: 'keep'; timing: NonNullable<NonNullable<Attempt['result']>['timing']> };
};

// The worker decides eligibility. Among verified reductions, prefer the
// strongest lower bound for the requested resource, then elapsed time.
function qualifying(s: Session) {
  if (!consistentReview(s)) return [];
  // Delivery selects by id. A duplicated identifier could make selection
  // and application refer to different edits in a damaged session.
  if (new Set(s.attempts.map((a) => a.id)).size !== s.attempts.length) return [];
  const desired = inherited(s);
  const { goal, slowdown } = desired;
  return s.attempts.filter((a): a is Verified => {
    const t = a.result?.timing;
    if ((s.comparison && !s.comparison.includes(a.id)) || a.result?.status !== 'keep' || !t) return false;
    if (!confirmedTiming(t)) return false;
    // Older sessions can predate the observation summary. Never ignore a
    // contradictory one, or incomplete replay on a current worker result.
    const ordered = t.paired !== undefined || t.schedule !== undefined;
    if (ordered && a.verifiedAt !== undefined && !a.result.observed) return false;
    if (
      (a.result.observed !== undefined || (ordered && a.result.level !== undefined)) &&
      !validCoverage(a.result, a)
    )
      return false;
    // A worker verdict was proved for a particular minimum saving. Never
    // reinterpret a win under another threshold, including explicit zero.
    if (
      [desired.gain, s.search?.gain, a.objective?.gain].some(
        (gain) => gain !== undefined && gain !== t.minGain,
      )
    )
      return false;
    if (!passedReview(s.reviewPlan, a)) return false;
    if (a.objective && (a.objective.goal !== goal || a.objective.slowdown !== slowdown)) return false;
    if (!sameCaps(desired, a.objective ?? {})) return false;
    const limits = trialLimits(desired, t);
    if (limits && (limits.status !== 'pass' || t.limits?.status !== 'pass')) return false;
    if (t.goal !== undefined && t.goal !== goal) return false;
    // Older sessions had no goal on the timing. New resource trials must
    // carry both the goal and its elapsed-time constraint.
    if (slowdown !== undefined && (t.goal !== undefined || s.objective))
      return t.goal === goal && t.maxSlowdown === slowdown;
    return true;
  });
}

export function eligible(s: Session) {
  if (!confirmationRequired(s)) return qualifying(s);
  const c = s.confirmation;
  if (c?.status !== 'passed' || s.comparison?.length !== 1 || s.comparison[0] !== c.attempt) return [];
  return qualifying(s).filter((a) => {
    if (!separateMeasurements(c, a)) return false;
    const earlier = { ...a, result: a.previous!.at(-1)!.result };
    return pick(s, qualifying({ ...s, attempts: [earlier] }))?.id === a.id;
  });
}

export function rankedTradeoffs(s: Session, valid?: Verified[]) {
  const axes = s.objectives ?? s.search?.objectives;
  if (!axes) return;
  const out = tradeoffs(valid ?? eligible(s), axes);
  if (axes.length < 2 || axes[0] !== objective(s.objective ?? s.search ?? {}).goal) {
    delete out.preferred;
    delete out.rivals;
  }
  return out;
}

export function choose(s: Session) {
  return pick(s, eligible(s));
}

// Only the coordinator starting an independent measurement may shortlist
// provisional results. All user-facing winners pass through eligible().
export function shortlist(s: Session, attempts: Attempt[]) {
  return pick(s, qualifying({ ...s, attempts, comparison: undefined }));
}

function pick(s: Session, valid: Verified[]) {
  const { goal } = objective(s.objective ?? s.search ?? {});
  const axes = s.objectives ?? s.search?.objectives;
  if (axes) {
    const preferred = rankedTradeoffs(s, valid)?.preferred;
    return preferred ? valid.find((a) => a.id === preferred) : undefined;
  }
  const low = (a: Verified) => a.result.timing.low;
  const memory = (a: Verified) => a.result.timing.memoryRatio ?? Infinity;
  if (goal !== 'speed' && goal !== 'balanced') {
    const benefit = (a: Verified) =>
      a.result.timing.resources?.[goal]?.low ??
      (goal === 'memory' && !a.result.timing.goal ? 1 / memory(a) : 0);
    return valid
      .filter((a) => (!a.result.timing.goal || a.result.timing.goal === goal) && benefit(a) > 0)
      .sort((a, b) => benefit(b) - benefit(a) || low(b) - low(a))[0];
  }
  if (goal === 'balanced') {
    const score = (a: Verified) => low(a) / Math.max(0.01, memory(a));
    return valid.sort((a, b) => score(b) - score(a) || low(b) - low(a))[0];
  }
  const ordered = valid.sort((a, b) => low(b) - low(a));
  const fastest = ordered[0];
  if (!fastest) return;
  if (fastest.choice.kind === 'local') return fastest;
  return ordered.find((a) => a.choice.kind === 'local' && a.result.timing.high >= low(fastest)) ?? fastest;
}

export function objective(o: Options): Objective {
  if (o.goal === 'size' || o.goal === 'cost')
    throw new Error('Use an artifact goal with optimize --artifact PATH.');
  return {
    goal: o.goal ?? 'speed',
    ...(o.gain !== undefined ? { gain: o.gain } : {}),
    ...caps(o),
    ...(o.goal && o.goal !== 'speed' && o.goal !== 'balanced' ? { slowdown: o.slowdown ?? 0.05 } : {}),
  };
}
// Older sessions kept an explicit minimum saving only on the scan request.
export function inherited(s: Session): Objective {
  const current = s.objective ?? objective(s.search ?? s.request ?? {});
  return current.gain === undefined && s.request?.gain !== undefined
    ? { ...current, gain: s.request.gain }
    : current;
}

export function sameObjective(a: Objective | undefined, b: Objective) {
  return a?.goal === b.goal && a.slowdown === b.slowdown && a.gain === b.gain && sameCaps(a, b);
}

export function searchSettings(o: Options): Search {
  return {
    ...objective(o),
    budget: o.budget ?? 300,
    ...(o.objectives ? { objectives: o.objectives } : {}),
    ...(o.autonomous ? { autonomous: true } : {}),
    ...(o.confirm ? { confirm: true } : {}),
    deep: !!(o.deep || o.autonomous),
    limit: o.limit ?? (o.deep || o.autonomous ? 6 : 3),
    available: 0,
    tried: 0,
    elapsed: 0,
    stop: 'running',
  };
}

function signature({ plan: p, choice: c }: Experiment) {
  const key = (name: string, rule?: Choice['rewrite']) => [name, rule?.id, rule?.line];
  return JSON.stringify([
    c.language,
    c.kind,
    c.rewrite ? '' : c.strategy,
    [
      key(symbolId(p.focus), c.rewrite),
      ...(p.additional ?? []).map((h) => key(symbolId(h.focus), h.rewrite)),
    ].sort((a, b) => String(a[0]).localeCompare(String(b[0]))),
  ]);
}

// The first plan respects explicit targets and scopes. Without a fixed scope,
// diversify across measured functions before trying second choices at one site.
export function experiments(scan: Scan, base: string, o: Options, first: Plan): Experiment[] {
  const queue: Experiment[] = [];
  const seen = new Set<string>();
  const add = (p: Plan, choice?: Choice, batch = false) => {
    if (!choice || !choice.available || (o.strategy && choice.strategy !== o.strategy)) return;
    const entry = { plan: p, choice, ...(batch ? { batch: true } : {}) };
    const id = signature(entry);
    if (!seen.has(id)) {
      queue.push(entry);
      seen.add(id);
    }
  };
  const eligible = first.choices.filter((c) => c.available && (!o.strategy || c.strategy === o.strategy));
  const fixed = !!(
    o.focus ||
    o.also ||
    o.bundle ||
    o.target ||
    o.strategy ||
    (o.calls && scan.callReplay) ||
    first.mode === 'port'
  );
  if (fixed || o.agent) {
    const hasRule = eligible.some((choice) => choice.rewrite);
    for (const choice of eligible) {
      // A language port needs an explicit editor unless a built-in port exists.
      if (
        o.agent ||
        choice.rewrite ||
        (!hasRule && (choice.kind === 'port' || choice.strategy === 'algorithm'))
      )
        add(first, choice);
    }
    if (!queue.length) add(first, eligible[0]);
    return queue;
  }
  const candidates: Plan[] = [];
  const { ranked, at } = nativePlans(scan, base, o.goal);
  const unique = new Map<string, Scan['hot'][number] | undefined>();
  for (const h of scan.hot) {
    const id = symbolId(h.symbol);
    unique.set(id, unique.has(id) ? undefined : h);
  }
  // The worker verifies at most eight functions per copy. A budget for
  // several trials can cover more than one such group, never a larger one.
  const wide = o.autonomous && flexible(o, first) && scan.level === 'replay';
  const width = o.deep || wide ? 8 : 3;
  const groups = wide ? searchSettings(o).limit : 1;
  for (const h of ranked) {
    const allocated = o.goal === 'memory' && allocationBytes(scan, h) > 0;
    if (
      !h.rewrites?.length ||
      (scan.level !== 'workload' && !(h.self > 0 || h.calls || h.share > 0 || allocated))
    )
      continue;
    const focus = symbolId(h.symbol);
    if (!unique.get(focus)) continue;
    const p = at(focus);
    if (p.choices.some((c) => c.rewrite)) candidates.push(p);
    if (candidates.length >= width * groups) break;
  }
  // Existing non-JS recipes can also synthesize a change without AST metadata.
  const legacy = !/\.[cm]?[jt]sx?$/i.test(first.focus.file);
  const lean = o.goal === 'memory' ? candidates.filter((p) => savesStorage(p.choices[0]?.rewrite)) : [];
  // A standalone allocation may have no replayable calls. Keep its own
  // trial first and form bundles only from functions with measured calls.
  const preferred = (p: Plan) => p.choices.find((c) => c.rewrite);
  if (scan.level === 'replay') {
    const batches: { plans: Plan[]; runtime: Set<string> }[] = [];
    for (const p of lean.length ? lean : candidates) {
      const h = unique.get(symbolId(p.focus))!;
      if (!(h.self || h.calls)) continue;
      const id = symbolId(h.runtime ?? h.symbol);
      let batch = batches.find((b) => b.plans.length < width && !b.runtime.has(id));
      if (!batch) {
        if (batches.length === groups) continue;
        batch = { plans: [], runtime: new Set<string>() };
        batches.push(batch);
      }
      batch.plans.push(p);
      batch.runtime.add(id);
    }
    if (wide && candidates[0] && batches[0]?.plans[0] !== candidates[0])
      add(candidates[0], preferred(candidates[0]));
    for (const { plans } of batches) {
      const primary = plans[0]!;
      if (!wide && (primary !== candidates[0] || plans.length < 2)) continue;
      const trial =
        plans.length === 1
          ? primary
          : at(
              symbolId(primary.focus),
              plans.slice(1).map((p) => symbolId(p.focus)),
            );
      add(trial, preferred(trial), wide);
    }
  }
  for (const p of candidates) add(p, preferred(p));
  for (const p of candidates) for (const c of p.choices) if (c.rewrite) add(p, c);
  if (legacy && !queue.length) {
    for (const choice of eligible)
      if (choice.kind === 'port' || choice.strategy === 'algorithm') add(first, choice);
  }
  if (!queue.length) add(first, eligible[0]);
  return queue;
}

// An explicit edit request must keep its exact scope, even after a failure.
export function flexible(o: Options, first: Plan) {
  return (
    !o.agent &&
    !o.focus &&
    !o.also &&
    !o.target &&
    !o.bundle &&
    !o.calls &&
    !o.strategy &&
    first.mode !== 'port'
  );
}

// Give untried groups (including the last singleton) their first chance.
// Then try narrower repairs, before the list of individual edits.
export function queueSplits(queue: Experiment[], splits: Experiment[]) {
  const last = queue.findLastIndex((e) => e.batch || e.plan.additional?.length);
  queue.splice(last + 1, 0, ...splits);
}

// For a failed automatic bundle, try two smaller disjoint groups before
// exhausting the budget on one function at a time. Never split a manual edit.
// Every half is reconstructed from the already eligible singleton plans.
export function splitTrial(
  trial: Experiment,
  pending: Experiment[],
  tried: Experiment[],
  missing?: SymbolRef,
): Experiment[] {
  const originalScope = [
    { focus: trial.plan.focus, rewrite: trial.choice.rewrite },
    ...(trial.plan.additional ?? []),
  ];
  if (originalScope.length < 3 || !originalScope.every((m) => m.rewrite) || trial.choice.kind !== 'local')
    return [];
  // One unrecordable symbol need not fragment the remaining group. Test
  // the reduced patch from scratch, without reusing any partial verdict.
  const members = missing
    ? originalScope.filter((m) => symbolId(m.focus) !== symbolId(missing))
    : originalScope;
  const singles: Experiment[] = [];
  for (const m of members) {
    const original = pending.find(
      (t) =>
        t.choice.kind === 'local' &&
        t.choice.available &&
        !t.plan.additional?.length &&
        symbolId(t.plan.focus) === symbolId(m.focus) &&
        t.plan.focus.line === m.focus.line &&
        t.choice.rewrite?.id === m.rewrite!.id &&
        t.choice.rewrite?.line === m.rewrite!.line,
    );
    if (!original) return [];
    singles.push(original);
  }
  const mid = members.length < originalScope.length ? members.length : Math.ceil(members.length / 2);
  const added: Experiment[] = [];
  for (const [start, end] of [
    [0, mid],
    [mid, members.length],
  ] as const) {
    if (end - start < 2) continue;
    const { plan: single, choice } = singles[start]!;
    const half = { plan: { ...single, additional: members.slice(start + 1, end) }, choice };
    if (![...pending, ...tried, ...added].some((e) => signature(e) === signature(half))) added.push(half);
  }
  return added;
}

// Pick a measured, editable boundary for the hand-off. A suggestion provides
// context only. The draft stays limited to the exact selected files.
export function editorExperiment(
  scan: Scan,
  base: string,
  o: Options,
  first: Plan,
): Experiment | undefined {
  const pick = (p: Plan) => {
    const choices = p.choices.filter((c) => c.available && (!o.strategy || c.strategy === o.strategy));
    const choice =
      choices.find((c) => c.kind === 'local' && !c.rewrite) ??
      choices.find((c) => c.kind === 'local') ??
      choices[0];
    if (choice) return { plan: p, choice };
  };
  if (flexible(o, first) && scan.level === 'replay' && !scan.callReplay) {
    for (const hint of architecture(scan)?.opportunities ?? []) {
      if (hint.basis !== 'sampled') continue;
      try {
        const entry = pick(plan(scan, base, { mode: 'native', focus: symbolId(hint.focus), goal: o.goal }));
        if (entry) return entry;
      } catch {
        // Non-unique symbols cannot define a safe editing scope.
      }
    }
  }
  return pick(first);
}

// A broad bundle may fail because one function cannot be recorded, or because
// one edit changes behavior. Re-test a subset of proven edits on a fresh copy.
export function recombine(attempts: Attempt[], tried: Experiment[]): Experiment | undefined {
  const winners = attempts
    .filter(
      (a) =>
        a.implementation === 'builtin' &&
        !a.additional?.length &&
        a.choice.rewrite &&
        a.result?.status === 'keep' &&
        passedReview(a.reviewPlan, a) &&
        a.result.timing,
    )
    .sort((a, b) => {
      const score = (item: Attempt) => {
        const t = item.result!.timing!;
        return t.goal && t.goal !== 'speed' && t.goal !== 'balanced'
          ? (t.resources?.[t.goal]?.low ?? 0)
          : t.low;
      };
      return score(b) - score(a);
    });
  const byFocus = new Map<string, Attempt>();
  const runtimes = new Set<string>();
  for (const item of winners) {
    const key = symbolId(item.focus);
    const runtime = symbolId(item.runtime ?? item.focus);
    if (byFocus.has(key) || runtimes.has(runtime)) continue;
    byFocus.set(key, item);
    runtimes.add(runtime);
  }
  const [lead, ...rest] = [...byFocus.values()].slice(0, 8);
  if (!lead || !rest.length) return;
  const parent = tried.find(
    (t) => symbolId(t.plan.focus) === symbolId(lead.focus) && !t.plan.additional?.length,
  );
  if (!parent) return;
  const combined: Experiment = {
    choice: lead.choice,
    plan: {
      ...parent.plan,
      additional: rest.map((a) => ({ focus: a.focus, runtime: a.runtime, rewrite: a.choice.rewrite })),
    },
  };
  if (!tried.some((t) => signature(t) === signature(combined))) return combined;
}
