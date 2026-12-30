import { readFileSync } from 'node:fs';
import { recheckTime } from '../calibration.js';
import type { Hot, View } from '../model.js';
import { symbolId } from '../meta.js';
import { hash } from '../system.js';
import { safe } from '../workspace.js';
import type { Fault } from './diagnosis.js';
import { completeOutput, completeTests } from './measure.js';
import type { Pair } from './revisions.js';

export type Proof = {
  recorded: number;
  heldOut: number;
  generated: number;
  caught: number;
  mutants: number;
};
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;

// Only export the exact sealed winner for the single, measured local rewrite.
// A retained attempt alone is insufficient to offer an unattended suggestion.
export function proofOf(view: View, hot: Hot, fault: Fault) {
  const a = view.attempts?.[0];
  const rule = hot.rewrites?.[0];
  const { file } = hot.symbol;
  const goal = fault.metric === 'time' ? 'speed' : fault.metric;
  if (
    !a ||
    !view.winner ||
    view.attempts?.length !== 1 ||
    a.id !== view.winner ||
    a.implementation !== 'builtin' ||
    a.choice.kind !== 'local' ||
    !rule ||
    a.choice.rewrite?.id !== rule.id ||
    a.choice.rewrite.line !== rule.line ||
    !/^[a-z0-9][a-z0-9-]{0,80}$/i.test(rule.id) ||
    a.additional?.length ||
    a.build?.length ||
    a.artifacts?.length ||
    symbolId(a.focus) !== symbolId(hot.symbol) ||
    a.focus.line !== hot.symbol.line ||
    a.paths?.length !== 1 ||
    a.paths[0] !== file ||
    !a.files ||
    Object.keys(a.files).length !== 1 ||
    !a.patch ||
    !a.verifiedAt ||
    a.objective?.goal !== goal
  )
    return;
  const digests = a.files[file];
  if (!digests || !digests[0] || !digests[1] || digests[0] === digests[1]) return;
  const r = a.result;
  if (
    !r ||
    r.status !== 'keep' ||
    r.level !== 'replay' ||
    !completeOutput(r.observed) ||
    !r.checks?.includes('test') ||
    !r.timing ||
    r.timing.recheck?.agrees !== true ||
    !completeTests(r.testCounts)
  )
    return;
  const check = recheckTime(r.timing);
  if (
    !check?.agrees ||
    !check.passesTimeThreshold ||
    (goal !== 'speed' && (!check.resource?.passesThreshold || check.resource.metric !== goal))
  )
    return;
  const replay = r.replay;
  if (
    !replay ||
    replay.skipped !== 0 ||
    replay.recorded < 1 ||
    replay.heldOut < 1 ||
    replay.mutants < 1 ||
    replay.caught !== replay.mutants ||
    ![replay.recorded, replay.heldOut, replay.generated, replay.mutants].every(count)
  )
    return;
  const [target] = replay.targets ?? [];
  const capture = replay.capture;
  const [recording] = capture?.targets ?? [];
  if (
    !target ||
    capture?.tests !== 'passed' ||
    capture.targets.length !== 1 ||
    !recording ||
    recording.target !== target.runtime ||
    recording.unusable !== 0 ||
    ![recording.callsSeen, recording.fromTests, recording.visible, recording.heldOut].every(count) ||
    recording.fromTests > replay.recorded ||
    recording.visible + recording.heldOut !== replay.recorded ||
    recording.heldOut !== replay.heldOut ||
    replay.targets?.length !== 1 ||
    target.source !== symbolId(hot.symbol) ||
    target.counts.mutations?.length !== replay.mutants ||
    target.counts.mutations.some((m) => m.status !== 'caught')
  )
    return;
  for (const key of ['recorded', 'heldOut', 'generated', 'caught', 'mutants', 'skipped'] as const)
    if (replay[key] !== target.counts[key]) return;
  const { recorded, heldOut, generated, caught, mutants } = replay;
  return {
    id: a.id,
    patch: a.patch,
    before: digests[0],
    after: digests[1],
    proof: { recorded, heldOut, generated, caught, mutants },
  };
}

export function identifiedPatch(
  pair: Pair,
  file: string,
  view: View,
  seal: NonNullable<ReturnType<typeof proofOf>>,
) {
  if (
    view.attempt?.id !== seal.id ||
    view.draftChanged ||
    !view.diff ||
    hash(view.diff) !== seal.patch ||
    hash(readFileSync(safe(pair.dir, file))) !== seal.before
  )
    throw new Error('Review patch identity changed.');
  return view.diff;
}
