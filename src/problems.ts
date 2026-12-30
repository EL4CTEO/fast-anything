import { mcpAliases } from './mcp-routes.js';
import { commands } from './meta.js';
import { errorText } from './system.js';
import { printArg } from './commands.js';
import type { Options } from './model.js';

const verificationHints = {
  port_build_only:
    'For an existing compiled project, set build under [checks] in fast.toml, run a new fast scan with the same workload and use its session. Pass a project-relative executable and omit build when verifying the edit.',
  rebuild_required:
    'Set build under [checks] in fast.toml and launch its project-relative output from a directory excluded from snapshots. Run a new fast scan with that workload before verifying.',
  invalid_verify_request:
    'Use a session with whole:true and edits for a new trial, or a session and attempt for a prepared draft.',
  build_failed:
    'Check the build from the project root and ensure it writes the workload artifact in the private checkout. Fix [checks].build in fast.toml if needed and run a new fast scan.',
};

export class ProblemError extends Error {
  constructor(
    readonly code: keyof typeof verificationHints,
    message: string,
    readonly hint?: string,
  ) {
    super(message);
  }
}

export function assertWholeVerify({ whole, build, session, attempt, edits }: Options) {
  if (!whole) return;
  if (build !== undefined)
    throw new ProblemError(
      'port_build_only',
      'The verify build field belongs to an existing port attempt.',
    );
  if (!session || attempt || !edits?.length)
    throw new ProblemError(
      'invalid_verify_request',
      'A new whole-command trial requires session and edits. Omit attempt.',
    );
}

// What a command-line option takes, in plain words, by its name in the option schema. A test keeps the
// numbers in step with that schema.
const takes: Record<string, string> = {
  budget: 'a duration from 1 second to 24 hours, such as 90s, 5m or 1h',
  runs: 'a whole number from 3 to 100',
  gain: 'a percentage from 0 to under 100, such as 5',
  noiseRounds: 'a whole number from 8 to 40',
  rounds: 'a whole number from 1 to 4',
  limit: 'a whole number from 1 to 10',
  steps: 'a whole number from 1 to 32',
  timeout: 'a whole number of seconds from 1 to 3600',
  slowdown: 'a percentage such as 5',
  growth: 'a percentage such as 5',
  session: 'a session ID as history lists it',
  before: 'a session ID as history lists it, or several joined with commas',
  after: 'a session ID as history lists it, or several joined with commas',
};
// Options that are typed without a name: compare BEFORE AFTER.
const positional: Record<string, string> = { before: 'BEFORE', after: 'AFTER' };
// An option's name on the command line, when it is not its schema name in kebab case.
const flagNames: Record<string, string> = {
  noiseRounds: 'rounds',
  slowdown: 'max-slowdown',
  growth: 'max-growth',
};
const schemaNames = Object.fromEntries(Object.entries(flagNames).map(([key, flag]) => [flag, key]));

export const flagOf = (key: string) =>
  flagNames[key] ?? key.replace(/[A-Z]/g, (letter) => '-' + letter.toLowerCase());

/** Why one command refuses an option that the command line accepts for others. */
export const notFor = (command: string, key: string) =>
  key === 'argv'
    ? command + ' does not take a command after --.'
    : command + ' does not take --' + flagOf(key) + '.';

/** What `--flag` accepts, or undefined when no plain wording is kept for it. noise counts rounds differently. */
export function accepts(flag: string, command?: string) {
  const key =
    flag === 'rounds' ? (command === 'noise' ? 'noiseRounds' : 'rounds') : (schemaNames[flag] ?? flag);
  return takes[key];
}

/** `scale` takes no `--quick`: one sentence for an option a command does not have. */
export const unsupported = (command: string, key: string) =>
  command + ' does not take --' + flagOf(key) + '.';

const either = (values: unknown[]) =>
  values.length > 1 ? values.slice(0, -1).join(', ') + ' or ' + values.at(-1) : String(values[0]);
// One sentence for one refused option, with the option as it is typed and never a path into the
// option schema: `--sizes.2` or `--profile: Invalid option` say nothing to the person who typed it.
function optionProblem(i: { path: PropertyKey[]; message: string; code?: string; values?: unknown }) {
  if (!i.path.length) return i.message;
  const key = String(i.path[0]);
  // A rule written for this option already names it and says what to type.
  if (i.message.includes('--' + flagOf(key))) return i.message;
  const flag = positional[key] ?? '--' + flagOf(key);
  if (takes[key]) return flag + ' must be ' + takes[key] + '.';
  // One of a few words.
  if (i.code === 'invalid_value' && Array.isArray(i.values) && i.values.length)
    return flag + ' must be ' + either(i.values) + '.';
  return flag + ': ' + i.message;
}

/** The line that says where to read more. Names the command the person typed when it has its own help. */
export const helpFor = (command?: string) =>
  command
    ? 'Run fast ' + command + ' --help for the options and examples.'
    : 'Run fast --help to list the commands.';

