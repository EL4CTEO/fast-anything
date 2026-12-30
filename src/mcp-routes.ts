import type { Command, Options, View } from './model.js';
import { idPattern } from './meta.js';
import { coach } from './coach.js';
import { commandText } from './commands.js';

// Only offer read-only recovery. Do not copy raw input, source or worker output
// into the next call. The SDK rejects malformed fields before dispatch.
export function recovery(code: string, command: Command, input: Options, legacy: boolean) {
  const session = input.session && idPattern.test(input.session) ? input.session : undefined;
  const step = (tool: string, args: Options & { action?: string }, title: string) => ({
    actions: [{ effect: 'read', tool, title, args: { ...args, compact: true } }],
  });
  if (code === 'session_missing')
    return step(
      legacy ? 'fast_history' : 'fast_status',
      legacy ? {} : { action: 'history' },
      'Match a saved workload',
    );
  if (code === 'tool_missing' || code === 'program_missing')
    return step(
      legacy ? 'fast_doctor' : 'fast_inspect',
      legacy ? {} : { action: 'doctor' },
      'Inspect available tools',
    );
  if (code === 'port_build_only' || code === 'rebuild_required' || code === 'build_failed')
    return step('fast_inspect', {}, 'Review the workload before updating checks.build and rescanning');
  if (code === 'workload_required' || code === 'snapshot_changed' || code === 'excluded_artifact')
    return step('fast_inspect', {}, 'Review the current workload and build');
  if (
    session &&
    (code === 'focus_missing' ||
      code === 'trial_missing' ||
      code === 'invalid_verify_request' ||
      (code === 'invalid_input' && (command === 'verify' || command === 'context')))
  )
    return step('fast_status', { session }, 'Read saved targets and trial IDs');
  return {};
}

// Keep tool discovery, dispatch and follow-up suggestions on the same routes.
export const mcpAliases: ReadonlyMap<Command, Command> = new Map<Command, Command>([
  ['doctor', 'inspect'],
  ['languages', 'inspect'],
  ['context', 'status'],
  ['history', 'status'],
  ['diff', 'status'],
  ['compare', 'status'],
  ['service', 'resources'],
  ['leaks', 'resources'],
  ['noise', 'resources'],
  ['investigate', 'guard'],
  ['go', 'optimize'],
  ['studio', 'report'],
  ['scale', 'scan'],
]);

// An action added after the grouped catalog has no tool name of its own. It is reached only
// through its owner, so the original tool names that --legacy-tools lists stay as they were.
export const mcpActionsOnly: ReadonlySet<Command> = new Set<Command>(['scale', 'compare', 'noise']);

export function mapMcpActions(view: View, legacy = false): View {
  const mapped = catalogView(view, legacy);
  const tip = coach(mapped);
  if (!tip) return mapped;
  // A full answer also carries a shell continuation. Do not send agents to
  // apply, undo, or verify an empty draft just because that action came first.
  const step = tip.next === undefined ? undefined : mapped.actions?.[tip.next];
  const next = step && tip.step !== 'submit' ? commandText(step) : undefined;
  return { ...mapped, coach: tip, next };
}

function catalogView(view: View, legacy: boolean): View {
  if (!view.coach && ((view.outcome === 'needs-edit' && view.workspace) || view.draftSource?.editable)) {
    view = {
      ...view,
      summary:
        view.summary +
        ' Use fast_verify with session, attempt and edits: [{file,oldText,newText}]. Match unique trial text.',
    };
  }
  if (!view.actions?.length) return view;
  if (legacy) {
    // The original names never included compare, noise or scale, so none of them can be suggested here.
    const actions = view.actions.filter((item) => !mcpActionsOnly.has(item.command));
    return actions.length === view.actions.length ? view : { ...view, actions };
  }
  const actions = view.actions.map((item) => {
    const owner = mcpAliases.get(item.command);
    if (!owner || item.tool !== 'fast_' + item.command) return item;
    return { ...item, tool: 'fast_' + owner, args: { ...item.args, action: item.command } };
  });
  return { ...view, actions };
}

/**
 * The next steps of a compact answer. An agent follows the tool and its arguments, so the same step as a
 * command line, with the full path of this program, is left out. The step asks for a compact answer too:
 * followed as given, it must not return the full one.
 */
export function shortActions(view: Record<string, unknown> & { actions?: View['actions'] }) {
  const { next: _command, ...rest } = view;
  return {
    ...rest,
    ...(view.actions
      ? {
          actions: view.actions.map(({ title, effect, tool, args }) => ({
            title,
            effect,
            tool,
            args: { ...args, compact: true },
          })),
        }
      : {}),
  };
}
