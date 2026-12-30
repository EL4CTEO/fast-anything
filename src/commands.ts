import type { Action, Command, Options, View } from './model.js';
import { fileURLToPath } from 'node:url';
import { relative, isAbsolute } from 'node:path';

// Convert the decimal percentage in one rounding step. For example,
// Number('1.1') / 100 and the MCP fraction 0.011 differ by one binary step.
export function fractionFromPercent(text: string) {
  const raw = text.replace(/%$/, '');
  if (!/^(?:\d+(?:\.\d*)?|\.\d+)$/.test(raw)) return;
  const fraction = Number(raw + 'e-2');
  if (!Number.isFinite(fraction) || (fraction === 0 && /[1-9]/.test(raw))) return;
  return fraction;
}

// Move the decimal point in the shortest round-tripping spelling of the
// stored fraction. This preserves even old thresholds rounded by a previous
// CLI and expands exponent notation, which the CLI does not accept.
function percentArgument(value: number) {
  if (!Number.isFinite(value) || value <= 0) return String(value);
  const [mantissa, exponent = '0'] = String(value).split('e');
  const [integer, decimal = ''] = mantissa!.split('.');
  const digits = integer! + decimal;
  const point = integer!.length + Number(exponent) + 2;
  if (point <= 0) return '0.' + '0'.repeat(-point) + digits;
  const text =
    point >= digits.length ? digits.padEnd(point, '0') : digits.slice(0, point) + '.' + digits.slice(point);
  return text.replace(/^0+(?=\d)/, '');
}

// parseArgs reads a separate leading dash as a new option. Keep it with its flag.
function stringOption(flag: string, value: string) {
  return value.startsWith('-') ? [flag + '=' + value] : [flag, value];
}

// Build CLI and MCP continuations from the same typed arguments. Clients never
// need to split shell commands or interpret localized terminal prose.
export function action(command: Command, title: string, input: Options = {}): Action {
  const args = Object.fromEntries(Object.entries(input).filter(([, v]) => v !== undefined)) as Options;
  const argv = ['fast', command];
  const flag = (key: string) => '--' + key.replace(/[A-Z]/g, (s) => '-' + s.toLowerCase());
  for (const [key, value] of Object.entries(args)) {
    if (key === 'mode') argv.push('--' + value);
    else if (key === 'gain') argv.push('--gain', percentArgument(Number(value)));
    else if (key === 'noiseRounds') argv.push('--rounds', String(value));
    else if (key === 'slowdown') argv.push('--max-slowdown', percentArgument(Number(value)));
    else if (key === 'growth') argv.push('--max-growth', percentArgument(Number(value)));
    else if (key === 'also' && Array.isArray(value))
      for (const id of value) argv.push(...stringOption('--also', String(id)));
    else if (key === 'sizes' && Array.isArray(value)) argv.push('--sizes', value.join(','));
    else if (key === 'objectives' && Array.isArray(value)) argv.push('--objectives', value.join(','));
    else if (key === 'argv') continue;
    else if (typeof value === 'boolean') {
      if (value) argv.push(flag(key));
    } else if (Array.isArray(value)) argv.push(flag(key), JSON.stringify(value));
    else argv.push(...stringOption(flag(key), String(value)));
  }
  if (args.argv) argv.push('--', ...args.argv);
  const effect =
    command === 'check'
      ? args.dryRun
        ? 'read'
        : 'run'
      : command === 'optimize' && (args.goal === 'size' || args.goal === 'cost')
        ? 'stage'
        : command === 'apply' || command === 'undo'
          ? command
          : [
                'scan',
                'scale',
                'go',
                'optimize',
                'guard',
                'investigate',
                'service',
                'resources',
                'noise',
                'leaks',
                'verify',
                'doctor',
              ].includes(command)
            ? 'run'
            : ['prepare', 'init', 'report', 'studio'].includes(command)
              ? 'stage'
              : 'read';
  return { command, title, effect, tool: 'fast_' + command, args, argv };
}

export function printArg(value: string) {
  const windows = process.platform === 'win32';
  // PowerShell takes a bare -- away before a script sees it, and npm installs `fast` as one.
  // Unquoted, it also takes a comma list apart, reads a leading @ as a splat and cuts -p:x or -Da.b.
  if (windows && value === '--') return '"--"';
  const cut = windows && /^@|,|^-(?!-).*[.:]/.test(value);
  if (!cut && /^[a-zA-Z0-9_./:@+=,-]+$/.test(value)) return value;
  // Display a copyable command for the project's native shell.
  // PowerShell also ends such a string at a typographic quote, so each kind is doubled.
  if (windows) return "'" + value.replace(/['\u2018-\u201b]/g, '$&$&') + "'";
  return "'" + value.replaceAll("'", "'\\''") + "'";
}
export const commandText = (item: Action) => {
  const command = item.argv.map(printArg).join(' ');
  return process.platform === 'win32' && command.startsWith("'") ? '& ' + command : command;
};
// If a user starts from a different directory, keep that directory in every
// suggestion. Machine actions pin the CLI path even when another version is on PATH.
// `latest` is the project's newest session. A command that only reads or prepares uses it by itself, so its ID is
// left out for people: the line gets short enough to read. What runs, applies or undoes always names its session.
export function forProject(view: View, root: string, machine = false, legacy = false, latest?: string) {
  if (!view.actions?.length) return view;
  const cli = fileURLToPath(new URL('./cli.js', import.meta.url));
  const local = (path: string) => {
    const rel = relative(process.cwd(), path);
    const short = !rel ? '.' : isAbsolute(rel) || rel.startsWith('..') ? path : rel;
    return process.platform === 'win32' ? short.replaceAll('\\', '/') : short;
  };
  const start = machine
    ? [process.execPath, cli]
    : // An npm link starts from node_modules too, although the files live elsewhere.
      cli.includes('node_modules') || process.argv[1]?.includes('node_modules')
      ? ['fast']
      : ['node', local(cli)];
  const directory = machine
    ? ['--cwd', root, '--json', ...(legacy ? ['--legacy-tools'] : [])]
    : local(root) === '.'
      ? []
      : stringOption('--cwd', local(root));
  const given = ({ effect, args, argv }: Action) => {
    const rest = argv.slice(2);
    const at = rest.indexOf('--session');
    if (
      machine ||
      args.lines !== undefined ||
      !latest ||
      args.session !== latest ||
      !['read', 'stage'].includes(effect) ||
      at < 0
    )
      return rest;
    return rest.toSpliced(at, 2);
  };
  const actions = view.actions.map((a) => ({
    ...a,
    argv: [...start, a.command, ...directory, ...given(a)],
  }));
  return { ...view, actions, next: commandText(actions[0]!) };
}
