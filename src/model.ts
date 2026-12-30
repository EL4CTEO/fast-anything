import { z } from 'zod';
import { commands, idPattern, modes } from './meta.js';
import type { artifactNames, checkNames, searchNames } from './meta.js';
import { noiseLimits } from './noise-report.js';
export { commands, version, symbolId, modes } from './meta.js';
export type Command = (typeof commands)[number];
export const idSchema = z.string().regex(idPattern, 'Use an ID as history or status shows it.');
// One session ID, or up to 16 separated by commas: scans of one side that compare adds up.
const idList = z.string().regex(/^[a-z0-9-]{1,48}(,[a-z0-9-]{1,48}){0,15}$/);
export const runtimeGoal = z.enum(['speed', 'memory', 'cpu', 'gpu', 'vram', 'balanced']);
export const rankingAxis = runtimeGoal.exclude(['balanced']);
export const searchFields = {
  confirm: z
    .boolean()
    .optional()
    .describe('Recheck every winner in this session with fresh runs and tests.'),
  autonomous: z.boolean().optional().describe('Try local edits or return a draft. Never applies.'),
  noMemory: z.boolean().optional().describe('Ignore project history when ranking trials.'),
  objectives: z
    .array(rankingAxis)
    .min(2)
    .max(5)
    .refine((items) => new Set(items).size === items.length, 'Choose distinct objectives.')
    .optional()
    .describe('Rank verified edits. First goal required.'),
} satisfies Record<(typeof searchNames)[number], z.ZodType>;
export type RuntimeGoal = z.infer<typeof runtimeGoal>;
const artifactPath = z
  .string()
  .min(1)
  .max(2048)
  .regex(/^[^\x00-\x1f\x7f]+$/);
