import { existsSync } from 'node:fs';
import { basename, join } from 'node:path';
import type { View, Session } from './model.js';
import { replayWarning, subject, timingWarning, trialName, version } from './meta.js';
import { choose, rankedTradeoffs } from './optimizer.js';
import { explainTradeoffs } from './decision.js';
import { atomic, read, nonce } from './system.js';
import type { Vault } from './workspace.js';
import { page } from './studio/page.js';
import { resourcePlots, trialPlots, validStoredPlots, type Plot } from './studio/plots.js';
import { labels, measuredRows, quantity, type Metric } from './measurements.js';
import { money } from './size/cost.js';
import { limitText, limitTitle } from './limits.js';
import { recheckLabel } from './calibration.js';
import { confirmationRequired } from './confirmation.js';

type Activity = {
  id: string;
  date: string;
  kind: 'guard' | 'investigate' | 'service' | 'resources' | 'leaks' | 'size';
  series?: number[][];
  plots?: Plot[];
  processCounter?: 'private' | 'rss';
  note?: string;
  title: string;
  state: string;
  rows: { label: string; value: string; detail: string }[];
};
const ms = (n: number) => n.toFixed(2) + ' ms';
const delta = (n: number) => (n > 0 ? '+' : '') + (n * 100).toFixed(1) + '%';

