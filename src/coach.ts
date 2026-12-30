import type { Action, Attempt, Command, View } from './model.js';
import { rebuildHint, unrecorded, uncertainTiming, wholeFile } from './meta.js';
import { childEvidence, quickCoverage } from './diagnosis.js';

export const skillTopics = {
  'fast-anything': ['diagnostics'],
  'fast-profile': ['attribution', 'recovery'],
  'fast-optimize': ['trials', 'porting', 'recovery'],
  'fast-resources': ['counters', 'leaks', 'size'],
  'fast-verify': ['evidence', 'pull-requests'],
} as const;

export type Coach = {
  skill: keyof typeof skillTopics;
  step: string;
  why: string;
  check?: string;
  // Index into the final catalog-specific actions. Never an authorization.
  next?: number;
};

const route = 'fast-anything',
  profile = 'fast-profile',
  edit = 'fast-optimize',
  resources = 'fast-resources',
  verify = 'fast-verify';

// Derive advice from the same authoritative view as the CLI. Never run a
// workload, infer a winner from a timing, or echo project text as instructions.
export function coach(v: View): Coach | undefined {
  const { action: cmd, outcome, actions = [], scan, plan, winner } = v;
  const trial = v.attempt ?? v.attempts?.find((a) => a.id === v.currentAttempt) ?? v.attempts?.at(-1);
  const tip = (
    skill: Coach['skill'],
    step: string,
    why: string,
    check?: string,
    target?: Command | ((a: Action) => boolean),
  ): Coach => {
    const next =
      target === undefined
        ? -1
        : actions.findIndex(
            (a) =>
              a.effect !== 'apply' &&
              a.effect !== 'undo' &&
              (typeof target === 'string' ? a.command === target : target(a)),
          );
    return { skill, step, why, ...(check ? { check } : {}), ...(next < 0 ? {} : { next }) };
  };
  if (v.busy)
    return tip(route, 'wait', 'A writer is active. Refresh once it finishes.', undefined, 'status');
  if ((cmd === 'verify' || cmd === 'go') && outcome === 'inconclusive' && v.budget)
    return tip(
      verify,
      'recover',
      'Review the saved session and allow about ' + v.budget.minimumSeconds + ' s to verify the patch.',
      'A manually supervised verification can omit budget.',
      'status',
    );
  if (
    (cmd === 'verify' || cmd === 'go') &&
    outcome === 'inconclusive' &&
    !trial &&
    actions.some((a) => a.command === 'status')
  )
    return tip(verify, 'recover', 'Read saved status before sending any edits again.', undefined, 'status');
  if (v.delivery)
    return tip(
      verify,
      'recover',
      'Interrupted delivery. Review the saved operation before authorized recovery.',
    );
  if (outcome === 'applied' || outcome === 'undone')
    return tip(
      verify,
      'review',
      'Check the resulting files and any required rebuild. Preserve later edits.',
    );
  if ((cmd === 'languages' || cmd === 'doctor') && (v.languageSupport?.length ?? 0) > 1)
    return tip(
      profile,
      'coverage',
      'Filter languages by name or extension for tool paths and replay details.',
    );
  if (cmd === 'inspect') {
    if (v.checkPlan)
      return tip(
        route,
        'preview',
        'Review the plan before execution.',
        'Inspect referenced files too. Only the plan is pinned.',
        'check',
      );
    const choices = actions.filter((a) => a.command === 'scan');
    if (choices.length === 1)
      return tip(
        route,
        'select',
        'Confirm this command exercises the requested path on disposable data.',
        undefined,
        'scan',
      );
    if (choices.length > 1)
      return tip(
        route,
        'select',
        'Match one workload to the requested operation. Resolve ambiguity before running.',
      );
    return tip(
      route,
      'select',
      'Use a trusted finite argv or configured scenario. A service can write to the project.',
    );
  }
  if (cmd === 'history')
    return tip(
      route,
      'resume',
      'Match the command and project before reusing a session.',
      undefined,
      v.history?.length === 1 ? 'status' : !v.history?.length ? 'inspect' : undefined,
    );
  if (v.check)
    return v.check.status === 'preview'
      ? tip(
          verify,
          'review-plan',
          'Inspect commands and inputs before using planHash. Recheck after changes.',
        )
      : tip(
          verify,
          'check-plan',
          'Check each result and any restricted scope before drawing a conclusion.',
          undefined,
          (a) => a.command === 'check' && !!a.args.dryRun,
        );
  if (v.regression)
    return tip(
      verify,
      'compare',
      'Confirm matching inputs, revisions and output before attributing a regression.',
    );
  if (v.compare)
    return tip(
      profile,
      'compare',
      'Saved profiles are directional evidence. Check notes and matched functions.',
      undefined,
      'context',
    );
  if (v.scale)
    return tip(
      profile,
      'growth',
      'Use exponent ranges and warnings. Confirm the largest input still represents the workload.',
      undefined,
      'plan',
    );
  if (v.leaks)
    return tip(
      resources,
      'retention',
      'Check both passes. Separate managed retention from growth in process memory.',
    );
  if (v.noise)
    return tip(
      resources,
      'noise',
      'Compare the target saving with the provable threshold. Avoid retries under the same noise.',
    );
  if (v.service)
    return tip(
      resources,
      'latency',
      'Review response checks, throughput and latency together. Service writes persist.',
    );
  if (v.size)
    return tip(
      resources,
      'size',
      'Distinguish logical bytes from delivery bytes. Confirm the delivery format and rate assumptions.',
    );
  if (v.resources)
    return tip(
      resources,
      'counters',
      'Check counter scope and per-run limits. Missing counters are unknown. Peak memory alone cannot show a leak.',
    );

  if (v.draftSource)
    return v.draftSource.editable
      ? tip(
          edit,
          'submit',
          'Supply unique edits against this trial. Read more lines if needed.',
          'Keep the same session and attempt.',
          'verify',
        )
      : tip(verify, 'review', 'This trial is read-only. Inspect its saved patch.', undefined, 'diff');
  if (v.missingEdit)
    return tip(
      edit,
      'repair-copy',
      v.missingEdit.projectChanged
        ? 'The live file differs. Preserve those edits and read the private draft.'
        : 'A selected file is unchanged. Check the draft before sending edits.',
      undefined,
      'context',
    );
  if (v.draftChanged)
    return tip(
      verify,
      'recheck',
      'The saved proof covers an earlier patch. Review the changed draft first.',
      undefined,
      'verify',
    );
  if (cmd === 'diff' && outcome === 'verified' && winner && trial?.id === winner)
    return tip(
      verify,
      'review',
      'Check that the diff preserves work, tests and outputs. Apply only on request.',
    );
  if (outcome === 'verified' && winner)
    return tip(
      verify,
      'review',
      'Inspect the winning diff. Report measured scope, limits and trade-offs.',
      undefined,
      (a) => a.command === 'diff' && a.args.attempt === winner,
    );
  if (v.search?.stop === 'budget' && cmd === 'optimize')
    return tip(
      edit,
      'stop',
      'Budget exhausted. Report tried edits and remaining evidence. Preserve any draft.',
    );
  if (outcome === 'needs-edit') {
    if (trial?.choice?.kind === 'port')
      return tip(
        edit,
        'port',
        'A port needs a workspace and reproducible native build. Inline edits only replace existing sources.',
        'Confirm the target first.',
      );
    if (v.workspace)
      return tip(
        edit,
        'read-draft',
        trial?.focus?.name === wholeFile
          ? 'Confirm this application file runs. No function timing is available.'
          : 'Read the isolated source before editing.',
        trial?.additional?.length ? 'Change each selected target in one coherent patch.' : undefined,
        (a) => a.command === 'context' && !!a.args.lines,
      );
    if (cmd === 'diff')
      return tip(verify, 'verify', 'Review unverified changes before checking them.', undefined, 'verify');
    return tip(
      edit,
      'plan',
      'No verified edit yet. Inspect the prior trial or plan a custom fix.',
      undefined,
      actions.some((a) => a.command === 'status') ? 'status' : 'plan',
    );
  }
  if (outcome === 'rejected' || outcome === 'inconclusive') return feedback(v, trial, tip);
  if (cmd === 'plan' && plan) {
    if (plan.mode === 'port')
      return tip(
        edit,
        'decide',
        'Review decision, conversion costs and deployment. Confirm the target before porting.',
      );
    if (!plan.choices.some((c) => c.available))
      return tip(edit, 'replan', 'No available strategy. Check tool support or change focus.');
    return tip(
      edit,
      'experiment',
      plan.additional?.length
        ? 'Keep coupled changes in one trial.'
        : 'Use an available strategy. Compare one change against the same snapshot.',
      'Preserve objectives and limits.',
      actions.some((a) => a.command === 'go') ? 'go' : 'prepare',
    );
  }
  if (v.context) {
    const o = v.context.opportunity;
    return tip(
      profile,
      'interpret',
      o.operation
        ? 'Trace the caller and callee together. Overlapping samples cannot be added.'
        : !v.context.measured
          ? 'Function timing is unavailable. Confirm the path independently.'
          : 'Compare self and inclusive time with callers and waits.',
      'Stop after diagnosis unless a change was requested.',
      'plan',
    );
  }
  if (scan && (cmd === 'scan' || cmd === 'status')) {
    if (scan.prebuilt || v.execution?.prebuilt) return tip(profile, 'rebuild', rebuildHint);
    if (Object.values(scan.stdoutChecks ?? {}).includes(false))
      return tip(
        profile,
        'stabilize',
        'Output checks disagree. Resolve nondeterminism before editing.',
        undefined,
        'inspect',
      );
    const child = childEvidence(scan);
    if (child?.focusChild) return tip(profile, 'attribute-child', child.followup, child.summary);
    if (scan.level === 'workload' && !scan.callReplay)
      return tip(
        profile,
        'locate',
        'Only the command was timed. Confirm the source path and observable output before selecting a file.',
      );
    if (!scan.hot.length && !scan.callReplay)
      return tip(
        profile,
        'reprofile',
        'Check startup, build separation and profiler coverage.',
        undefined,
        'inspect',
      );
    const quick = quickCoverage(scan, 0, {}, true);
    return tip(
      profile,
      'attribute',
      scan.callReplay
        ? 'Check which inputs and functions replay actually covers.'
        : 'Check callers and dominant costs before choosing a change.',
      quick ? quick.limits + ' ' + quick.followup : undefined,
      actions.some((a) => a.command === 'context') ? 'context' : 'plan',
    );
  }
}

