import { cacheable } from './insights.js';
import { protectedSource } from './languages.js';
import type { Facts, Hot, Scan, SymbolRef } from './model.js';
import { symbolId } from './meta.js';

export type ArchitectureEdge = {
  caller: SymbolRef;
  callee: SymbolRef;
  /** Inclusive samples for this pair across all its sites. Never sum adjacent edges. */
  seconds?: number;
  /** Static sites in the profiled module, which may be emitted JavaScript. */
  sites: { file: string; line: number; loopDepth: number; awaited: boolean }[];
};
export type ArchitectureOpportunity = {
  kind: 'loop-io' | 'repeated-inputs' | 'allocation-boundary' | 'shared-helper' | 'hot-chain';
  title: string;
  focus: SymbolRef;
  related: SymbolRef[];
  basis: 'sampled' | 'resolved';
  edges: ArchitectureEdge[];
  evidence: string;
  experiment: string;
  caution: string;
  validation: string;
};
export type Architecture = { opportunities: ArchitectureOpportunity[]; notes: string[] };

type Vertex = {
  h: Hot;
  live: SymbolRef;
  facts?: Facts;
  incoming: Edge[];
  outgoing: Map<Vertex, Edge>;
};
type Edge = { from: Vertex; to: Vertex; data: ArchitectureEdge };

const positive = (n: number) => Number.isFinite(n) && n > 0;
const count = (n: number) => Number.isSafeInteger(n) && n > 0;
const label = (n: number) => n.toLocaleString('en-US');
const duration = (s: number) => (s < 0.001 ? 'under 1 ms' : label(Math.round(1000 * s)) + ' ms');
const share = ({ h }: Vertex) =>
  h.sampled !== false &&
  positive(h.self) &&
  positive(h.total) &&
  h.total >= h.self &&
  h.share > 0 &&
  h.share <= 1
    ? h.share
    : 0;
const bytes = (v: Vertex) => {
  const n = v.facts?.allocation?.bytes ?? 0;
  return count(n) ? n : 0;
};
const loops = (e: Edge) => e.data.sites.some((s) => s.loopDepth > 0);

