import type { Options, Progress } from './model.js';
import type { Vault } from './workspace.js';
import { snapshot } from './checkout.js';
import { useBuilt } from './ts/built.js';
import { execution } from './ts/project.js';
import { worker } from './system.js';
import { notFor } from './problems.js';
import { limitKeys, resourceLimits } from './limits.js';

import type { ResourceReport } from './measurements.js';
export { renderResources } from './measurements.js';

export async function measureResources(v: Vault, o: Options, progress: Progress, signal?: AbortSignal) {
  const valid = new Set([
    ...Object.keys(limitKeys),
    'whole',
    'scenario',
    'argv',
    'script',
    'workspace',
    'noInfer',
    'runs',
    'workload',
  ]);
  for (const key of Object.keys(o)) if (!valid.has(key)) throw new Error(notFor('resources', key));
  if (o.workload && o.argv?.length) throw new Error('Choose a configured workload or a command after --.');
  const selected = execution(v.root, o);
  progress('Snapshotting project');
  const { id, base, state, modules } = await snapshot(v, progress, signal);
  useBuilt(v.root, base, selected);
  try {
    const report = await worker<ResourceReport>(
      {
        op: 'resources',
        base,
        state,
        whole: true,
        argv: selected.argv,
        workload: o.workload,
        jsLinks: modules,
        jsBuild: selected.build,
        jsConfig: selected.config,
        runs: o.runs,
      },
      progress,
      signal,
    );
    const limits = resourceLimits(o, report);
    if (limits) report.limits = limits;
    return report;
  } finally {
    await v.discardPending(id);
  }
}