// Store only bounded summaries for standalone checks. Request bodies, CLI
// arguments, HTTP headers, raw Git subjects and environment stay out of Studio.
export function record(v: Vault, view: View) {
  const { service: s, regression: r, resources: u, leaks: l, size: a } = view;
  if (!s && !r && !u && !l && !a) return;
  const id = 'run-' + nonce(),
    date = new Date().toISOString();
  const item: Activity = a
    ? {
        id,
        date,
        kind: 'size',
        state: a.budget && !a.budget.passed ? 'over budget' : a.changed ? 'verified' : 'unchanged',
        title: a.delivery ? 'Delivery · ' + a.delivery : 'Lossless packaging',
        note: a.transferBaseline
          ? 'Compares to on-demand gzip level 9. Storage includes the originals and extra Brotli files.'
          : a.delivery
            ? 'Assumes negotiated transfer from an uncompressed baseline. Both versions occupy storage.'
            : 'Only verified copies are staged. Original files stay in place.',
        rows: [
          {
            label: a.delivery ? 'Transferred' : 'Logical size',
            value:
              quantity(a.transferBaseline?.bytes ?? a.bytes, 'bytes') + ' → ' + quantity(a.after, 'bytes'),
            detail: a.changed + ' smaller copies across ' + a.files + ' files',
          },
          {
            label: 'Storage',
            value: quantity(a.storedAfter, 'bytes'),
            detail: a.delivery ? 'including the originals' : 'if deployed after review',
          },
          ...(a.cost
            ? [
                {
                  label: 'Estimated cost',
                  value:
                    money(a.cost.before.total, a.cost.currency) +
                    ' → ' +
                    money(a.cost.after.total, a.cost.currency),
                  detail: a.cost.firstSavingDownload
                    ? 'Net savings start at ' + a.cost.firstSavingDownload + ' full downloads'
                    : 'Only supplied rates per decimal GB',
                },
              ]
            : []),
        ],
      }
    : u
      ? {
          id,
          date,
          kind: 'resources',
          plots: resourcePlots(u),
          state: u.limits ? (u.limits.status === 'exceeded' ? 'rejected' : u.limits.status) : 'measured',
          title: 'Resource use · ' + u.runs + ' runs',
          note:
            'Observed outputs matched. ' +
            (u.scope.io ?? '') +
            ' ' +
            (u.directGpu
              ? 'Graphics diagnostics cover only the direct process. Child processes are excluded. No total GPU savings can be verified.'
              : u.metrics.gpu || u.metrics.vram
                ? 'Graphics readings cover the directly launched process.'
                : 'No process graphics reading was available.'),
          rows: [
            ...(u.limits?.checks ?? []).map((c) => ({
              label: limitTitle(c) + ' limit',
              value: c.status,
              detail: limitText(c),
            })),
            {
              label: 'Elapsed time',
              value: quantity(u.seconds, 'seconds'),
              detail: 'median of ' + u.runs + ' runs',
            },
            ...(['gpu', 'vram'] as const).flatMap((key) => {
              const m = u.directGpu?.[key];
              return m
                ? [
                    {
                      label: labels[key] + ' · direct only',
                      value: quantity(m.median, m.unit),
                      detail: 'Diagnostic only · child processes excluded',
                    },
                  ]
                : [];
            }),
            ...(Object.keys(labels) as Metric[]).flatMap((key) => {
              const m = u.metrics[key];
              return m
                ? [
                    {
                      label: labels[key],
                      value: quantity(m.median, m.unit),
                      detail:
                        'Range ' +
                        quantity(Math.min(...m.samples), m.unit) +
                        ' – ' +
                        quantity(Math.max(...m.samples), m.unit),
                    },
                  ]
                : [];
            }),
          ],
        }
      : l
        ? {
            id,
            date,
            kind: 'leaks',
            state: l.status,
            title:
              l.runtime === 'resident'
                ? 'Server process memory'
                : l.runtime === 'node'
                  ? 'Node.js retained memory'
                  : 'Python retained memory',
            processCounter: l.counter,
            series: l.passes.map((pass) => pass.checkpoints.map((point) => point.bytes)),
            note: l.reason,
            rows: [
              {
                label: l.mode === 'service' ? 'Requests per batch' : 'Calls per batch',
                value: String(l.callsPerBatch),
                detail: '10 measured batches per run',
              },
              ...(l.counter
                ? [
                    {
                      label: 'Measured process',
                      value: l.counter === 'private' ? 'Private bytes' : 'Resident size',
                      detail: 'Direct server process only. Caches and allocator retention can contribute.',
                    },
                  ]
                : []),
              ...l.passes.map((p, i) => ({
                label: 'Run ' + (i + 1),
                value:
                  quantity(p.checkpoints[0]!.bytes, 'bytes') +
                  ' → ' +
                  quantity(p.checkpoints.at(-1)!.bytes, 'bytes'),
                detail: p.status,
              })),
              ...(l.status === 'growth'
                ? [
                    {
                      label: 'Estimated growth',
                      value: quantity(l.bytesPerCall, 'bytes'),
                      detail: l.mode === 'service' ? 'per request' : 'per call',
                    },
                  ]
                : []),
              ...l.sites.map((s) => ({
                label: s.file.slice(0, 200) + ':' + s.line,
                value: quantity(s.bytes, 'bytes'),
                detail: 'allocation site seen in both runs',
              })),
            ],
          }
        : s
          ? {
              id,
              date,
              kind: 'service',
              title: 'Local HTTP workload',
              state: 'measured',
              rows: [
                {
                  label: 'Requests',
                  value: String(s.requests),
                  detail: s.requestsPerSecond.toFixed(1) + ' req/s',
                },
                { label: 'Median', value: ms(s.medianMs), detail: 'p95 ' + ms(s.p95Ms) },
                { label: 'Startup', value: ms(s.startupMs), detail: s.concurrency + ' concurrent' },
                ...s.routes.slice(0, 40).map((t) => ({
                  label: t.method + ' ' + t.name.slice(0, 80),
                  value: ms(t.medianMs),
                  detail: 'p95 ' + ms(t.p95Ms) + ' · HTTP ' + t.status,
                })),
              ],
            }
          : {
              id,
              date,
              kind: view.action === 'guard' ? 'guard' : 'investigate',
              title: r!.baseline.slice(0, 10) + ' → ' + r!.candidate.slice(0, 10),
              state: r!.status,
              rows: [
                {
                  label: 'Allowed slowdown',
                  value: delta(r!.slowdown),
                  detail: 'vs ' + r!.baseline.slice(0, 12),
                },
                ...(r!.goal
                  ? [
                      {
                        label: labels[r!.goal] + ' growth limit',
                        value: delta(r!.growth ?? 0.05),
                        detail: r!.metric
                          ? 'Investigating ' + (r!.metric === 'speed' ? 'elapsed time' : labels[r!.metric])
                          : 'Checked alongside elapsed time',
                      },
                    ]
                  : []),
                ...(r!.culprit
                  ? [
                      {
                        label: 'Likely first regression',
                        value: r!.culprit.slice(0, 12),
                        detail: 'first-parent history',
                      },
                    ]
                  : []),
                ...r!.comparisons.flatMap((t) => [
                  {
                    label: t.candidate.slice(0, 12) + (r!.goal ? ' · Time' : ''),
                    value: t.change === undefined ? '—' : delta(t.change),
                    detail:
                      (t.elapsedStatus ?? t.status) +
                      (t.low !== undefined && t.high !== undefined
                        ? ' · 95% ' + delta(t.low) + ' to ' + delta(t.high)
                        : ''),
                  },
                  ...(t.resource
                    ? [
                        {
                          label: t.candidate.slice(0, 12) + ' · ' + labels[t.resource.goal],
                          value: t.resource.change === undefined ? '—' : delta(t.resource.change),
                          detail:
                            t.resource.status +
                            ' · ' +
                            (t.resource.before === undefined || t.resource.after === undefined
                              ? t.resource.reason
                              : quantity(t.resource.before, t.resource.unit) +
                                ' → ' +
                                quantity(t.resource.after, t.resource.unit)) +
                            (t.resource.low !== undefined && t.resource.high !== undefined
                              ? ' · 95% ' + delta(t.resource.low) + ' to ' + delta(t.resource.high)
                              : ''),
                        },
                      ]
                    : []),
                ]),
              ],
            };
  const path = join(v.home, 'recent-checks.json');
  const previous = checks(v);
  atomic(path, JSON.stringify([item, ...previous].slice(0, 40)));
}
function checks(v: Vault) {
  try {
    const list = read<Activity[]>(join(v.home, 'recent-checks.json'));
    return Array.isArray(list)
      ? list
          .filter(
            (x) =>
              x &&
              ['guard', 'investigate', 'service', 'resources', 'leaks', 'size'].includes(x.kind) &&
              typeof x.title === 'string' &&
              typeof x.date === 'string' &&
              Array.isArray(x.rows) &&
              (x.plots === undefined || validStoredPlots(x.plots)) &&
              (x.series === undefined ||
                (Array.isArray(x.series) &&
                  x.series.length === 2 &&
                  x.series.every(
                    (p) =>
                      Array.isArray(p) &&
                      p.length === 11 &&
                      p.every((n) => Number.isSafeInteger(n) && n >= 0),
                  ))),
          )
          .slice(0, 40)
      : [];
  } catch {
    return [];
  }
}