function valid({ file, name, line }: SymbolRef) {
  return (
    file &&
    name &&
    count(line) &&
    !/^[<(]/.test(name) &&
    !/^(?:[\\/]|[a-z]:)|(?:^|[\\/])\.\.(?:[\\/]|$)/i.test(file) &&
    // An ID is split at its first `::`. A name can hold more of them, as `Cart::total` in Rust.
    !file.includes('::') &&
    !/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(file + name)
  );
}

// The worker keeps only the strongest neighbors in each direction. Merge both
// views by runtime ID, without adding the same samples twice. The source ID
// must independently resolve to exactly one legal edit target.
function graph(scan: Scan) {
  const sources = new Map<string, number>();
  const runtime = new Map<string, number>();
  for (const h of scan.hot) {
    const id = symbolId(h.symbol),
      live = symbolId(h.runtime ?? h.symbol);
    sources.set(id, (sources.get(id) ?? 0) + 1);
    runtime.set(live, (runtime.get(live) ?? 0) + 1);
  }
  const nodes = new Map<string, Vertex>();
  for (const h of scan.hot) {
    const live = h.runtime ?? h.symbol,
      key = symbolId(live);
    if (
      !h.known ||
      !valid(h.symbol) ||
      !valid(live) ||
      protectedSource(h.symbol.file.replaceAll('\\', '/')) ||
      sources.get(symbolId(h.symbol)) !== 1 ||
      runtime.get(key) !== 1
    )
      continue;
    nodes.set(key, { h, live, facts: scan.links?.[key], incoming: [], outgoing: new Map() });
  }
  function connect(from: Vertex, to: Vertex) {
    let e = from.outgoing.get(to);
    if (!e) {
      e = { from, to, data: { caller: from.h.symbol, callee: to.h.symbol, sites: [] } };
      from.outgoing.set(to, e);
      to.incoming.push(e);
    }
    return e.data;
  }
  for (const v of nodes.values()) {
    const f = v.facts;
    if (!f) continue;
    for (const side of ['callers', 'callees'] as const) {
      for (const { symbol, seconds } of f[side] ?? []) {
        const other = nodes.get(symbolId(symbol));
        if (
          !other ||
          other === v ||
          other.live.line !== symbol.line ||
          v.h.sampled === false ||
          other.h.sampled === false ||
          !positive(seconds) ||
          !positive(v.h.total) ||
          !positive(other.h.total) ||
          seconds > Math.min(v.h.total, other.h.total) * 1.000001
        )
          continue;
        const edge = side === 'callers' ? connect(other, v) : connect(v, other);
        edge.seconds = Math.max(edge.seconds ?? 0, seconds);
      }
    }
    // A cold caller's source text alone is insufficient even if its callee was busy.
    if (!(v.h.sampled !== false && positive(v.h.total)) && !count(v.h.calls ?? 0) && !bytes(v)) continue;
    for (const site of f.sites ?? []) {
      const other = site.target && nodes.get(site.target);
      if (!other || other === v || !count(site.line)) continue;
      connect(v, other).sites.push({
        file: v.live.file,
        line: site.line,
        loopDepth: site.loopDepth,
        awaited: !!site.awaited,
      });
    }
  }
  return nodes.values();
}

type Advice = Pick<
  ArchitectureOpportunity,
  'kind' | 'title' | 'evidence' | 'experiment' | 'caution' | 'validation'
>;
type Suggest = (focus: Vertex, path: Edge[], weight: number, advice: Advice) => void;

function loopIo(first: Edge, suggest: Suggest, next?: Edge) {
  const helper = (next ?? first).to;
  const io = helper.facts?.io?.find(
    (op) =>
      ['sql', 'http', 'file-read'].includes(op.kind) &&
      count(op.count) &&
      op.count >= 3 &&
      positive(op.seconds),
  );
  if (io) {
    suggest(first.from, next ? [first, next] : [first], io.seconds, {
      kind: 'loop-io',
      title: 'Trace I/O behind a loop',
      evidence:
        (next
          ? 'The source links a loop to the I/O helper through an intermediate function.'
          : 'The source places a call to this helper inside a loop.') +
        ' One ' +
        io.kind +
        ' group in the helper recorded ' +
        label(io.count) +
        ' operations totaling ' +
        duration(io.seconds) +
        ' across all callers.',
      experiment:
        'Trace the complete path and keys for one outer operation. If these are independent reads from this loop, try bounded batches and restore the original result order.',
      caution:
        'Confirm read-only behavior, freshness, permissions and transaction boundaries. Preserve writes, retries and failure order.',
      validation:
        'Compare request counts and elapsed time. Check duplicate keys, missing results and partial failures.',
    });
  }
}

function boundary(scan: Scan, e: Edge, suggest: Suggest) {
  const { from, to, data } = e;
  const loop = loops(e);
  if (loop) {
    loopIo(e, suggest);
    // Follow at most one intermediary. Require resolved sites on both sides.
    // An inner loop gets its own, more specific suggestion.
    for (const next of to.outgoing.values()) {
      if (
        next.data.sites.length &&
        !loops(next) &&
        next.to !== from &&
        !next.to.outgoing.has(from) &&
        !next.to.outgoing.has(to)
      )
        loopIo(e, suggest, next);
    }
  }

  const allocated = bytes(to),
    upstream = bytes(from);
  if (allocated >= 1_048_576 && (loop || upstream >= 1_048_576)) {
    suggest(from, [e], allocated, {
      kind: 'allocation-boundary',
      title: 'Check the lifetime of intermediate data',
      evidence:
        'The helper accounts for ' +
        label(allocated) +
        ' allocated bytes across the run.' +
        (upstream ? ' The caller accounts for ' + label(upstream) + ' bytes.' : '') +
        (loop ? ' A source loop calls this helper.' : ''),
      experiment:
        'Trace what the caller retains from each result. If it only consumes a summary, test incremental consumption and release each temporary before the next item.',
      caution:
        'Allocation totals cannot establish peak memory or ownership. Preserve aliasing, escaping references and evaluation order.',
      validation:
        'Compare peak memory, allocation volume and output on empty and large inputs. Check elapsed time.',
    });
  }

  const { calls, distinct } = to.h;
  if (
    scan.quick ||
    !to.facts ||
    to.facts.async ||
    to.facts.generator ||
    to.facts.io?.length ||
    (!loop && new Set(data.sites.map((s) => s.line)).size < 2) ||
    !calls ||
    !distinct ||
    !count(calls) ||
    !count(distinct) ||
    calls < 12 ||
    calls < distinct * 3 ||
    share(to) < 0.01
  )
    return;
  const reuse = to.facts.effects?.length === 0 && cacheable(scan, to.h);
  suggest(from, [e], share(to), {
    kind: 'repeated-inputs',
    title: 'Check repeated work across a call boundary',
    evidence:
      (loop ? 'A source loop calls the helper.' : 'Several source locations call the helper.') +
      ' Across all callers it recorded ' +
      label(calls) +
      ' calls with approximately ' +
      label(distinct) +
      ' distinct argument sets and ' +
      (share(to) * 100).toFixed(1) +
      '% self time.',
    experiment: reuse
      ? 'Trace argument sets within one caller invocation. If results are interchangeable, compute each distinct value once there and restore duplicates in order.'
      : 'Measure argument preparation separately. Move only proven invariant, side-effect-free setup outside the repeated calls. Keep every helper invocation.',
    caution: reuse
      ? 'Check equality, mutable inputs, receiver state and result identity. Bound the lifetime and size of any local table.'
      : 'State or incomplete evidence makes result reuse unsafe to assume. Preserve reads, writes and their order.',
    validation:
      'Check mixed inputs, duplicate results and exceptions. Compare operation counts, elapsed time and peak memory.',
  });
}

const strongest = (a: Edge, b: Edge) =>
  (b.data.seconds ?? 0) - (a.data.seconds ?? 0) ||
  symbolId(a.from.h.symbol).localeCompare(symbolId(b.from.h.symbol));

function connections(v: Vertex, suggest: Suggest) {
  const incoming = v.incoming.filter((e) => e.data.seconds && !v.outgoing.has(e.from)).sort(strongest);
  const [first, second] = incoming;
  if (!first) return;
  if (second && share(v) >= 0.02 && second.data.seconds! >= 0.05 * v.h.total) {
    suggest(v, [first, second], share(v), {
      kind: 'shared-helper',
      title: 'Optimize a shared helper for both callers',
      evidence:
        'Two callers have sampled edges of ' +
        duration(first.data.seconds!) +
        ' and ' +
        duration(second.data.seconds!) +
        ' to this helper. Its own code accounts for ' +
        (share(v) * 100).toFixed(1) +
        '% of profile time.',
      experiment:
        'Compare argument shapes from both callers. If each pays the same setup cost, test a common fast path inside the helper with a fallback for other inputs.',
      caution:
        'The callers can have different contracts. Do not share mutable results or state between them.',
      validation:
        'Exercise each caller separately and together. Compare output, error behavior and elapsed time for both input distributions.',
    });
  }

  // Two independently sampled pairs need not be the same stack. Require a
  // substantial edge on each side and a measured cost in the final helper.
  for (const last of v.outgoing.values()) {
    const leaf = last.to;
    if (
      !last.data.seconds ||
      leaf.facts?.io?.length ||
      leaf.outgoing.has(v) ||
      leaf.outgoing.has(first.from) ||
      share(leaf) < 0.02 ||
      (!loops(first) && share(v) < 0.02) ||
      Math.min(first.data.seconds!, last.data.seconds) < (0.02 * leaf.h.self) / share(leaf)
    )
      continue;
    suggest(first.from, [first, last], Math.min(first.data.seconds!, last.data.seconds), {
      kind: 'hot-chain',
      title: 'Trace work through three functions',
      evidence:
        'Adjacent call pairs account for ' +
        duration(first.data.seconds!) +
        ' and ' +
        duration(last.data.seconds) +
        ' of inclusive samples. The last helper has ' +
        (share(leaf) * 100).toFixed(1) +
        '% self time.',
      experiment: loops(first)
        ? 'Trace one loop iteration through both helpers. If the last stage repeatedly derives the same item metadata, test computing it once per item at the outer level.'
        : 'Trace one input through both calls. If the last helper discards items after an expensive transformation, try checking eligibility before transforming them.',
      caution:
        'The two edges may come from different invocations. Confirm the full path and preserve observable work, including errors on discarded items.',
      validation:
        'Compare work per input and full workload timing. Check empty, duplicate, rejected and boundary inputs in order.',
    });
  }
}

const order = ['loop-io', 'repeated-inputs', 'allocation-boundary', 'shared-helper', 'hot-chain'];

function ranked(scan: Scan): ArchitectureOpportunity[] {
  if (!scan.links || scan.level === 'workload' || Object.values(scan.stdoutChecks ?? {}).includes(false))
    return [];
  const candidates: { row: ArchitectureOpportunity; weight: number }[] = [];
  const suggest: Suggest = (focus, path, weight, advice) => {
    const edges = path.map((e) => e.data);
    const related = new Set(edges.flatMap((e) => [e.caller, e.callee]));
    related.delete(focus.h.symbol);
    const basis = edges.every((e) => e.seconds) ? 'sampled' : 'resolved';
    candidates.push({
      row: { ...advice, focus: focus.h.symbol, related: [...related], edges, basis },
      weight,
    });
  };
  for (const v of graph(scan)) {
    for (const e of v.outgoing.values()) boundary(scan, e, suggest);
    connections(v, suggest);
  }
  // Compare measurements only within their own category and evidence class.
  candidates.sort(
    ({ row: a, weight: x }, { row: b, weight: y }) =>
      Number(b.basis === 'sampled') - Number(a.basis === 'sampled') ||
      order.indexOf(a.kind) - order.indexOf(b.kind) ||
      y - x ||
      a.edges.length - b.edges.length ||
      symbolId(a.focus).localeCompare(symbolId(b.focus)) ||
      a.related.map(symbolId).join().localeCompare(b.related.map(symbolId).join()),
  );
  return candidates.map(({ row }) => row);
}

export function architecture(scan: Scan): Architecture | undefined {
  const opportunities: ArchitectureOpportunity[] = [];
  for (const row of ranked(scan)) {
    if (opportunities.some((o) => o.kind === row.kind && symbolId(o.focus) === symbolId(row.focus)))
      continue;
    opportunities.push(row);
    if (opportunities.length === 5) break;
  }
  if (!opportunities.length) return;
  const notes = [
    'These experiments need verification. Inclusive samples can overlap and cannot predict savings.',
    'Resolved sites describe source structure. A sampled edge confirms a caller pair, without identifying which site ran.',
  ];
  if (scan.quick) notes.push('Quick scans have partial dependency coverage.');
  if (scan.hot.some((h) => h.runtime))
    notes.push('Site lines refer to the runtime module. Edit the mapped source.');
  return { opportunities, notes };
}

export function architectureSummary(
  structure?: Architecture,
  suitable: (focus: SymbolRef) => boolean = () => true,
) {
  if (!structure) return;
  const opportunities = structure.opportunities.filter(({ focus }) => suitable(focus)).slice(0, 2);
  if (!opportunities.length) return;
  return {
    opportunities: opportunities.map(({ edges, ...row }) => ({
      ...row,
      edges: edges.slice(0, 2).map((edge) => ({ ...edge, sites: edge.sites.slice(0, 2) })),
    })),
    notes: structure.notes.slice(0, 2),
  };
}

export function architectureBrief(scan: Scan, focus: SymbolRef): string[] {
  const same = (s: SymbolRef) => symbolId(s) === symbolId(focus) && s.line === focus.line;
  const rows = ranked(scan);
  const row = rows.find((r) => same(r.focus)) ?? rows.find((r) => r.related.some(same));
  if (!row) return [];
  const anchor = (s: SymbolRef) => JSON.stringify(symbolId(s)) + ' line ' + s.line;
  const paths = row.edges
    .map((e) => {
      const lines = [...new Set(e.sites.filter((s) => s.file === e.caller.file).map((s) => s.line))];
      const sites = lines.length ? ' (static sites at ' + lines.join(', ') + ')' : '';
      return anchor(e.caller) + sites + ' → ' + anchor(e.callee);
    })
    .join(' · ');
  const basis =
    row.basis === 'sampled'
      ? 'Sampled call pairs'
      : row.edges.some((e) => e.seconds)
        ? 'Partially sampled path, full execution unconfirmed'
        : 'Source calls only, execution unconfirmed';
  return [
    'Architecture · ' + basis + ' · ' + paths,
    row.evidence,
    'Keep unselected functions read-only. Skip this experiment if it needs a wider edit. ' + row.experiment,
    row.caution,
    row.validation,
  ];
}