// A failed command can end in one very long line, and a long argument is repeated in the failure. Neither
// may fill a terminal or the context of the agent that asked. The start and the end say the most.
const longest = 4000;
export const bounded = (text: string) =>
  text.length <= longest
    ? text
    : text.slice(0, 1200) + ' … [' + (text.length - 3600) + ' characters left out] … ' + text.slice(-2400);

/**
 * A message and a hint for a failure. `command` is the command line's own command, when it has one, so the
 * hint points at that command's help and never at another's. An agent that called a tool cannot read the
 * command line's help, so `agent` points it at the tool's own input schema.
 */
export function problem(error: unknown, command?: string, agent = false) {
  if (error instanceof ProblemError) {
    const hint = error.hint ?? verificationHints[error.code];
    return {
      schema: 1,
      code: error.code,
      error: bounded(errorText(error)),
      hint: agent ? forAgent(hint) : hint,
    };
  }
  const e = error as Refused;
  const said = bounded(raw(e, error));
  // The worker starts its sentences in lower case. A command's own name keeps its spelling.
  const message = said
    .replace(/^baseline build failed\.\s*/, 'The build failed: ')
    .replace(/^baseline failed\.\s*/, 'The command failed: ')
    .replace(/^(?:the|cannot|expected|could|no) /, (word) => word[0]!.toUpperCase() + word.slice(1));
  // A refused option is wrong input whatever its sentence says, also one typed without a name.
  const match =
    hinted(said, command, agent) ??
    (e?.issues?.length ? ([/./, 'invalid_input', inputHint(command, agent)] as const) : undefined);
  const words = (text: string) => (agent ? forAgent(text) : text);
  return {
    schema: 1,
    code: match?.[1] ?? 'operation_failed',
    // What a program printed stays as it is. Only this tool's own sentences name its commands and options.
    error: /^The command failed|\n/.test(message) ? message : words(message),
    // A message that already says what to do has an empty hint in its rule.
    hint: match?.[2] ? words(match[2]) : undefined,
  };
}
const modeFlags = ['auto', 'native', 'port'];
// A command as the tool that runs it: `fast history` is fast_status with action "history".
function toolFor(command: string) {
  const owner = mcpAliases.get(command as (typeof commands)[number]);
  return owner ? 'fast_' + owner + ' with action "' + command + '"' : 'fast_' + command;
}
/** Say a sentence written for the command line in the words an agent can use: tools and their fields. */
export function forAgent(text: string) {
  return text
    .replace(/\bfast ([a-z]+)\b/g, (all, name: string) =>
      (commands as readonly string[]).includes(name) ? toolFor(name) : all,
    )
    .replace(
      /(^|[\s(,])--([a-z][a-z-]*)/g,
      (_, before: string, flag: string) =>
        before + (modeFlags.includes(flag) ? 'mode ' + flag : fieldOf(flag)),
    )
    .replace(/a command after --(?=[.,]|$)/g, 'argv');
}
const fieldOf = (flag: string) =>
  schemaNames[flag] ?? flag.replace(/-([a-z])/g, (_, letter: string) => letter.toUpperCase());
type Refused = { issues?: { path: PropertyKey[]; message: string; code?: string; values?: unknown }[] };
const inputHint = (command: string | undefined, agent: boolean) =>
  agent ? "Check this tool's input schema for the fields and values it accepts." : helpFor(command);
function raw(e: Refused, error: unknown) {
  return e?.issues?.length
    ? // One sentence an option, however many of its values are wrong: `--sizes 0,-1` is one mistake.
      [...new Set(e.issues.map(optionProblem))].join('\n')
    : errorText(error);
}
function hinted(message: string, command: string | undefined, agent: boolean) {
  // Windows stops cmd.exe from searching the current folder when this variable exists, with any value.
  const hidesCurrentFolder =
    process.platform === 'win32' && process.env.NoDefaultCurrentDirectoryInExePath !== undefined;
  const rules: [RegExp, string, string][] = [
    [
      /^(?:baseline |target |unstable or unavailable original: without the edit, )?build failed\./i,
      'build_failed',
      verificationHints.build_failed,
    ],
    [
      /^Change workload or checks by starting a new scan/,
      'invalid_input',
      'Resume with --session and trial options only. For new inputs, use fast scan without --session.',
    ],
    [
      /^(?:oldText was not found|Ambiguous oldText|Trial file changed while editing)/,
      'invalid_input',
      'Read the draft with fast context --session ID --attempt ID --lines 1:30 and --focus FILE. Match one unique passage.',
    ],
    [
      /^Choose application source files outside workloads, tests and checks \(/,
      'invalid_input',
      'Reuse the session. Edit application code called by the workload. Leave the driver, tests and checks unchanged.',
    ],
    [
      /^Choose one of the prepared source files/,
      'invalid_input',
      'Omit --focus to read the main file. To edit another file, include it in fast prepare with --focus or --also.',
    ],
    [
      /^Name both the session and attempt/,
      'invalid_input',
      'Reuse --session and --attempt from fast prepare. Check fast status for saved IDs.',
    ],
    [
      /print a deterministic result|declare output files or state/i,
      'missing_output',
      'Print a stable value such as a file digest, or configure output files or state in fast.toml.',
    ],
    [
      /^Check plan changed after review/i,
      'check_plan_changed',
      'Review the revised plan with fast check --dry-run before using its new hash.',
    ],
    [
      /^(?:Check plan not found|Invalid check |Duplicate check ID|Unknown check ID|Use a regular check plan)/i,
      'check_plan_invalid',
      'Validate fast-checks.json with fast check --dry-run. Add --checks PATH for a different file.',
    ],
    [/cancell?ed|operation was aborted/i, 'cancelled', 'Run fast status to see any saved progress.'],
    [/^No session (?:yet\. Compare|to compare with)/i, 'session_missing', ''],
    [
      /^No session yet/i,
      'session_missing',
      agent
        ? 'Call fast_inspect to find a command to measure, then fast_scan.'
        : 'Measure a command first, e.g. fast scan ' +
          printArg('--') +
          ' node bench.mjs. fast inspect lists what it can measure.',
    ],
    [
      /No session|session belongs|session.json/i,
      'session_missing',
      'Run fast history to list the saved sessions.',
    ],
    [/^Nothing to undo/i, 'trial_missing', 'Run fast history to find the session that was applied.'],
    [
      /^No verified change/i,
      'trial_missing',
      'Run fast status to see the trials and why they did not pass.',
    ],
    [/^No trial|is not the verified change/i, 'trial_missing', ''],
    [/^This change is already applied/i, 'already_applied', ''],
    [/^Git does not know the revision/i, 'revision_missing', ''],
    [
      /^No project folder at/i,
      'invalid_input',
      agent
        ? 'The server was started with a folder that is not there. Start fast mcp again with --cwd set to the project.'
        : '',
    ],
    [
      /No command to measure|--script|workspace package|No script|workload.*required|No workload|unknown workload/i,
      'workload_required',
      agent
        ? 'Call fast_inspect to list workloads and scripts, or pass argv such as ["node","bench.mjs"].'
        : 'Run fast inspect to list workloads and scripts, or pass a command, e.g. fast scan ' +
          printArg('--') +
          ' node bench.mjs.',
    ],
    [/^Put -- before/i, 'invalid_input', ''],
    [
      /^No source files found/i,
      'no_source',
      'Run it from the project folder that holds the code the command runs.',
    ],
    [
      /\n.+ is in your project, but in a repository of its own, so the private copy does not have it\.$/,
      'file_ignored',
      'Run Fast Anything in that repository, or measure a command that does not need it.',
    ],
    [
      /exists in your project and was excluded (?:by (?:\.gitignore|Git ignore rules)|from isolated snapshots)/,
      'excluded_artifact',
      'Check [checks].build in fast.toml and the executable paths used in the private copy.',
    ],
    [
      /\n.+ is in your project, but Git ignores it, so the private copy does not have it\.$/,
      'file_ignored',
      'Create it in the command you measure, or track it in Git if it holds nothing private.',
    ],
    [
      /Cannot find (?:package|module)|ERR_MODULE_NOT_FOUND|Cannot resolve|ModuleNotFoundError/i,
      'dependency_missing',
      'Check installed dependencies and the selected workspace. Run the command once in the project.',
    ],
    [
      /changed since scan|snapshot changed|local changes|modified since/i,
      'snapshot_changed',
      'Your files have been preserved. Start a new scan with the current source.',
    ],
    [
      /^No measured function/i,
      'focus_missing',
      'Read fast status for this session and set --focus to an exact path::function.',
    ],
    [
      /No replayable|No source files|measured path|measured function|unprotected source/i,
      'focus_missing',
      'Use a representative command and a named function, or use --whole with deterministic output.',
    ],
    [
      /^cannot find the program /i,
      'program_missing',
      'Check the spelling and that the program is on PATH, or give its full path.',
    ],
    [
      /compiler|missing native worker|not found on PATH/i,
      'tool_missing',
      'Run fast doctor to check local tools.',
    ],
    [/another.*running|busy|locked/i, 'busy', 'Wait for the running command to finish before retrying.'],
    ...(hidesCurrentFolder
      ? [
          [
            // cmd.exe answers with the name it could not find in quotes, in the language of Windows.
            /expected a successful command|baseline failed\.?\s*['"«]/i,
            'operation_failed',
            'This Windows has NoDefaultCurrentDirectoryInExePath set, so cmd.exe does not look in the current folder. If the command runs a script by name, write .\\name.cmd, not name.cmd.',
          ] as [RegExp, string, string],
        ]
      : []),
    [
      /not inside a Git repository/i,
      'git_required',
      'Run it from a folder that Git tracks, with the commits you want to compare.',
    ],
    [
      /unknown command|--|input|unknown option|unsupported option|takes at most|is on both sides|two different sessions/i,
      'invalid_input',
      inputHint(command, agent),
    ],
  ];
  // What the person's program printed is not about this tool: a -- in it is not one of our options.
  const printed = /^(?:the command|baseline) failed/i.test(message);
  return rules.find(
    ([re, code]) =>
      re.test(message) &&
      (!printed ||
        ['build_failed', 'file_ignored', 'dependency_missing', 'tool_missing', 'operation_failed'].includes(
          code,
        )),
  );
}
