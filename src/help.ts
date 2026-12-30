import { commands, version } from './meta.js';
import { limitFlags } from './limits.js';
import type { Command } from './model.js';
import { printArg } from './commands.js';
import { bold, coral, ivory, muted, width, wrap, columns, logo, plain } from './terminal.js';

type HelpTopic = Command | 'mcp' | 'demo' | 'pr';
type Guide = {
  title: string;
  usage: string;
  examples?: string[];
  impact: 'read' | 'stage' | 'run' | 'apply' | 'undo';
  options?: string[];
};
const selection = ['workload', 'script', 'workspace', 'no-infer', 'test'];
const source = [...selection, 'whole', 'calls', 'inputs', 'profile-command', 'alloc', 'scenario'];
const comparison = [
  ...selection,
  'build',
  'runs',
  'base',
  'head',
  'goal',
  'max-slowdown',
  'max-growth',
  'timeout',
  'scenario',
];
const choice = ['auto', 'native', 'port', 'focus', 'also', 'bundle', 'target', 'strategy'];
const review = ['session', 'attempt'];
const objective = ['goal', 'gain', 'max-slowdown', ...limitFlags];
const timing = ['runs', ...objective];
const pricing = [
  'artifact',
  'downloads',
  'price-per-gb',
  'storage-per-gb',
  'months',
  'currency',
  'max-bytes',
];
const topics: Record<HelpTopic, Guide> = {
  pr: {
    title:
      'Review a trusted pull request using the base branch policy in .github/fast-anything.json. No changes are applied.',
    usage: 'pr (--base REF --head REF | --github) [--dry-run] [--patch FILE] [--markdown]',
    options: ['base', 'head', 'github', 'dry-run', 'patch', 'markdown'],
    examples: [
      'pr --base main --head HEAD --dry-run',
      'pr --base main --head HEAD --patch review.patch',
      'pr --github --markdown',
    ],
    impact: 'run',
  },
  check: {
    title: 'Run project checks for size, resource limits, memory growth and Git regressions',
    usage: 'check [--dry-run] [--checks FILE] [--only ID] [--plan-hash SHA256]',
    options: ['checks', 'only', 'dry-run', 'plan-hash'],
    examples: ['check --dry-run', 'check --only startup', 'check --checks ci/performance.json --compact'],
    impact: 'run',
  },
  demo: {
    title: 'Try a bundled example in a copy. The memory leak example deliberately reports growth.',
    usage: 'demo [memory|speed|cpu|leaks|resources|matrix]',
    examples: ['demo', 'demo leaks', 'demo cpu', 'demo matrix'],
    impact: 'run',
  },
  inspect: {
    title: 'Find workloads and checks without running project code',
    usage: 'inspect [--cwd PATH]',
    impact: 'read',
  },
  init: {
    title: 'Save a reusable workload in a new fast.toml',
    usage: 'init [--script NAME | -- COMMAND ...]',
    options: selection,
    impact: 'stage',
    examples: ['init --script bench --workspace @store/report', 'init -- python main.py'],
  },
  scan: {
    title: 'Measure a command and find where the time goes',
    usage: 'scan [--script NAME | --workload NAME | -- COMMAND ...]',
    options: [...source, 'quick', 'focus'],
    impact: 'run',
    examples: [
      'scan --quick -- node bench.mjs',
      'scan --script bench',
      'scan -- go run ./cmd/report',
      'scan -- cargo run --release --bin report -- --bench',
      'scan --inputs cases.json --focus src/main.ml -- ./catalog',
    ],
  },
  scale: {
    title: 'Run a command at several input sizes and see which function takes over as the data grows',
    usage: 'scale --sizes N,N,N[,N...] -- COMMAND ... "{n}" ...',
    options: ['sizes', 'no-infer'],
    impact: 'run',
    examples: [
      'scale --sizes 4000,8000,16000,32000 -- node bench.mjs "{n}"',
      'scale --sizes 5000,10000,20000,40000 --compact -- python report.py --rows "{n}"',
    ],
  },
  context: {
    title: 'Explain a saved hotspot, its callers, dependencies and checks',
    usage:
      'context [--session ID] [--focus FILE::FUNCTION | --attempt ID [--lines START:END [--focus FILE]]]',
    options: [...review, 'focus', 'lines'],
    impact: 'read',
    examples: [
      'context',
      'context --focus src/index.ts::rank --compact',
      'context --session s1 --attempt a1 --lines 10:25 --focus src/index.ts --compact',
    ],
  },
  plan: {
    title: 'Compare strategies for a measured function',
    usage: 'plan [--session ID] [--goal NAME] [--native | --port | --target NAME]',
    impact: 'read',
    options: ['session', ...choice, ...objective, 'agent'],
    examples: [
      'plan --native',
      'plan --goal memory --max-slowdown 3',
      'plan --port --focus src/index.ts::rank',
    ],
  },
  go: {
    title: 'Try optimizations and check the result in a project copy',
    usage: 'go [--session ID | --script NAME | -- COMMAND ...]',
    impact: 'run',
    options: ['session', ...choice, ...source, ...timing, 'limit', 'agent', 'rounds', 'budget'],
    examples: [
      'go --native --script bench',
      'go --native -- python app.py',
      'go --session ID --auto',
      'go --bundle --script bench',
    ],
  },
  size: {
    title: 'Measure a build, check duplicates and estimate costs without running code',
    usage: 'size --artifact PATH [--compare PREVIOUS] [--max-bytes N]',
    options: [...pricing, 'compare'],
    impact: 'read',
    examples: [
      'size --artifact dist',
      'size --artifact out/app.zip --compare prior/app.zip --max-bytes 50000000',
      'size --artifact dist --downloads 50000 --price-per-gb 0.05 --currency EUR',
    ],
  },
  optimize: {
    title:
      'Try built-in changes within a time budget. A needs-edit draft requires editing and verification.',
    usage:
      'optimize [--autonomous] [--goal speed|balanced|memory|cpu|gpu|vram] [--objectives speed,memory] [--budget 5m] [-- COMMAND ...] | optimize --goal size|cost --artifact PATH',
    options: [
      ...pricing,
      'delivery',
      'baseline-delivery',
      'session',
      ...choice,
      ...source,
      ...timing,
      'quick',
      'deep',
      'autonomous',
      'confirm',
      'objectives',
      'no-memory',
      'checks',
      'plan-hash',
      'budget',
      'limit',
      'agent',
      'rounds',
    ],
    impact: 'run',
    examples: [
      'optimize --autonomous --objectives speed,memory --script bench',
      'optimize --checks fast-checks.json --plan-hash HASH --workload invoices',
      'optimize --deep --confirm --budget 5m --script bench',
      'optimize --max-memory 512MiB --max-cpu 2s --script bench',
      'optimize --goal memory --max-slowdown 3 -- node report.mjs',
      'optimize --goal cpu --workload invoices',
      'optimize --goal vram --whole',
      'optimize --goal size --artifact build/app.zip',
      'optimize --goal size --artifact dist --delivery brotli --baseline-delivery gzip',
      'optimize --goal cost --artifact dist --delivery brotli --downloads 10000 --price-per-gb 0.05 --currency EUR',
      'optimize --session ID --goal balanced',
      'optimize --budget 90s -- python report.py',
    ],
  },
  resources: {
    title: 'Measure time, CPU, peak memory, I/O and available process GPU counters in a copy',
    usage: 'resources [--runs 5] [--script NAME | --workload NAME | --scenario PATH | -- COMMAND ...]',
    options: ['runs', 'script', 'workspace', 'no-infer', 'workload', 'scenario', ...limitFlags],
    examples: [
      'resources',
      'resources --max-time 1.5s --max-memory 512MiB -- python report.py',
      'resources --scenario fast-service.json',
    ],
    impact: 'run',
  },
  noise: {
    title: 'Find out how steady a command is and which gains can be proven on this machine',
    usage:
      'noise [--rounds 21] [--budget 90] [--session ID | --script NAME | --workload NAME | -- COMMAND ...]',
    options: ['rounds', 'budget', 'session', 'script', 'workspace', 'no-infer', 'workload'],
    examples: [
      'noise',
      'noise --rounds 12 -- python report.py',
      'noise --budget 60 --script bench',
      'noise --session ID',
    ],
    impact: 'run',
  },
  leaks: {
    title: 'Check a Node or Python function or a local server for memory growth in two fresh copies',
    usage: 'leaks [--focus FILE::FUNCTION --inputs PATH | --scenario PATH [--resident]] [--timeout 120]',
    options: ['focus', 'inputs', 'scenario', 'timeout', 'resident'],
    examples: [
      'leaks',
      'leaks --focus app.mjs::processRequest --inputs cases.json',
      'leaks --scenario fast-service.json --resident',
    ],
    impact: 'run',
  },
  service: {
    title: 'Launch a local HTTP service and measure a repeatable scenario',
    usage: 'service [--scenario fast-service.json]',
    options: ['scenario'],
    examples: ['service', 'service --scenario checks/search.json'],
    impact: 'run',
  },
  guard: {
    title: 'Check the working tree or a Git revision for a performance regression',
    usage: 'guard [--base HEAD] [--head REF] [--max-slowdown 5] [-- COMMAND ...]',
    options: comparison,
    examples: [
      'guard --base HEAD --script bench',
      'guard --goal memory --max-growth 5 -- node report.mjs',
      'guard --base main --head HEAD -- node bench.mjs',
    ],
    impact: 'run',
  },
  investigate: {
    title: 'Find the commit or range of commits that increased time or resource use',
    usage: 'investigate --since REF [--head HEAD] [--steps 12] [-- COMMAND ...]',
    options: [...comparison, 'steps', 'since'],
    examples: [
      'investigate --since v1.2.0 --script bench',
      'investigate --since v1.2.0 --goal cpu --script bench',
      'investigate --since HEAD~10 -- python report.py',
    ],
    impact: 'run',
  },
  studio: {
    title: 'Build a local interactive dashboard of recent scans, trials and results',
    usage: 'studio [--cwd PATH]',
    impact: 'stage',
  },
  prepare: {
    title: 'Create an editable copy and a task brief',
    usage: 'prepare [--session ID] [--focus FILE::FUNCTION]',
    options: ['session', ...choice, ...objective],
    impact: 'stage',
    examples: ['prepare --native', 'prepare --target zig'],
  },
  verify: {
    title: 'Test the edited copy and measure it against the original',
    usage: 'verify --session ID [--attempt ID | --whole --edits JSON] [--budget SECONDS] [--confirm]',
    options: [...review, ...timing, 'build', 'edits', 'whole', 'budget', 'confirm'],
    impact: 'run',
    examples: [
      'verify --attempt a1 --runs 9',
      'verify --attempt a1 --goal memory --max-slowdown 3',
      'verify --session s1 --attempt a1 --edits ' +
        printArg('[{"file":"main.py","oldText":"len(list(range(n)))","newText":"len(range(n))"}]'),
    ],
  },
  status: {
    title: 'See the latest measurement, result and next step',
    usage: 'status [--session ID]',
    options: ['session'],
    impact: 'read',
  },
  history: { title: 'List previous sessions for this project', usage: 'history', impact: 'read' },
  compare: {
    title: 'Compare two saved scans of one command and see which functions moved',
    usage: 'compare [BEFORE[,MORE]] [AFTER[,MORE]] [--force]',
    options: ['force'],
    impact: 'read',
    examples: [
      'compare',
      'compare BEFORE_ID',
      'compare BEFORE_ID AFTER_ID --details',
      'compare ID1,ID2,ID3 ID4,ID5,ID6',
    ],
  },
  diff: {
    title: 'Review a saved patch or inspect a trial in progress',
    usage: 'diff [--session ID] [--attempt ID]',
    options: review,
    impact: 'read',
  },
  report: {
    title: 'Generate an offline HTML and Markdown comparison',
    usage: 'report [--session ID] [--profile folded|speedscope]',
    options: ['session', 'profile'],
    impact: 'stage',
    examples: ['report', 'report --profile speedscope', 'report --session ID --profile folded'],
  },
  apply: {
    title: 'Apply a verified winner after reviewing its diff',
    usage: 'apply [--session ID] [--attempt ID]',
    options: review,
    impact: 'apply',
  },
  undo: {
    title: 'Restore files changed by a previous application',
    usage: 'undo [--session ID]',
    options: ['session'],
    impact: 'undo',
  },
  doctor: { title: 'Check local runtimes, compilers and worker versions', usage: 'doctor', impact: 'run' },
  languages: {
    title: 'Inspect language support and tools on PATH',
    usage: 'languages [--language NAME]',
    options: ['language'],
    impact: 'read',
    examples: ['languages --language rust', 'languages --language .cs', 'languages --details'],
  },
  mcp: {
    title: 'Start an MCP server over standard input and output',
    usage: 'mcp [--cwd PATH] [--config json|toml | --legacy-tools]',
    options: ['config', 'legacy-tools'],
    impact: 'run',
    examples: [
      'mcp --cwd ./project',
      'mcp --legacy-tools --cwd ./project',
      'mcp --config json --cwd ./project',
      'mcp --config toml --cwd ./project',
    ],
  },
};
const descriptions: Record<string, string> = {
  confirm: 'Require a fresh second check of the selected patch for this and future winners in the session.',
  autonomous:
    'Try up to six local changes by default. Split rejected groups and prepare an editable draft if time allows. Never applies changes.',
  'objectives LIST': 'Compare 2–5 metrics. The first must improve. Choose speed, memory, cpu, gpu or vram.',
  'no-memory': 'Ignore past local results and exclude this search from future rankings.',
  'legacy-tools':
    'Advertise all 24 original tool names. By default, clients see 15 tools with related actions grouped.',
  github: 'Use an owner-triggered pull request event in the same private repository',
  markdown: 'Print a GitHub job summary without project logs or source code',
  'patch FILE': 'Save a verified patch to a new file, relative to the calling directory',
  'checks FILE': 'Project-relative plan file. For optimize, also pass --plan-hash from check --dry-run.',
  'only ID': 'Select one named check. The complete plan is validated first.',
  'dry-run': 'List the checks and review what would run without launching any project code.',
  'plan-hash SHA256': 'Refuse to run if the plan file changed after review.',
  'scenario PATH':
    'Run a trusted local service scenario, in place for service or in copies for comparisons',
  'base REF': 'Reference commit. Defaults to HEAD for guard',
  'since REF': 'Known good revision for investigate, an alias for --base',
  'head REF': 'Candidate revision. Default working tree for guard, HEAD for investigate',
  'steps N': 'At most 1–32 comparisons, including the tip. Default 12',
  'timeout SECONDS': 'Seconds per workload run or total for leaks, 1–3600',
  'max-slowdown PERCENT': 'Allowed slowdown, e.g. 5 for 5 percent',
  'max-growth PERCENT': 'Allowed increase of the selected resource in a Git comparison. Default 5%.',
  'max-time DURATION':
    'Elapsed limit for each measured run, e.g. 900ms. A limit breach or missing reading blocks a pass.',
  'max-memory SIZE': 'Peak memory per run. Use B, KB, MB, GB, TB or binary units such as MiB and GiB.',
  'max-cpu DURATION': 'CPU time for each run, e.g. 2s. CPU time across threads can exceed elapsed time.',
  'max-gpu DURATION': 'Sampled GPU engine time per run, e.g. 100ms. Requires complete readings.',
  'max-vram SIZE': 'Sampled peak video memory for each run, e.g. 2GiB. Requires complete readings.',
  'max-read SIZE': 'Read I/O counter per run, e.g. 10MB. Counter scope depends on the OS.',
  'max-write SIZE': 'Write I/O counter per run, e.g. 4MiB. Counter scope depends on the OS.',
  resident: 'Sample process memory for a directly launched server. Includes caches. Use with --scenario.',
  'budget DURATION': 'Total time for optimization, e.g. 90s or 5m. Default 5m, up to 24h',
  'goal NAME': 'Speed (default), balanced, or reduce memory, cpu, gpu or vram within 5% elapsed slowdown',
  'artifact PATH':
    'A build file or directory inside this project. No command runs. Verified outputs stay in a private folder.',
  'compare PREVIOUS':
    'Compare sizes with a previous build. For two directories, show which files grew or shrank.',
  'delivery NAME':
    'Stage gzip or brotli copies of web assets. By default compare to uncompressed downloads, including extra storage.',
  'baseline-delivery gzip':
    'Compare Brotli to gzip level 9 on demand. Only stage files that beat their existing transfer size.',
  'downloads N': 'Number of full transfers during the period. Use with --price-per-gb.',
  'price-per-gb RATE': 'Your delivery rate for one decimal GB (1,000,000,000 bytes).',
  'storage-per-gb RATE': 'Your rate for storing one decimal GB for one month.',
  'months N': 'Storage period in months. Default 1. Download count covers the full period.',
  'currency CODE': 'Three-letter unit for your own prices, such as EUR. No conversion.',
  'max-bytes N':
    'Fail with exit 3 above the logical byte limit. In delivery mode this limits transferred bytes.',
  deep: 'Explore more functions and combinations. Default 6 trials instead of 3',
  'script NAME': 'Run a package.json script, for example bench',
  'workspace NAME': 'Select a package by name or folder',
  'no-infer': 'Skip automatic build, type-check, test and loader detection',
  'workload NAME': 'Choose a command saved in fast.toml',
  'test JSON': 'Override project tests with a JSON array of arguments',
  quick: 'Map sampled files and skip argument counts for a faster JS, TS or Python scan',
  'sizes LIST':
    '3–8 input sizes, e.g. 2000,4000,8000. Each replaces {n} in the command. Write it in quotes ("{n}"): PowerShell turns a bare {n} into a script block. The largest size must be at least 4 times the smallest.',
  calls: 'Require function replay. Use an automatic probe or launch a trusted fast-replay.json driver.',
  'inputs FILE':
    'Run one command per stdin case. Supply a JSON array of 1–16 strings, --focus and a command after --.',
  'language NAME': 'Show support for one language name, filename or extension.',
  whole: 'Skip function timing and replay. Omit for profiling. Use --focus FILE to select a source file.',
  'profile-command JSON': 'Supply an external profiler as a JSON argument array',
  auto: 'Consider same-language changes and suitable ports',
  native: 'Keep the current project language',
  port: 'Rank other languages for the measured function',
  'target NAME': 'Limit porting to one language',
  'focus FILE::FN': 'Choose a function or a file for a whole-command trial',
  'also FILE::FN':
    'Include another measured function, or use --also FILE with --whole. Repeat up to 7 times',
  bundle: 'Test up to 3 local edits together on measured functions',
  'strategy NAME': 'Choose one strategy ID from plan',
  'agent PROGRAM': 'Ask a local editor to rank or edit a trial',
  'rounds N': 'Allow 1–4 editing rounds per strategy',
  'limit N': 'Try at most N strategies, default 3',
  alloc: 'Sample allocations where supported',
  'runs N': 'Use exactly N timed runs per side, 3–100. Default 7, extended once to 21 when close',
  'gain PERCENT': 'Require at least this much gain, e.g. 5',
  'build JSON': 'Build a port or both Git revisions with a JSON array of arguments',
  'session ID': 'Resume a saved measurement',
  'attempt ID': 'Choose a particular trial',
  'lines START:END':
    'Read up to 100 lines from the trial, starting at 1 and including both ends. Requires --session and --attempt. Use --focus FILE for a bundle.',
  'edits JSON':
    'Replace unique text in a private copy. Pass a JSON array of {file, oldText, newText} with --session and either --attempt or --whole.',
  force: 'Compare two sessions even when they measured different commands',
  'profile FORMAT':
    'Also write the saved stacks next to the report. folded is collapsed stack text, speedscope is a JSON file',
  'config FORMAT': 'Print client configuration with local paths, json or toml',
  'cwd PATH': 'Use this project folder',
  details: 'Show extra measurements and diagnostics',
  json: 'Print one machine-readable object without progress',
  compact: 'Print a smaller JSON response for agents',
};
const shared = ['cwd', 'details', 'json', 'compact'];
export function helpData(topic?: string) {
  const name = topic as HelpTopic;
  if (!topic)
    return {
      schema: 1,
      version,
      commands: [...commands, 'demo', 'mcp', 'pr'],
      topics,
      flags: descriptions,
      exitCodes: {
        0: 'success',
        1: 'input or runtime error',
        3: 'no verified winner, regression, mismatch or more evidence needed',
        130: 'cancelled',
      },
    };
  if (!Object.hasOwn(topics, name)) throw new Error('Unknown command ' + topic + '.');
  const spec = topics[name];
  const options = Object.fromEntries(
    Object.entries(descriptions).filter(([id]) =>
      // demo runs in its own copy of a bundled example and refuses a project folder
      [...(spec.options ?? []), ...shared.filter((id) => name !== 'demo' || id !== 'cwd')].includes(
        id.split(' ')[0]!,
      ),
    ),
  );
  if (name === 'pr') {
    options['base REF'] = 'Target branch. Read the policy here and compare from the common ancestor';
    options['head REF'] = 'Submitted revision. Only committed changes are reviewed';
    options['dry-run'] = 'Show the pinned revisions, scope and limits without running project code';
  }
  if (name === 'leaks') {
    options['inputs FILE'] = 'JSON file of 1–16 distinct arrays of function arguments, such as [[1], [2]].';
    options['focus FILE::FN'] = 'Choose a function in a Node or Python module and provide --inputs.';
    options['scenario PATH'] = 'Start the server in two fresh copies. Other runtimes use process counters.';
  }
  if (name === 'guard' || name === 'investigate')
    options['goal NAME'] = 'Always check elapsed time. Optionally add memory, cpu, gpu or vram.';
  if (name === 'resources') options['runs N'] = 'Repeat the workload 3–100 times and report median use.';
  if (name === 'verify' || name === 'go')
    options['budget DURATION'] =
      'Stop after this duration, e.g. 90s. On verify, adapts the run count unless explicitly supplied.';
  if (name === 'verify')
    options.whole = 'Start a new file-scoped trial with --session and --edits. Compare the entire command.';
  if (name === 'noise') {
    options['session ID'] = 'Time the command a saved session measured. History lists the IDs';
    options['rounds N'] = 'Rounds of three runs, 8–40. Default 21, so 63 runs';
    options['budget DURATION'] =
      'Most time to spend running the command, e.g. 90 or 2m. Default 90 s. Lowers the rounds, never below 8';
  }
  if (name === 'optimize') {
    options['checks FILE'] =
      'After check --dry-run, require every reviewed check to pass on a clean copy. Requires --plan-hash.';
    options['plan-hash SHA256'] = 'Use the exact hash returned by check --dry-run together with --checks.';
    options['goal NAME'] +=
      '. For a built artifact choose size or cost and supply --artifact instead of a command.';
  }
  return { schema: 1, version, command: name, ...spec, flags: options };
}
export function helpText(topic?: string) {
  const info = helpData(topic);
  const w = width();
  const lines: string[] = [];
  const paragraph = (text: string, indent = 2, color = ivory) => {
    for (const part of wrap(text, w - indent - 2)) lines.push(' '.repeat(indent) + color(part));
  };
  const title = (label: string) => lines.push('', '  ' + bold(label));
  const pair = (label: string, text: string, at: number, paint = ivory) => {
    const prefix = '  ' + paint(label);
    if (w < at + 24 || columns(prefix) >= at - 1) {
      lines.push(prefix);
      paragraph(text, 4, muted);
    } else {
      const body = wrap(text, w - at - 2);
      lines.push(prefix + ' '.repeat(at - columns(prefix)) + muted(body.shift() ?? ''));
      for (const row of body) lines.push(' '.repeat(at) + muted(row));
    }
  };
  if (!('usage' in info)) {
    title('Start here');
    pair('fast', 'Open the guided menu', 29, coral);
    pair('fast demo', 'Try a built-in example', 29);
    pair('fast inspect', 'Find commands in this project', 29);
    title('Common tasks');
    for (const [name, description] of [
      ['scan', 'Measure a command and find where the time goes'],
      ['check', 'Run the project’s saved limits and regression checks'],
      ['resources', 'Measure CPU, memory, I/O and GPU where available'],
      ['leaks', 'Check whether memory keeps growing'],
      ['scale', 'See which function takes over as the input grows'],
      ['size', 'Compare builds and estimate download or storage cost'],
      ['optimize', 'Try changes in a copy and verify the result'],
      ['guard', 'Compare a change with a Git revision'],
      ['pr', 'Review a pull request and offer a verified patch'],
      ['studio', 'Build an offline dashboard'],
    ] as const)
      pair(name, description, 16, coral);
    title('Examples');
    paragraph('fast optimize --goal memory --script bench', 4);
    paragraph('fast size --artifact dist --compare previous', 4);
    paragraph('fast scan ' + printArg('--') + ' python app.py', 4);
    title('All commands');
    for (const [name, group] of [
      ['Measure', 'inspect  init  scan  scale  context  plan'],
      ['Optimize', 'optimize  go  prepare  verify'],
      ['Monitor', 'check  size  resources  noise  leaks  service  guard  investigate'],
      ['Review', 'pr  studio  status  history  compare  report  diff  apply  undo'],
      ['Setup', 'doctor  languages  demo  mcp'],
    ] as const)
      pair(name, group, 16);
    lines.push('');
    pair('Help', 'fast <command> --help', 16);
    pair('Agents', '--json, --compact or fast mcp', 16);
  } else {
    paragraph(info.title);
    title('Usage');
    paragraph('fast ' + info.usage, 4, coral);
    if (info.examples?.length) {
      title('Examples');
      for (const s of info.examples) paragraph('fast ' + s, 4);
    }
    title('Options');
    const entries = Object.entries(info.flags);
    const at = Math.min(32, Math.max(...entries.map(([key]) => columns(key) + 7)));
    for (const [key, explanation] of entries) pair('--' + key, explanation, at, coral);
    if (info.impact === 'run') {
      lines.push('');
      paragraph('Project commands can execute code. Use trusted projects.', 2, muted);
    }
  }
  return lines.join('\n') + '\n';
}
// The help page as the terminal shows it. It lives here, away from the result views, so that --help
// and --version do not load them.
export const help = (topic?: string) =>
  logo(topic ? 'Help  /  ' + plain(topic) : undefined, !topic) + helpText(topic);