const unitPrice = z.number().finite().min(0).max(1e6);
const durationLimit = z.string().max(32).optional().describe('Per-run cap in ms or s.');
const byteLimit = z.string().max(32).optional().describe('Per-run cap, e.g. 512MiB.');
export const capFields = {
  maxTime: durationLimit,
  maxMemory: byteLimit,
  maxCpu: durationLimit,
  maxGpu: durationLimit,
  maxVram: byteLimit,
  maxRead: byteLimit,
  maxWrite: byteLimit,
};
export const artifactFields = {
  artifact: artifactPath.optional(),
  compare: artifactPath.optional(),
  delivery: z.enum(['gzip', 'brotli']).optional(),
  baselineDelivery: z
    .literal('gzip')
    .optional()
    .describe('Brotli baseline on the same files, verified on-demand gzip level 9.'),
  downloads: z.number().int().positive().max(1e12).optional(),
  pricePerGb: unitPrice.optional(),
  storagePerGb: unitPrice.optional(),
  months: z.number().int().positive().max(1200).optional(),
  currency: z
    .string()
    .regex(/^[a-zA-Z]{3}$/)
    .transform((s) => s.toUpperCase())
    .optional(),
  maxBytes: z.number().int().nonnegative().optional(),
} satisfies Record<(typeof artifactNames)[number], z.ZodType>;
export const checkFields = {
  checks: artifactPath.optional().describe('Check plan path (default fast-checks.json).'),
  only: z
    .string()
    .regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$/)
    .optional()
    .describe('Run just this check ID.'),
  dryRun: z.boolean().optional().describe('Validate without executing project commands.'),
  planHash: z
    .string()
    .regex(/^[a-f0-9]{64}$/)
    .optional()
    .describe('SHA-256 of the reviewed plan.'),
} satisfies Record<(typeof checkNames)[number], z.ZodType>;
export const options = z.strictObject({
  ...searchFields,
  ...artifactFields,
  ...capFields,
  ...checkFields,
  session: idSchema.optional().describe('Session ID (default latest).'),
  attempt: idSchema.optional().describe('Trial ID like a1.'),
  edits: z
    .array(
      z.strictObject({
        file: z.string().min(1).max(4096),
        oldText: z.string().min(1).max(500000),
        newText: z.string().max(500000),
      }),
    )
    .min(1)
    .max(64)
    .optional()
    .describe('Each oldText must match exactly once in the private draft.'),
  lines: z
    .string()
    .regex(/^[1-9]\d{0,6}:[1-9]\d{0,6}$/)
    .optional()
    .describe(
      'Draft START:END (1-based, max 100). Requires session and attempt. Focus defaults to main file. Use exact prepared paths.',
    ),
  before: idList.optional().describe('Earlier session ID for compare. Commas add up several scans.'),
  after: idList.optional().describe('Later session ID for compare. Commas add up several scans.'),
  force: z.boolean().optional().describe('Compare sessions that measured different commands.'),
  profile: z.enum(['folded', 'speedscope']).optional().describe('Export recorded stacks in this format.'),
  workload: z.string().min(1).optional().describe('Name in fast.toml.'),
  script: z.string().min(1).optional().describe('Name in package.json.'),
  workspace: z.string().min(1).optional().describe('Package or folder for script.'),
  noInfer: z.boolean().optional().describe('Skip inferred builds, typechecks and tests.'),
  argv: z.array(z.string()).optional().describe('No shell. Example ["node","bench.mjs"].'),
  whole: z
    .boolean()
    .optional()
    .describe('Skip function timing and replay. Omit for profiling. Select file with focus.'),
  calls: z.boolean().optional().describe('Require replay of recorded calls.'),
  language: z.string().trim().min(1).max(256).optional(),
  inputs: z.string().min(1).max(1000).optional(),
  profileCommand: z.array(z.string()).min(1).optional(),
  test: z.array(z.string()).optional(),
  mode: z.enum(modes).optional(),
  target: z
    .string()
    .regex(/^[a-z][a-z0-9+-]*$/)
    .optional(),
  focus: z.string().min(1).optional().describe('path::function or file if no function was timed.'),
  also: z
    .array(z.string().min(1))
    .min(1)
    .max(7)
    .optional()
    .describe('Other measured functions or, with whole, source files.'),
  bundle: z.boolean().optional(),
  runs: z.number().int().min(3).max(100).optional().describe('Exact timed runs per side.'),
  gain: z.number().min(0).lt(1).optional().describe('Minimum gain (0.05 = 5%).'),
  agent: z.string().min(1).optional(),
  rounds: z.number().int().min(1).max(4).optional(),
  // For noise. A round is three timed runs. (`rounds` counts editing rounds, and tops out at 4.)
  noiseRounds: z.number().int().min(noiseLimits.minRounds).max(noiseLimits.maxRounds).optional(),
  strategy: z.string().optional().describe('ID from fast_plan.'),
  alloc: z.boolean().optional(),
  quick: z.boolean().optional(),
  deep: z.boolean().optional(),
  budget: z.number().int().min(1).max(86400).optional(),
  goal: z.enum([...runtimeGoal.options, 'size', 'cost']).optional(),
  scenario: z.string().min(1).optional(),
  base: z.string().min(1).optional(),
  head: z.string().min(1).optional(),
  slowdown: z.number().finite().min(0).optional(),
  growth: z.number().finite().min(0).optional(),
  resident: z.boolean().optional(),
  steps: z.number().int().min(1).max(32).optional(),
  timeout: z.number().int().min(1).max(3600).optional(),
  build: z.array(z.string()).optional(),
  limit: z.number().int().min(1).max(10).optional(),
  // For scale: 3 to 8 positive whole numbers. The rest (distinct, the largest at least 4 times the
  // smallest) is checked before anything runs.
  sizes: z
    .array(
      z
        .number()
        .int('Use positive whole numbers for --sizes, e.g. 2000,4000,8000.')
        .min(1, 'Use positive whole numbers for --sizes, e.g. 2000,4000,8000.'),
    )
    .min(3, 'Give at least 3 different sizes with --sizes, e.g. 2000,4000,8000.')
    .max(8, 'Give at most 8 sizes with --sizes.')
    .optional(),
});
export type Options = z.infer<typeof options>;
export type Mode = (typeof modes)[number];
export type SymbolRef = { file: string; name: string; line: number };
export type Rewrite = { id: string; title: string; strategy: string; line: number; reason: string };
export type Hot = {
  sampled?: boolean;
  rewrites?: Rewrite[];
  // Edits that save memory and may cost time: offered for the memory goal only.
  lean?: Rewrite[];
  runtime?: SymbolRef;
  mapping?: 'sourcemap' | 'tsconfig';
  symbol: SymbolRef;
  self: number;
  total: number;
  // Seconds in the function and in what it called outside the project (built-ins, the runtime,
  // libraries), up to the next project function. Absent in scans from before 5.0 and for
  // languages whose profiler reports own time only.
  charged?: number;
  share: number;
  // The lines most of the function's time goes to, heaviest first, with the part of the run spent
  // there or in the call made there. Absent where the profiler cannot tell lines apart.
  lines?: [line: number, share: number][];
  calls: number | null;
  distinct: number | null;
  // Fingerprinted calls before a census limit. This subset cannot qualify a cache rewrite.
  inputPrefix?: { calls: number; distinct: number };
  pure: boolean;
  known: boolean;
  // The programs the function waited for, without their arguments.
  waits?: { command: string; seconds: number; count: number; profiled?: boolean }[];
};
export type Link = { symbol: SymbolRef; seconds: number };
export type Facts = {
  endLine: number;
  parameters: string[];
  async: boolean;
  generator: boolean;
  effects: string[];
  patterns: { kind: string; line: number }[];
  imports: { module: string; file: string | null }[];
  sites: { name: string; target: string | null; line: number; loopDepth: number; awaited: boolean }[];
  callers: Link[];
  callees: Link[];
  io: {
    kind: string;
    line: number | null;
    count: number;
    seconds: number;
    distinct: number | null;
    command?: string;
  }[];
  allocation: { bytes: number; count: number } | null;
};
/** A line of a function, the part of the run spent there or in the call it makes, and its text. */
export type HotLine = {
  line: number;
  share: number;
  call?: string;
  calls?: string[];
  loopDepth?: number;
  code?: string;
};
export type Opportunity = {
  lines?: HotLine[];
  operation?: {
    profileShare: number;
    callee: SymbolRef;
    calleeShare: number;
    site?: { line: number; loopDepth: number };
    experiment: string;
    validation: string;
  };
  focus: SymbolRef;
  kind: string;
  share: number;
  selfShare: number;
  evidence: string;
  suggestion: string;
  caution: string;
  rewrite?: Rewrite;
};
export type FocusContext = {
  level: Scan['level'];
  quick: boolean;
  opportunity: Opportunity;
  measured: { self: number; total: number; calls: number | null; distinct: number | null } | null;
  runtime?: SymbolRef;
  facts?: Facts;
  checks: string[];
  constraints: string[];
  alternatives: Opportunity[];
};
export type Issue = {
  blockers?: string[];
  locations?: { file: string; line: number; end_line: number; note: string }[];
  id: string;
  kind: string;
  title: string;
  targets: SymbolRef[];
  share: number;
  strategies: string[];
  portable: boolean;
  evidence: { label: string; value: string }[];
  risk: string;
};
export type Scan = {
  verificationCosts?: import('./engine/verification-budget.js').VerificationCosts;
  childProcesses?: {
    command: string;
    seconds: number;
    count: number;
    profiled: boolean;
    durationBasis?: 'process';
    site?: SymbolRef;
    line?: number;
    cpuSeconds?: number;
    cpuCount?: number;
    image?: string;
    nativeSamples?: number;
    nativeFunctions?: { name: string; file?: string; line?: number; samples: number }[];
  }[];
  callReplay?: {
    target: SymbolRef;
    adapter: string;
    recorded: number;
    provided: number;
    distinct: number;
    observedSeconds?: number;
  };
  index?: {
    parsed: number;
    reused: number;
    removed: number;
    seconds: number;
    cache: 'cold' | 'warm' | 'rebuilt' | 'unavailable';
  };
  phases?: { snapshotMs: number; workerMs: number; analysisMs: number };
  quick?: boolean;
  stdoutPolicy?: { mode: 'ignore' } | { mode: 'filtered'; patterns: number };
  stdoutChecks?: Partial<Record<'baseline' | 'profile' | 'census', boolean>>;
  checks?: string[];
  links?: Record<string, Facts>;
  opportunities?: Opportunity[];
  // Sampled import lines in the private tree. Inclusive shares may overlap.
  importSites?: { file: string; line: number; module: string; inclusiveShare: number }[];
  // Counts belong to each callee's first calls, not to one caller or the whole run.
  repeatedInputs?: {
    file: string;
    sites: {
      caller: string;
      line: number;
      callee: string;
      selfShare: number;
      firstCalls: number;
      estimatedDistinct: number;
    }[];
  };
  built?: boolean;
  level: 'replay' | 'profile' | 'workload';
  profileArgv?: string[];
  cargoTarget?: { package?: string; manifest?: string; buildHash?: string };
  functions?: unknown[];
  files: number;
  symbols: number;
  languages: string[];
  seconds: number;
  // Time for the separate baseline build. Never part of the measured program.
  buildSeconds?: number;
  // Untimed warmups per checkout for the selected workload. Defaults to zero.
  warmup?: number;
  // Wall time behind self and charged shares. The clean run has its own time in seconds.
  profileSeconds?: number;
  // Seconds between two samples of the profile, as the profiler measured it. Absent when unknown.
  interval?: number;
  // The command starts a program that no build command of the project makes.
  prebuilt?: boolean;
  command: string;
  workload: string;
  probes: number;
  notes: string[];
  issues: Issue[];
  // Where all of the run went, as shares of it. Absent for profilers that only list functions.
  account?: { kind: string; share: number }[];
  /** Installed code the run spends its time in, and the project functions that ask for it. */
  libraries?: { name: string; share: number; callers: { symbol: SymbolRef; share: number }[] }[];
  hot: Hot[];
  flame: [string[], number][];
  ports: boolean;
  tests: boolean;
  runs: number;
  gain: number;
};
export type Choice = {
  rewrite?: Rewrite;
  strategy: string;
  language: string;
  reason: string;
  available: boolean;
  tool?: string;
  kind: 'local' | 'port';
};
export type ExtraTarget = { focus: SymbolRef; runtime?: SymbolRef; rewrite?: Rewrite };
export type Plan = {
  additional?: ExtraTarget[];
  mode: Mode;
  focus: SymbolRef;
  reason: string;
  share: number;
  choices: Choice[];
  warnings: string[];
  advice?: { strategy: string; reason: string };
  // Stay in the language or port. The facts are measured, the choice is for the agent and the user.
  decision?: Decision;
};
export type Decision = {
  // What the measurements say: 'keep' the language first, or 'open' when a port is worth weighing.
  favors: 'keep' | 'open';
  why: string;
  keep: { language: string; reason: string };
  // How much faster the whole run would be if the own work of this function cost nothing. The functions it calls are not in it.
  ceiling?: number;
  ports: { language: string; strategy: string; reason: string }[];
  ask: string;
};
export type Timing = {
  limits?: import('./limits.js').LimitReport;
  recheck?: import('./calibration.js').Recheck;
  goal?: RuntimeGoal;
  resources?: import('./measurements.js').Comparison;
  maxSlowdown?: number;
  before: number;
  after: number;
  speedup: number;
  noise: number;
  low: number;
  high: number;
  memoryRatio: number | null;
  minGain: number;
  // Runs per side at the first reading, when a close result was extended once.
  extendedFrom?: number;
  // Original runs within this many launches after a candidate were consistently slower.
  slowerAfterTrial?: 1 | 2;
  // Resource trials have a randomized schedule but no elapsed-time win count.
  schedule?: { order: 'drawn' | 'fixed'; orderSeed: string };
  // Rounds taken when an exact permutation test settled the verdict before all planned rounds.
  settled?: { after: number; planned: number; test: 'exact-permutation'; chance: number };
  // Rounds the candidate won against both runs of the original by more than the minimum gain, and
  // the chance of that many wins with no real gain. `proves` is true when the rounds, not the
  // interval, are what kept the change.
  // `order` is "drawn" when the order of the runs was drawn afresh for the session, which the proof
  // needs; `orderSeed` is the number it was drawn from.
  paired?: {
    rounds: number;
    wins: number;
    // When present, wins are counted at equal machine load. The samples stay unadjusted.
    load?: { slope: number; agrees: boolean; base: number[]; trial: number[]; control: number[] };
    chance: number;
    level: number;
    proves: boolean;
    order?: 'drawn' | 'fixed';
    orderSeed?: string;
    // The 95% interval of the speedup inside a round. It must be above 1 for the rounds to keep a change.
    low?: number;
    high?: number;
  };
  samples: { base: number[]; trial: number[]; control: number[] };
};
export type Result = {
  budget?: import('./engine/verification-budget.js').VerificationBudget;
  unchangedFile?: string;
  testCounts?: { runner: string; before: number; after: number | null };
  suite?: import('./checks/index.js').CheckReport;
  level?: 'replay' | 'workload';
  // Why the whole command was compared although the scan meant to replay single calls.
  fallback?: string;
  status: 'keep' | 'rejected' | 'inconclusive';
  reason: string;
  timing?: Timing;
  replay?: ReplayCounts & { targets?: { source: string; runtime: string; counts: ReplayCounts }[] };
  checks?: string[];
  writes?: number;
  observed?: { stdout: 'ignored' | 'empty' | 'filtered' | 'exact'; files: number; state: number };
};
export type ReplayCounts = {
  capture?: {
    tests: 'passed' | 'failed' | 'omitted';
    targets: {
      target: string;
      callsSeen: number;
      visible: number;
      heldOut: number;
      fromTests: number;
      unusable: number;
    }[];
  };
  adapter?: string;
  provided?: number;
  buildFlags?: string[];
  witnesses?: number;
  witnessMix?: { recorded: number; test: number; edge: number; fuzz: number; raised: number };
  mutations?: {
    id: string;
    kind: string;
    line: number;
    status: 'caught' | 'survived' | 'inconclusive';
    tried: number;
    origin?: 'recorded' | 'test' | 'edge' | 'fuzz';
    mismatch?: 'result' | 'exception' | 'mutation' | 'effects' | 'timeout' | 'crash';
  }[];
  recorded: number;
  heldOut: number;
  generated: number;
  skipped: number;
  caught: number;
  mutants: number;
};
export type Attempt = {
  workloadEdit?: true;
  reviewPlan?: ReviewPlan;
  objective?: Objective;
  implementation?: 'builtin' | 'custom' | 'editor';
  additional?: ExtraTarget[];
  runtime?: SymbolRef;
  id: string;
  focus: SymbolRef;
  choice: Choice;
  artifacts?: string[];
  build?: string[];
  result?: Result;
  verifiedAt?: string;
  previous?: { at?: string; patch?: string; result: Result; implementation?: Attempt['implementation'] }[];
  patch?: string;
  paths?: string[];
  files?: Record<string, [string | null, string | null]>;
};
export type Objective = {
  goal: RuntimeGoal;
  slowdown?: number;
  gain?: number;
} & import('./limits.js').Caps;
export type ReviewPlan = {
  checks: string;
  planHash: string;
  steps: { id: string; kind: import('./checks/plan.js').CheckKind }[];
  inputs: { path: string; digest: string }[];
};
export type Confirmation = {
  status: 'pending' | 'passed' | 'inconclusive' | 'rejected' | 'no-winner';
  runs: number;
  attempt?: string;
  patch?: string;
  evidence?: string;
  reason?: string;
};
export type Search = Objective & {
  confirm?: boolean;
  objectives?: z.infer<typeof rankingAxis>[];
  memory?: import('./performance-memory.js').PerformanceMemory;
  autonomous?: boolean;
  splitTrials?: number;
  coverage?: {
    plannedFunctions: number;
    plannedFiles: number;
    triedFunctions: number;
    triedFiles: number;
    replayedFunctions: number;
  };
  reviewPlan?: ReviewPlan;
  budget: number;
  limit: number;
  deep: boolean;
  available: number;
  tried: number;
  elapsed: number;
  stop: 'running' | 'exhausted' | 'budget' | 'limit' | 'needs-edit' | 'cancelled';
};
export type Session = {
  confirmation?: Confirmation;
  engine?: string;
  memoryEligible?: boolean;
  objectives?: Search['objectives'];
  reviewPlan?: ReviewPlan;
  objective?: Objective;
  callDigest?: string;
  search?: Search;
  execution?: import('./ts/project.js').Execution;
  modules?: string[];
  id: string;
  root: string;
  created: string;
  commit: string;
  tree: string;
  request: Options;
  scan: Scan;
  attempts: Attempt[];
  // The chosen draft can precede later automatic trials. Preserve chronological order.
  currentAttempt?: string;
  comparison?: string[];
  delivery?: { attempt: string; patch: string; operation: 'apply' | 'undo' };
  applied?: string;
  undone?: string;
};
export type Progress = (message: string) => void;
export type Outcome =
  | 'running'
  | 'ready'
  | 'needs-input'
  | 'measured'
  | 'planned'
  | 'needs-edit'
  | 'verified'
  | 'rejected'
  | 'inconclusive'
  | 'applied'
  | 'undone'
  | 'ok';
