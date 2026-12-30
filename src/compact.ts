/** What an agent or a script needs of a result, without the measurements behind it. */
import type { Hot, View, Timing, Result } from './model.js';
import { architectureSummary } from './architecture.js';
import { childEvidence, quickCoverage } from './diagnosis.js';
import { drawnSeed, loadAdjustment, verificationWarning, wholeFile, timingThreshold } from './meta.js';
import { targetMetric } from './measurements.js';

function timingSummary(t?: Timing) {
  if (!t) return;
  const { samples, resources, paired, ...summary } = t;
  const { load: _load, ...rounds } = paired ?? {};
  return {
    ...summary,
    paired: paired && { ...rounds, ...loadAdjustment(t) },
    resources: withoutSamples(resources),
    threshold: targetMetric(t) ? undefined : timingThreshold(t),
    runs: samples.base.length,
  };
}
function withoutSamples(values?: Record<string, { samples: unknown } | null | undefined>) {
  if (!values) return;
  return Object.fromEntries(
    Object.entries(values).map(([k, v]) => {
      if (!v) return [k, null];
      const { samples, ...rest } = v;
      return [k, rest];
    }),
  );
}
function resultSummary(r?: Result) {
  return r && { ...r, timing: timingSummary(r.timing) };
}
// What a measured row says, without what the reader can infer: a default, or a field that repeats another.
function hotSummary({
  symbol,
  share,
  self,
  total,
  calls,
  distinct,
  runtime,
  mapping,
  rewrites,
  ...h
}: Hot) {
  // Not a measured row: a file to look in, with nothing known about it.
  if (symbol.name === wholeFile) return { symbol: { file: symbol.file } };
  return {
    symbol,
    share,
    self,
    total,
    calls,
    distinct,
    runtime,
    mapping,
    rewrites,
    ...(h.known ? {} : { known: false }),
    ...(h.sampled === false ? { sampled: false } : {}),
  };
}
// Five digits are more than any timing supports. Counts, sizes in bytes and prices are never touched.
const measured = [
  'history',
  'scan',
  'context',
  'attempt',
  'attempts',
  'plan',
  'compare',
  'scale',
  'noise',
  'resources',
];
function rounded(value: unknown): unknown {
  if (typeof value === 'number') return Number.isInteger(value) ? value : Number(value.toPrecision(5));
  if (Array.isArray(value)) return value.map(rounded);
  if (value && typeof value === 'object')
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, rounded(item)]));
  return value;
}
type ShortTiming = NonNullable<ReturnType<typeof timingSummary>>;
const present = <T extends object>(values?: T) =>
  values && Object.fromEntries(Object.entries(values).filter(([, value]) => value !== null));