function hasReport(s: Session, dir: string, winner?: string) {
  if (s.delivery || !existsSync(join(dir, 'report.html'))) return false;
  if (!confirmationRequired(s)) return true;
  // A recheck can change the decision without rewriting an older report.
  if (!s.confirmation || s.confirmation.status === 'pending') return false;
  try {
    const saved = read<Partial<Session> & { session?: string; winner?: string }>(join(dir, 'report.json'));
    return (
      saved.session === s.id &&
      saved.winner === winner &&
      saved.currentAttempt === s.currentAttempt &&
      JSON.stringify(saved.confirmation) === JSON.stringify(s.confirmation) &&
      saved.attempts?.find((a) => a.id === s.currentAttempt)?.verifiedAt ===
        s.attempts.find((a) => a.id === s.currentAttempt)?.verifiedAt
    );
  } catch {
    return false;
  }
}
function summary(s: Session, dir: string) {
  const win = s.delivery ? undefined : choose(s);
  const a = s.currentAttempt ? s.attempts.find((t) => t.id === s.currentAttempt) : s.attempts.at(-1);
  const comparison = rankedTradeoffs(s);
  const decision = comparison && explainTradeoffs(comparison, s.attempts, s.search);
  const scan = s.scan;
  // Session totals are independent of both the latest search and the
  // bounded history below. A prepared copy has no verification result.
  const resultCount = s.attempts.reduce((n, t) => n + Number(!!t.result), 0);
  const recent = s.attempts.slice(-80);
  for (const item of [win, a]) if (item && !recent.includes(item)) recent.push(item);
  const title = s.request.scenario
    ? basename(s.request.scenario)
    : (s.execution?.script ??
      s.request.workload ??
      (scan.workload && scan.workload !== 'adhoc' ? scan.workload : undefined) ??
      scan.hot.find((h) => h.known)?.symbol.file ??
      'Command');
  return {
    id: s.id,
    date: s.created,
    kind: 'optimization',
    title: title.slice(0, 100),
    report: hasReport(s, dir, win?.id),
    level: scan.level,
    state: s.delivery
      ? 'interrupted'
      : s.applied
        ? 'applied'
        : s.undone
          ? 'undone'
          : win
            ? 'verified'
            : a?.result?.status === 'keep'
              ? 'inconclusive'
              : (a?.result?.status ?? (a ? 'prepared' : 'measured')),
    files: scan.files,
    seconds: scan.seconds,
    index: scan.index,
    phases: scan.phases,
    resultCount,
    draftCount: s.attempts.length - resultCount,
    // Do not embed plan paths, input names or raw command text in Studio.
    search: s.search && {
      goal: s.search.goal,
      elapsed: s.search.elapsed,
      budget: s.search.budget,
      stop: s.search.stop,
      tried: Number.isSafeInteger(s.search.tried) && s.search.tried >= 0 ? s.search.tried : undefined,
    },
    currentAttempt: a?.id,
    decision: decision?.headline,
    winner: win?.id,
    hot: scan.hot
      .filter((h) => h.known && h.self > 0)
      .sort((a, b) => b.self - a.self)
      .slice(0, 10)
      .map((h) => ({
        label: h.symbol.name,
        file: h.symbol.file,
        line: h.symbol.line,
        share: h.share,
        seconds: h.self,
      })),
    trials: recent.map((t) => {
      const r = t.result,
        time = r?.timing;
      return {
        id: t.id,
        label: trialName(t),
        focus: subject(t.focus),
        state: r?.status ?? 'prepared',
        passing: r?.testCounts ? { before: r.testCounts.before, after: r.testCounts.after } : undefined,
        suite: r?.suite
          ? {
              status: r.suite.status,
              passed: r.suite.results.filter((step) => step.status === 'pass').length,
              total: r.suite.results.length,
            }
          : undefined,
        status: r?.status === 'keep' ? 'passed' : (r?.status ?? 'prepared'),
        replay: r?.replay ? r.replay.recorded + r.replay.generated + (r.replay.provided ?? 0) : undefined,
        commandReplay: r?.replay?.adapter === 'command',
        sensitivity:
          [
            replayWarning(r) ??
              (r?.replay?.mutants
                ? r.replay.caught + '/' + r.replay.mutants + ' planted errors caught'
                : undefined),
            timingWarning(r),
          ]
            .filter(Boolean)
            .join(' ') || undefined,
        timing: time
          ? {
              before: time.before,
              after: time.after,
              ratio: time.speedup,
              memory: time.memoryRatio,
              low: time.low,
              high: time.high,
              noise: time.noise,
              resources: measuredRows(time),
              limits: time.limits?.checks.map(limitText),
              recheck: time.recheck ? recheckLabel(time.recheck, time) : undefined,
              disagreement: time.recheck?.agrees === false,
              goal: time.goal,
              slowdown: time.maxSlowdown,
              plots: trialPlots(time),
            }
          : undefined,
      };
    }),
  };
}
export function studio(v: Vault) {
  const sessions = [];
  let skipped = 0;
  for (const id of v.list().slice(0, 40)) {
    try {
      sessions.push(summary(v.load(id), v.dir(id)));
    } catch {
      skipped++;
    }
  }
  const verified = sessions.filter((s) => s.winner).length;
  const items = [...sessions, ...checks(v)].sort((a, b) => b.date.localeCompare(a.date));
  const path = join(v.home, 'studio.html');
  const data = { project: basename(v.root), version, items, skipped, verified };
  const json = JSON.stringify(data)
    .replaceAll('<', '\\u003c')
    .replaceAll('\u2028', '\\u2028')
    .replaceAll('\u2029', '\\u2029');
  atomic(path, page(json));
  return { path, sessions: sessions.length, verified, checks: items.length - sessions.length, skipped };
}