export type Action = {
  command: Command;
  title: string;
  effect: 'read' | 'run' | 'stage' | 'apply' | 'undo';
  tool: string;
  args: Options;
  argv: string[];
};
export type View = {
  budget?: import('./engine/verification-budget.js').VerificationBudget;
  coach?: import('./coach.js').Coach;
  confirmation?: Confirmation;
  currentAttempt?: string;
  decision?: import('./decision.js').Decision;
  architecture?: import('./architecture.js').Architecture;
  tradeoffs?: import('./tradeoffs.js').Tradeoffs;
  reviewPlan?: ReviewPlan;
  check?: import('./checks/index.js').CheckReport;
  checkPlan?: string;
  size?: import('./size/index.js').SizeReport;
  objective?: Objective;
  resources?: import('./measurements.js').ResourceReport;
  scale?: import('./scale.js').ScaleReport;
  noise?: import('./noise-report.js').NoiseReport;
  leaks?: import('./leaks/index.js').LeakReport;
  search?: Search;
  service?: import('./service/index.js').ServiceReport;
  regression?: import('./regression/index.js').RegressionResult;
  studio?: { path: string; sessions: number; verified: number; checks: number; skipped: number };
  outcome?: Outcome;
  busy?: boolean;
  summary?: string;
  actions?: Action[];
  delivery?: Session['delivery'];
  applied?: string;
  undone?: string;
  project?: import('./ts/project.js').Inspection;
  execution?: import('./ts/project.js').Execution;
  support?: typeof import('./languages.js').coverage;
  languageSupport?: ReturnType<typeof import('./languages.js').languageInfo>;
  action: string;
  // The local service scenario the session measured. Commands that time a plain command cannot take it over.
  scenario?: string;
  // The command the session measured, when a follow-up needs to measure it again another way.
  rerun?: Pick<Options, 'argv' | 'workload' | 'script' | 'workspace' | 'noInfer'>;
  context?: FocusContext;
  session?: string;
  root?: string;
  scan?: Scan;
  plan?: Plan;
  attempt?: Attempt;
  attempts?: Attempt[];
  winner?: string;
  workspace?: string;
  brief?: string;
  diff?: string;
  draftChanged?: boolean;
  draftSource?: {
    attempt: string;
    editable: boolean;
    file: string;
    start: number;
    end: number;
    total: number;
    text: string;
  };
  missingEdit?: { file: string; projectChanged?: boolean };
  report?: string;
  message?: string;
  tools?: Record<string, string | null>;
  // `speedup` is the verified winner's measured ratio, when the session was judged on elapsed time.
  history?: { id: string; command: string; created: string; verdict: string; speedup?: number }[];
  compare?: import('./compare.js').Comparison;
  profile?: import('./profile.js').ProfileFile;
  next?: string;
};