// A counter that is missing was not measured. A second method is worth its numbers only when it disagrees.
function evidence(t?: ShortTiming) {
  if (!t) return;
  const { recheck, paired, settled, ...rest } = t;
  return {
    ...rest,
    resources: present(t.resources),
    paired: paired && {
      rounds: paired.rounds,
      wins: paired.wins,
      ...(paired.loadAdjusted ? { loadAdjusted: true, rawWins: paired.rawWins } : {}),
      ...(drawnSeed(paired)
        ? { chance: paired.chance, proves: paired.proves }
        : { order: paired.order === 'fixed' ? 'fixed' : 'unknown', proves: false }),
    },
    settled: settled && { after: settled.after, planned: settled.planned },
    recheck: recheck && (recheck.agrees ? { agrees: true } : recheck),
  };
}
function outcomeOf({ goal, before, after, low, high, noise, memoryRatio, resources }: ShortTiming) {
  const target = goal && goal !== 'speed' && goal !== 'balanced' ? resources?.[goal] : undefined;
  return {
    goal,
    before,
    after,
    low,
    high,
    noise,
    memoryRatio,
    ...(target ? { resources: { [goal!]: target } } : {}),
  };
}
// With one target its counts are the totals. A planted error that was caught needs no story.
function replayEvidence(replay?: Result['replay']) {
  if (!replay) return;
  const { capture, targets, ...rest } = replay as Record<string, unknown> & {
    capture?: { tests?: string };
    targets?: { counts?: { mutations?: { status: string }[] } & Record<string, unknown> }[];
  };
  return {
    ...rest,
    ...(capture ? { capture: { tests: capture.tests } } : {}),
    ...(targets
      ? {
          targets: targets.map(({ counts, ...target }) => {
            if (!counts) return target;
            const { mutations, ...numbers } = counts;
            const missed = mutations?.filter((m) => m.status !== 'caught');
            return {
              ...target,
              counts: {
                ...(targets.length > 1 ? numbers : { witnessMix: numbers.witnessMix }),
                ...(missed?.length ? { mutations: missed } : {}),
              },
            };
          }),
        }
      : {}),
  };
}
/** The compact answer as it is sent: `compact` with one full trial and its measurements rounded. */
export function shortAnswer(view: View) {
  const answer = compact(view);
  const { attempt, attempts } = answer;
  const main = view.winner ?? view.currentAttempt ?? attempts?.at(-1)?.id;
  const trials = attempts?.map((a) =>
    // The same trial is told once. The others keep what it takes to choose between them.
    a.id === main && a.id !== attempt?.id
      ? { ...a, timing: evidence(a.timing), replay: replayEvidence(a.replay) }
      : {
          id: a.id,
          patch: a.patch,
          strategy: a.strategy,
          focus: a.focus,
          additional: a.additional?.map(({ focus }) => ({ focus })),
          status: a.status,
          reason: a.reason,
          speedup: a.speedup,
          timing: a.timing && outcomeOf(a.timing),
        },
  );
  const result = attempt?.result;
  // A diff is normally requested just after verify. Keep the verdict, goal,
  // interval, caps and checks, without resending every secondary counter.
  const reviewing = view.action === 'diff' && view.outcome === 'verified';
  const timing = evidence(result?.timing);
  const short = {
    ...answer,
    ...(view.action === 'status' && view.winner && view.outcome === 'verified' && answer.scan
      ? {
          scan: {
            ...answer.scan,
            opportunities: undefined,
            importSites: undefined,
            repeatedInputs: undefined,
            issues: undefined,
            omitted: {
              ...answer.scan.omitted,
              issues: view.scan?.issues.length,
              opportunities: view.scan?.opportunities?.length,
            },
          },
        }
      : {}),
    ...(result
      ? {
          attempt: {
            ...attempt,
            result: {
              ...result,
              timing:
                reviewing && timing
                  ? {
                      ...timing,
                      resources: result.timing && outcomeOf(result.timing).resources,
                    }
                  : timing,
              replay: replayEvidence(result.replay),
            },
          },
        }
      : {}),
    ...(trials ? { attempts: trials } : {}),
  };
  return Object.fromEntries(
    Object.entries(short).map(([key, value]) => [key, measured.includes(key) ? rounded(value) : value]),
  );
}
function shortBrief(brief: string, port: boolean) {
  // Ports depend on the build and placement rules in the handoff itself.
  const end = brief.lastIndexOf('\nEdit only ');
  if (port || end < 0) return brief;
  return (
    brief.slice(0, end) + '\nOnly change selected application targets. Preserve behavior, writes and tests.'
  );
}
// In large workspaces, keep runnable packages and the root visible first.
// The unabridged inventory remains a read-only inspect call away.
function discovery(project: NonNullable<View['project']>, view: View) {
  const max = 12;
  const { packages, workloads } = project;
  const visible =
    packages.length <= max
      ? packages
      : packages
          .toSorted((a, b) => {
            const priority = (p: typeof a) =>
              p.dir === project.suggestion?.workspace ? 0 : p.dir === '.' ? 1 : p.benchmarks.length ? 2 : 3;
            return priority(a) - priority(b);
          })
          .slice(0, max);
  const actions = view.actions ?? [];
  const limited =
    view.action === 'inspect' &&
    actions.length > max &&
    (view.coach?.next === undefined || view.coach.next < max);
  const omitted = {
    packages: packages.length - visible.length,
    workloads: Math.max(0, workloads.length - max),
    actions: limited ? actions.length - max : 0,
  };
  return {
    ...(limited ? { actions: actions.slice(0, max) } : {}),
    project: {
      ...project,
      workloads: workloads.slice(0, max),
      packages: visible.map(({ scripts, benchmarks, ...pkg }) => ({
        ...pkg,
        scriptCount: scripts.length,
        benchmarks: benchmarks.slice(0, max),
        ...(benchmarks.length > max ? { benchmarkCount: benchmarks.length } : {}),
      })),
      ...(Object.values(omitted).some(Boolean) ? { omitted } : {}),
    },
  };
}
// Compact mode retains the paths, edit scope, evidence and next tool arguments.
export function compact(view: View) {
  const {
    brief,
    scan,
    context,
    attempt,
    attempts,
    plan,
    project,
    regression,
    resources,
    noise,
    leaks,
    scale,
    architecture,
    reviewPlan,
    search,
    ...rest
  } = view;
  const f = context?.facts;
  const child = scan && childEvidence(scan);
  const { reviewPlan: _duplicate, ...compactSearch } = search ?? {};
  return {
    ...rest,
    // Keep the focus-specific cautions and prior lessons. The boilerplate at
    // the end of TASK.md repeats scope, private-copy and verification rules.
    ...(brief && { brief: shortBrief(brief, attempt?.choice.kind === 'port') }),
    ...(view.compare
      ? {
          compare: {
            ...view.compare,
            functions: view.compare.functions.filter((f) => f.change !== 'same').slice(0, 8),
          },
        }
      : {}),
    ...(reviewPlan
      ? {
          reviewPlan: { checks: reviewPlan.checks, planHash: reviewPlan.planHash, steps: reviewPlan.steps },
        }
      : {}),
    ...(search ? { search: compactSearch } : {}),
    ...(architecture ? { architecture: architectureSummary(architecture) } : {}),
    ...(view.check ? { message: undefined } : {}),
    ...(resources
      ? {
          resources: {
            ...resources,
            samples: undefined,
            metrics: withoutSamples(resources.metrics),
            directGpu: resources.directGpu
              ? {
                  scope: resources.directGpu.scope,
                  ...withoutSamples({ gpu: resources.directGpu.gpu, vram: resources.directGpu.vram }),
                }
              : undefined,
          },
        }
      : {}),
    ...(noise ? { noise: { ...noise, samples: undefined } } : {}),
    ...(leaks
      ? { leaks: { ...leaks, passes: leaks.passes.map(({ checkpoints, sites, ...pass }) => pass) } }
      : {}),
    ...(scale
      ? {
          scale: {
            ...scale,
            functions: scale.functions.slice(0, 5),
            unfitted: scale.unfitted.slice(0, 3),
            omitted: {
              functions: Math.max(0, scale.functions.length - 5),
              unfitted: Math.max(0, scale.unfitted.length - 3),
            },
          },
        }
      : {}),
    ...(regression
      ? {
          regression: {
            ...regression,
            comparisons: regression.comparisons.map(({ samples, ...row }) => ({
              ...row,
              runs: samples?.base.length,
            })),
          },
        }
      : {}),
    ...(attempt
      ? {
          attempt: {
            id: attempt.id,
            implementation: attempt.implementation,
            objective: attempt.objective,
            focus: attempt.focus,
            runtime: attempt.runtime,
            additional: attempt.additional,
            choice: attempt.choice,
            paths: attempt.paths,
            patch: attempt.patch,
            verifiedAt: attempt.verifiedAt,
            result: resultSummary(attempt.result),
            previous: attempt.previous?.map((p) => ({
              at: p.at,
              status: p.result.status,
              patch: p.patch,
              // A valid result for an earlier edit cannot confirm a different patch.
              samePatch: p.patch && attempt.patch ? p.patch === attempt.patch : undefined,
              warning: verificationWarning(p.result),
              timing: evidence(timingSummary(p.result.timing)),
            })),
          },
        }
      : {}),
    ...(context
      ? {
          context: {
            ...context,
            alternatives: context.alternatives.map(({ focus, kind, share, selfShare }) => ({
              focus,
              kind,
              share,
              selfShare,
            })),
            facts: f && {
              ...f,
              imports: f.imports.slice(0, 4),
              sites: f.sites.slice(0, 4),
              callers: f.callers.slice(0, 3),
              callees: f.callees.slice(0, 3),
              io: f.io.slice(0, 3),
              patterns: f.patterns.slice(0, 3),
            },
          },
        }
      : {}),
    ...(scan
      ? {
          scan: {
            level: scan.level,
            callReplay: scan.callReplay,
            quick: scan.quick,
            quickCoverage: quickCoverage(scan, 0, {}, !child?.focusChild),
            stdoutChecks: scan.stdoutChecks,
            stdoutPolicy: scan.stdoutPolicy,
            opportunities: scan.opportunities?.slice(0, 3),
            importSites: scan.importSites,
            repeatedInputs: scan.repeatedInputs,
            command: scan.command,
            seconds: scan.seconds,
            buildSeconds: scan.buildSeconds,
            profileSeconds: scan.profileSeconds,
            childProcesses: child?.processes,
            hot: scan.hot.slice(0, 5).map(hotSummary),
            // The title carries the figures. Where the pattern sits is what an editor needs next.
            issues: scan.issues.slice(0, 3).map(({ kind, title, share, targets, locations, blockers }) => ({
              kind,
              title,
              share,
              targets,
              locations,
              blockers: blockers?.length ? blockers : undefined,
            })),
            notes: scan.notes.slice(0, 2),
            omitted: {
              hot: Math.max(0, scan.hot.length - 5),
              issues: Math.max(0, scan.issues.length - 3),
              notes: Math.max(0, scan.notes.length - 2),
            },
          },
        }
      : {}),
    ...(project ? discovery(project, view) : {}),
    ...(view.languageSupport && view.support
      ? {
          // A single lookup needs its tools and constraints. The inventory
          // needs only the supported families and the groups sharing modes.
          ...(view.languageSupport.length === 1
            ? { support: undefined }
            : { languageSupport: undefined, languageCount: view.languageSupport.length }),
          ...(view.message === view.summary ? { message: undefined } : {}),
        }
      : {}),
    ...(plan
      ? { plan: { ...plan, choices: plan.choices.slice(0, 5), choiceCount: plan.choices.length } }
      : {}),
    ...(attempts
      ? {
          attempts: attempts.map((a) => ({
            id: a.id,
            patch: a.patch,
            implementation: a.implementation,
            objective: a.objective,
            focus: a.focus,
            additional: a.additional,
            strategy: a.choice.strategy,
            status: a.result?.status ?? 'ready',
            reason: a.result?.reason,
            speedup: a.result?.timing?.speedup,
            timing: timingSummary(a.result?.timing),
            checks: a.result?.checks,
            testCounts: a.result?.testCounts,
            suite: a.result?.suite,
            observed: a.result?.observed,
            replay: a.result?.replay,
          })),
        }
      : {}),
  };
}