function feedback(
  v: View,
  a: Attempt | undefined,
  tip: (skill: Coach['skill'], step: string, why: string, check?: string, target?: Command) => Coach,
) {
  const r = a?.result,
    t = r?.timing;
  if (r?.suite && r.suite.status !== 'pass')
    return tip(
      verify,
      'fix-checks',
      'Inspect the failed project checks. Keep the reviewed plan intact.',
      undefined,
      'report',
    );
  if (t?.limits && t.limits.status !== 'pass')
    return tip(
      resources,
      'limits',
      'Find the violating run or missing counter. Preserve every cap.',
      undefined,
      'report',
    );
  if (v.confirmation && !v.winner && v.confirmation.status !== 'no-winner')
    return tip(
      verify,
      'confirmation',
      'The independent check did not establish a winner. Inspect both results.',
      undefined,
      'report',
    );
  if (r?.status === 'keep')
    return tip(
      verify,
      'eligibility',
      'A local keep alone cannot establish the selected winner. Check current goals and confirmation.',
      undefined,
      v.winner ? 'diff' : 'status',
    );
  if (r && unrecorded.test(r.reason))
    return tip(
      profile,
      'coverage',
      'The target had no replayable calls. Inspect the measured path before changing coverage.',
      undefined,
      'status',
    );
  if (r?.reason.startsWith('Verification cancelled.'))
    return tip(
      verify,
      'resume',
      'The draft was saved. Resume without resending edits.',
      undefined,
      'verify',
    );
  if (t?.recheck?.agrees === false)
    return tip(
      verify,
      'audit',
      'Saved timing and independent checks disagree. Inspect full samples before any retry.',
      undefined,
      'report',
    );
  const noise = uncertainTiming(r);
  if (noise) {
    if (noise.promising && v.actions?.[0]?.command === 'verify')
      return tip(
        verify,
        'repeat',
        'The interval is inconclusive. Use more runs only on a quiet machine within budget.',
        undefined,
        'verify',
      );
    return tip(
      verify,
      'replan',
      'The effect did not clear the threshold. Change the hypothesis before spending more runs.',
      undefined,
      'plan',
    );
  }
  if (r?.status === 'rejected' && t)
    return tip(
      edit,
      'replan',
      'Inspect time and resource trade-offs. Try another strategy under the same constraints.',
      undefined,
      'plan',
    );
  if (r?.status === 'rejected')
    return tip(
      edit,
      'revise',
      'No timing win can be claimed. Inspect the failure and repair behavior or scope first.',
      undefined,
      'context',
    );
  return tip(
    verify,
    'audit',
    'Inspect coverage and missing evidence before another trial.',
    undefined,
    'report',
  );
}
