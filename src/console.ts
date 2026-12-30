import { basename, dirname, join, relative, sep } from 'node:path';
import { existsSync, realpathSync } from 'node:fs';
import { spawn } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { Engine } from './engine.js';
import type { Action, Command, Options, Session, View } from './model.js';
import { demo, examples } from './demo.js';
import { commandLabel, subject, symbolId } from './meta.js';
import { execution, inspectProject } from './ts/project.js';
import { problem } from './problems.js';
import { muted, mint, clip, width, plain, logo, amber, wrap, brandLine, ivory } from './terminal.js';
import { choose, confirm, text, isCancel, MenuInterrupt, type MenuItem as Item } from './menu.js';
import { render } from './ui.js';
import { safe } from './workspace.js';
import { choose as verifiedWinner } from './optimizer.js';
import { printArg } from './commands.js';
import { priorities, opportunity, costName } from './insights.js';
import { protectedSource } from './languages.js';
import { limitKeys, parseLimit, type Caps } from './limits.js';
import { labels } from './measurements.js';
type Run = (engine: Engine, cmd: Command, options: Options) => Promise<View>;
type Work = { options: Options; label: string; hint: string };

export function parseCommand(value: string) {
  // Preserve Windows paths and quoted empty arguments. No shell expansion.
  const args: string[] = [];
  let quote = '',
    token = '',
    active = false;
  for (let i = 0; i < value.length; i++) {
    const c = value[i]!,
      next = value[i + 1];
    const path = c === '\\' && /(?:[\\/]|^[A-Za-z]:|^\.{1,2}$)/.test(token);
    if (
      c === '\\' &&
      next &&
      ((quote === '"' && next === '"' && !(path && (!value[i + 2] || /\s/.test(value[i + 2]!)))) ||
        (!quote && !path && /\s/.test(next)))
    ) {
      token += next;
      i++;
      active = true;
      continue;
    }
    if (quote) {
      if (c === quote) quote = '';
      else token += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      active = true;
    } else if (/\s/.test(c)) {
      if (active) {
        args.push(token);
        token = '';
        active = false;
      }
    } else {
      if (['|', ';', '&', '<', '>'].includes(c))
        throw new Error('Use a package script for shell operators.');
      token += c;
      active = true;
    }
  }
  if (quote) throw new Error('Close the quoted argument.');
  if (active) args.push(token);
  if (!args[0]) throw new Error('Enter a program and its arguments.');
  return args;
}

async function pick(message: string, items: Item[], back = true, extra: Item[] = [], notes: string[] = []) {
  const shown = back ? [...items, { value: 'back', label: 'Back' }] : items;
  const value = await choose(message, shown, extra, 0, notes);
  return value === 'back' ? undefined : value;
}
// `scenarios: false` leaves the HTTP scenario out, for a command that times a plain command (noise).
export function workloadChoices(project: ReturnType<typeof inspectProject>, scenarios = true) {
  const works: Work[] = project.workloads.map((workload) => ({
    options: { workload },
    label: workload,
    hint: 'fast.toml',
  }));
  const other: Work[] = [];
  if (project.benchmark)
    works.push({
      label: project.benchmark.join(' '),
      hint: 'Standalone benchmark',
      options: { argv: project.benchmark },
    });
  if (project.scenario && scenarios)
    works.push({
      label: 'Local HTTP scenario',
      hint: project.scenario,
      options: { scenario: project.scenario },
    });
  const names = new Map<string, number>();
  for (const name of [...project.workloads, ...project.packages.flatMap((pkg) => pkg.scripts)])
    names.set(name, (names.get(name) ?? 0) + 1);
  for (const pkg of project.packages)
    for (const script of pkg.scripts) {
      const isBench = pkg.benchmarks.includes(script);
      const item = {
        options: { script, workspace: pkg.dir },
        label:
          (names.get(script) ?? 0) > 1 ? (pkg.dir === '.' ? pkg.name : pkg.dir) + ' · ' + script : script,
        hint: pkg.name + (isBench ? ' · benchmark' : ''),
      };
      if (isBench) works.push(item);
      else other.push(item);
    }
  return { works, other };
}
async function workload(
  root: string,
  searchSeconds?: number,
  scenarios = true,
  about = '',
): Promise<Options | undefined> {
  const measureOnly = searchSeconds === undefined;
  const project = inspectProject(root);
  const { works, other } = workloadChoices(project, scenarios);
  const menu = (items: Work[]) => items.map(({ label, hint }, i) => ({ label, hint, value: String(i) }));
  const quiet = (s: string) => wrap(s).map((line) => '  ' + muted(line));
  const intro = about ? quiet(about) : [];
  if (!works.length && !other.length)
    intro.push(...quiet('No saved commands here. Enter one you normally run in this folder.'));
  for (;;) {
    const list = [
      ...menu(works),
      ...(other.length
        ? [{ value: 'other', label: 'Other package scripts', hint: String(other.length) + ' available' }]
        : []),
      { value: 'type', label: 'Enter a command', hint: 'For example, python main.py' },
    ];
    let id = await pick('What should we measure?', list, true, [], intro);
    if (!id) return;
    let o: Options;
    if (id === 'type') {
      const raw = await text({
        message: 'Enter a command that finishes and gives a repeatable result',
        placeholder: 'node bench.mjs',
        validate: (value) => {
          try {
            parseCommand(value ?? '');
          } catch (e) {
            return problem(e).error;
          }
        },
      });
      if (isCancel(raw)) continue;
      o = { argv: parseCommand(raw) };
    } else if (id === 'other') {
      id = await pick('Choose a script that finishes', menu(other));
      if (!id) continue;
      o = other[Number(id)]!.options;
    } else o = works[Number(id)]!.options;
    const info = o.scenario ? {} : execution(root, o);
    const command =
      '  ' +
      mint('Run') +
      '  ' +
      plain(o.scenario ?? info.argv?.map(printArg).join(' ') ?? 'fast.toml / ' + o.workload);
    const checks = [info.build, ...(measureOnly ? [] : [info.typecheck, info.test])].filter(Boolean);
    const notes = [
      command,
      ...checks.map((cmd) => '  ' + muted('Also   ' + plain(cmd!.map(printArg).join(' ')))),
    ];
    if (project.configured) notes.push(...quiet('Uses the project settings in fast.toml.'));
    if (searchSeconds) {
      const duration = searchSeconds % 60 ? searchSeconds + ' s' : searchSeconds / 60 + ' min';
      notes.push(...quiet('Search budget ' + duration + '. Review any changes before applying them.'));
    }
    notes.push(...quiet('Only run trusted code. Commands run repeatedly and can access your system.'));
    const yes = await confirm({
      message: measureOnly ? 'Measure in a copy?' : 'Test changes in a copy using the same language?',
      initialValue: true,
      notes,
    });
    if (isCancel(yes) || !yes) continue;
    console.log(command);
    return measureOnly ? o : { ...o, mode: 'native' };
  }
}
export function menuFor(s?: Session): Item[] {
  const menu: Item[] = [
    { value: 'start', label: 'Make it faster', hint: 'Test changes in a copy', keywords: 'speed optimize' },
    {
      value: 'save',
      label: 'Use fewer resources',
      hint: 'Reduce RAM, CPU or GPU use',
      keywords: 'optimize vram memory',
    },
    {
      value: 'leaks',
      label: 'Check for memory leaks',
      hint: 'Track growth over time',
      keywords: 'retained growth heap node python service',
    },
    {
      value: 'resources',
      label: 'Measure resource use',
      hint: 'Time, memory, CPU and I/O',
      keywords: 'usage memory cpu ram gpu disk io',
    },
    {
      value: 'size',
      label: 'Check build size',
      hint: 'File sizes and costs',
      keywords: 'disk space storage delivery downloads zip png brotli cost',
    },
    {
      value: 'demo',
      label: 'Try an example',
      hint: 'Use a built-in project',
      keywords: 'matrix numpy sample practice tutorial first',
    },
    { value: 'optimize', label: 'Customize a search', hint: 'Pick a goal and time budget' },
    {
      value: 'caps',
      label: 'Set resource limits',
      hint: 'Check or optimize within limits',
      keywords: 'budgets ceiling cpu memory ram vram gpu io maximum',
    },
    {
      value: 'scan',
      label: 'Profile a workload',
      hint: 'Find what takes time',
      keywords: 'slow bottleneck functions code command',
    },
    {
      value: 'noise',
      label: 'Check what can be proven here',
      hint: 'How steady a command is',
      keywords: 'noise steady busy machine variance smallest gain proof quiet',
    },
    {
      value: 'compare',
      label: 'Compare two scans',
      hint: 'What moved between them',
      keywords: 'before after slower faster changed functions',
    },
    { value: 'service', label: 'Measure a local HTTP service', hint: 'fast-service.json' },
    {
      value: 'guard',
      label: 'Compare with a Git commit',
      hint: 'Check for slowdowns',
      keywords: 'regressions resources',
    },
    {
      value: 'investigate',
      label: 'Find what got slower',
      hint: 'Search Git history',
      keywords: 'commit slowdown regression',
    },
    { value: 'studio', label: 'Build a local dashboard', hint: 'Browse recent results' },
  ];
  if (s?.delivery) {
    // The engine blocks changes to this session until undo completes recovery.
    menu.unshift(
      { value: 'status', label: 'Review interrupted ' + s.delivery.operation, hint: s.delivery.attempt },
      { value: 'undo', label: 'Recover the original files', hint: 'undo ' + s.delivery.attempt },
      { value: 'report', label: 'Generate an offline report' },
      { value: 'history', label: 'Switch session' },
    );
  } else if (s) {
    const winner = verifiedWinner(s);
    const hasEdit = s.attempts.some((a) => !a.result || a.result.status !== 'keep');
    const work: Item[] = [];
    const top = priorities(s.scan)[0];
    if (top && !winner && !s.applied && s.scan.level !== 'workload')
      work.push({ value: 'context', label: 'Explore the bottleneck', hint: clip(top.symbol.name, 30) });
    if (s.applied) work.push({ value: 'undo', label: 'Undo the applied patch', hint: s.applied });
    else {
      if (winner)
        work.push(
          { value: 'diff', label: 'Review the winning patch' },
          { value: 'apply', label: 'Apply the verified change', hint: 'review first' },
        );
      if (hasEdit) work.push({ value: 'verify', label: 'Test an edited copy' });
      work.push(
        { value: 'go', label: 'Try optimizations', hint: 'use the saved measurement' },
        { value: 'plan', label: 'Compare strategies', hint: 'stay or change language' },
        { value: 'prepare', label: 'Create an editable copy', hint: 'for you or your agent' },
      );
    }
    if (top && (winner || s.applied) && s.scan.level !== 'workload')
      work.push({ value: 'context', label: 'Explore the bottleneck', hint: clip(top.symbol.name, 30) });
    work.push(
      { value: 'status', label: 'View results', hint: clip(commandLabel(s.scan.command), 34) },
      { value: 'report', label: 'Generate an offline report' },
      { value: 'history', label: 'Switch session' },
    );
    menu.unshift(...work);
  }
  menu.push(
    {
      value: 'studies',
      label: 'Explore real project results',
      hint: 'Offline benchmarks in your browser',
      keywords: 'benchmarks examples evidence performance studies',
    },
    { value: 'inspect', label: 'Find scripts and checks' },
    { value: 'doctor', label: 'Check installed tools' },
    { value: 'quit', label: 'Quit' },
  );
  return menu;
}

const savings: Item[] = [
  { value: 'memory', label: 'Peak memory', hint: 'reduce the highest memory use' },
  { value: 'cpu', label: 'CPU time', hint: 'do the same work with less CPU' },
  { value: 'gpu', label: 'GPU time', hint: 'run the graphics program directly' },
  { value: 'vram', label: 'Video memory', hint: 'use less dedicated GPU memory' },
];

async function limitOptions(): Promise<Caps | undefined> {
  const o: Caps = {};
  type Key = keyof typeof limitKeys;
  for (;;) {
    const items: Item[] = (Object.keys(limitKeys) as Key[]).map((key) => {
      const metric = limitKeys[key];
      return {
        value: key,
        label: metric === 'elapsed' ? 'Elapsed time' : labels[metric],
        hint: o[key] ?? 'No limit',
      };
    });
    if (Object.keys(o).length)
      items.unshift({ value: 'done', label: 'Continue with these limits', hint: 'Checked on every run' });
    const choice = await pick('What should stay within limits?', items);
    if (!choice) return;
    if (choice === 'done') return o;
    const key = choice as Key;
    const time = ['maxTime', 'maxCpu', 'maxGpu'].includes(key);
    const raw = await text({
      message:
        'Maximum per run · ' +
        (time ? 'use ms or s' : 'use B, MB, MiB, GB or GiB') +
        (o[key] ? ' · type off to remove' : ''),
      placeholder: time ? '500ms' : '512MiB',
      defaultValue: o[key],
      validate(v) {
        if (v === 'off') return;
        try {
          parseLimit(key, v);
        } catch (e) {
          return problem(e).error;
        }
      },
    });
    if (isCancel(raw)) continue;
    if (raw === 'off') delete o[key];
    else o[key] = raw;
  }
}
function inRepository(root: string) {
  for (let dir = root; ; dir = dirname(dir)) {
    if (existsSync(join(dir, '.git'))) return true;
    if (dirname(dir) === dir) return false;
  }
}
export function homeFor(
  saved: Session | undefined,
  available: { git: boolean; scenario: boolean; checks: boolean; plan?: boolean; compare?: boolean },
  next?: Action,
) {
  const items = menuFor(saved).filter((item) => {
    if (['guard', 'investigate'].includes(item.value)) return available.git;
    if (item.value === 'service') return available.scenario;
    // Two saved scans are the least that compare can read.
    if (item.value === 'compare') return !!available.compare;
    if (item.value === 'studio') return !!saved || available.checks;
    return true;
  });
  const home: Item[] = [];
  if (next && canSuggest(next)) home.push({ value: 'suggested', label: next.title, hint: 'Next step' });
  if (available.plan && !(home.length && next?.command === 'check' && !next.args.only))
    home.push({
      value: 'check',
      label: 'Preview project checks',
      hint: 'fast-checks.json',
      keywords: 'plan checks dry run',
    });
  const main = [
    'diff',
    'apply',
    'undo',
    'status',
    'start',
    'save',
    'leaks',
    'resources',
    'size',
    'scan',
    'demo',
  ];
  const more: Item[] = [];
  for (const item of items) {
    if (item.value === 'quit') continue;
    if (
      home.length &&
      home[0]?.value === 'suggested' &&
      item.value === next?.command &&
      !Object.keys(next.args).some((k) => k !== 'session')
    )
      continue;
    if (main.includes(item.value)) home.push(item);
    else more.push(item);
  }
  home.push(
    {
      value: 'more',
      label: 'More tools',
      hint: available.git ? 'Limits, Git and setup' : 'Limits and setup',
    },
    { value: 'quit', label: 'Quit' },
  );
  return { home, more };
}

async function leakTarget(root: string): Promise<Options | undefined> {
  const menu: Item[] = [];
  if (existsSync(join(root, 'fast-leaks.json')))
    menu.push({ value: 'function', label: 'Check the configured function', hint: 'fast-leaks.json' });
  if (existsSync(join(root, 'fast-service.json')))
    menu.push(
      { value: 'service', label: 'Check the local server', hint: 'fast-service.json' },
      { value: 'resident', label: 'Measure process memory', hint: 'Direct server process only' },
    );
  const intro = menu.length
    ? []
    : ['  ' + muted('Choose an exported function and a file with example arguments.')];
  menu.push({ value: 'manual', label: 'Choose a function', hint: 'Node.js or Python' });
  for (;;) {
    const choice = await pick('What should we repeat?', menu, true, [], intro);
    if (!choice) return;
    const o: Options = {};
    if (choice === 'service' || choice === 'resident') {
      o.scenario = 'fast-service.json';
      if (choice === 'resident') o.resident = true;
    } else if (choice === 'manual') {
      const focus = await text({
        message: 'Source file and function name',
        placeholder: 'app.mjs::processRequest',
        validate: (v) =>
          /^.+::[\w$]+$/.test(v ?? '') ? undefined : 'Use file::function, for example app.py::summarize.',
      });
      if (isCancel(focus)) continue;
      const path = await text({
        message: 'JSON file of example arguments, such as [[1], [2]]',
        defaultValue: 'cases.json',
        validate: (v) =>
          v && existsSync(join(root, v)) ? undefined : 'Enter a JSON path inside the project.',
      });
      if (isCancel(path)) continue;
      o.focus = focus.trim();
      o.inputs = path.trim();
    }
    const notes = wrap('Use trusted code and disposable data. We repeat the same work after warmup.').map(
      (line) => '  ' + muted(line),
    );
    const yes = await confirm({ message: 'Check memory in two fresh copies?', initialValue: true, notes });
    if (!isCancel(yes) && yes) return o;
  }
}

async function strategy(e: Engine, s: Session, cmd: Command): Promise<Options | undefined> {
  for (;;) {
    const mode = (await pick('How should we optimize?', [
      { value: 'native', label: 'Keep the original language', hint: 'start here' },
      ...(s.scan.ports
        ? [
            { value: 'auto', label: 'Consider both paths', hint: 'include suitable ports' },
            { value: 'port', label: 'Try another language', hint: 'compare available compilers' },
          ]
        : []),
    ])) as Options['mode'];
    if (!mode) return;
    for (;;) {
      const o: Options = { session: s.id, mode };
      const file = s.scan.level === 'workload';
      const sources = file
        ? s.scan.hot.filter((h) => h.known && !protectedSource(h.symbol.file))
        : priorities(s.scan);
      const focus = await pick(file ? 'Which source file?' : 'Which function?', [
        ...(!file && mode !== 'port' && sources.filter((h) => h.rewrites?.length).length > 1
          ? [{ value: 'bundle', label: 'Try changes together', hint: 'up to three functions' }]
          : []),
        ...(file
          ? []
          : [{ value: 'recommended', label: 'Recommended function', hint: 'based on your measurements' }]),
        ...sources.map((h) => ({
          value: symbolId(h.symbol),
          label: file ? h.symbol.file : h.symbol.name,
          hint: file
            ? ''
            : (h.rewrites?.length ? 'built-in edit · ' : '') +
              Math.round(h.share * 100) +
              '%  ' +
              h.symbol.file,
        })),
      ]);
      if (!focus) break;
      if (focus === 'bundle') o.bundle = true;
      else if (focus !== 'recommended') o.focus = focus;
      if (cmd === 'prepare' || (cmd === 'go' && mode === 'port')) {
        const p = (await e.execute('plan', o)).plan!;
        const item = await pick(
          'Choose an approach',
          p.choices.map((c) => ({
            value: c.strategy,
            label: c.rewrite?.title ?? c.strategy,
            hint: c.language + (c.available ? '' : ' · missing ' + c.tool),
          })),
        );
        if (!item) continue;
        o.strategy = item;
      }
      return o;
    }
  }
}

export function projectHeader(root: string, recent: number) {
  const project = basename(root) || root;
  const w = width();
  const context: string[] = [];
  if (existsSync(join(root, 'fast.toml'))) context.push('fast.toml');
  if (existsSync(join(root, 'fast-service.json'))) context.push('HTTP service');
  if (existsSync(join(root, 'fast-leaks.json'))) context.push('Memory check');
  if (recent) context.push(recent + (recent === 1 ? ' saved run' : ' saved runs'));
  const parent = dirname(root);
  const short = parent.length > w - 5 ? '…' + sep + basename(parent) + sep + project : root;
  return [
    (process.stdout.rows ?? 24) >= 24
      ? logo(project, true, short).trimEnd() + '\n'
      : '\n' + brandLine(project) + '\n  ' + muted(clip(short, w - 4)),
    ...(context.length ? ['  ' + mint(clip(context.join('  ·  '), w - 4))] : []),
    ...(!recent && (process.stdout.rows ?? 24) >= 20
      ? wrap('Use a command from this folder or try a built-in example.').map((line) => '  ' + ivory(line))
      : []),
    '',
  ].join('\n');
}

export function reportFile(home: string, path: string) {
  const rel = relative(home, path).split(sep).join('/');
  if (!/^(studio\.html|[a-z0-9-]{1,48}\/report\.html)$/.test(rel))
    throw new Error('Choose a local Fast Anything report.');
  return realpathSync(safe(home, rel));
}

// Only open reports after validation or a fixed document shipped with the CLI.
export function studyFile() {
  const docs = fileURLToPath(new URL('../docs/', import.meta.url));
  return realpathSync(safe(docs, 'benchmarks/v4-real.html'));
}
async function openDocument(file: string) {
  const windows = process.platform === 'win32';
  const program = windows
    ? join(process.env.SystemRoot ?? 'C:\\Windows', 'explorer.exe')
    : process.platform === 'darwin'
      ? 'open'
      : 'xdg-open';
  await new Promise<void>((resolve, reject) => {
    const child = spawn(program, [windows ? file : pathToFileURL(file).href], {
      windowsHide: true,
      stdio: 'ignore',
      shell: false,
    });
    child.once('error', reject);
    child.once('spawn', () => {
      child.unref();
      resolve();
    });
  });
}

function canSuggest(a: Action) {
  // Changes to the project and saved check plans have dedicated review steps.
  return (
    !['apply', 'undo', 'init'].includes(a.command) &&
    (a.command !== 'check' || a.args.dryRun === true) &&
    a.effect !== 'apply' &&
    a.effect !== 'undo'
  );
}
export function safeContinuations(v: View) {
  return (v.actions ?? []).filter(canSuggest);
}
async function resultsMenu(engine: Engine, v: View, run: Run, example = false) {
  const path = v.report ?? v.studio?.path;
  const actions: Item[] = [];
  if (example && v.winner)
    actions.push({ value: 'exampleDiff', label: 'See the example patch', hint: 'Read only' });
  const suggestions = example ? [] : safeContinuations(v);
  for (const [index, item] of suggestions.entries()) {
    actions.push({
      value: 'suggested-' + index,
      label: item.title,
      hint:
        item.effect === 'run'
          ? 'Confirm before running'
          : item.effect === 'stage'
            ? 'Creates local files'
            : 'Read only',
    });
  }
  if (path) actions.push({ value: 'open', label: 'Open in browser', hint: 'Local HTML report' });
  if (
    v.scan ||
    v.resources ||
    v.leaks ||
    v.size ||
    v.context ||
    v.attempts?.length ||
    v.attempt ||
    v.regression
  )
    actions.push({ value: 'details', label: 'Show details', hint: 'Measurements and checks' });
  if (!actions.length && !v.check) return;
  actions.push({ value: 'home', label: 'Back to project' }, { value: 'quit', label: 'Quit' });
  for (;;) {
    // Keep the result visible above the choices on short screens.
    const choice = await choose(example ? 'Example complete' : 'What next?', actions, [], 10);
    if (choice?.startsWith('suggested-')) return suggestions[Number(choice.slice(10))];
    if (choice === 'open' && path) {
      try {
        await openDocument(reportFile(engine.vault.home, path));
      } catch {
        console.log('  ' + amber('Open the report manually') + '\n  ' + plain(path));
      }
    } else if (choice === 'details') {
      const message = v.regression
        ? (await import('./regression/index.js')).renderRegression(v.regression, true)
        : v.message;
      console.log(render({ ...v, root: engine.vault.root, message }, true, true));
    } else if (choice === 'exampleDiff') {
      await run(engine, 'diff', { session: v.session, attempt: v.winner });
    } else return choice;
  }
}

export async function consoleUI(e: Engine, run: Run) {
  const root = e.vault.root;
  console.log(projectHeader(root, e.vault.list().length));
  let session: string | undefined;
  let next: Action | undefined;
  let follow = false;
  for (;;) {
    const recent = e.vault.list();
    if (!session || !recent.includes(session)) session = recent[0];
    let saved: Session | undefined;
    if (session)
      try {
        saved = e.vault.load(session);
      } catch {
        console.log('  ' + amber('Could not read the last session. You can start a new measurement.'));
      }
    if (saved?.delivery || (next?.args.session && next.args.session !== saved?.id)) next = undefined;
    const { home, more } = homeFor(
      saved,
      {
        git: inRepository(root),
        scenario: existsSync(join(root, 'fast-service.json')),
        checks: existsSync(join(e.vault.home, 'recent-checks.json')),
        plan: existsSync(join(root, 'fast-checks.json')),
        compare: recent.length >= 2,
      },
      next,
    );
    let picked =
      follow && next
        ? 'suggested'
        : await pick(
            saved
              ? 'Last run · ' + clip(commandLabel(saved.scan.command), width() - 17)
              : 'What would you like to do?',
            home,
            false,
            more,
          );
    follow = false;
    if (!picked) {
      const yes = await confirm({ message: 'Quit Fast Anything?', initialValue: true });
      if (!isCancel(yes) && yes) return;
      continue;
    }
    if (picked === 'quit') return;
    if (picked === 'more') {
      picked = await pick('More tools', more);
      if (!picked) continue;
    }
    try {
      let cmd = picked as Command,
        o: Options = {};
      let limits: Caps = {};
      if (picked === 'caps') {
        const mode = await pick('How should we use the limits?', [
          { value: 'resources', label: 'Check the current workload', hint: 'No edits' },
          { value: 'optimize', label: 'Try changes in a copy', hint: 'Require every run to pass' },
        ]);
        if (!mode) continue;
        const chosen = await limitOptions();
        if (!chosen) continue;
        limits = chosen;
        picked = mode;
        cmd = mode as Command;
      }
      if (picked === 'studies') {
        const path = studyFile();
        try {
          await openDocument(path);
        } catch {
          console.log('  ' + amber('Open the studies manually') + '\n  ' + plain(path));
        }
        continue;
      }
      if (picked === 'demo') {
        const kind = await pick('Try an example in a copy', examples);
        if (!kind) continue;
        const example = demo(kind);
        if (kind === 'leaks')
          console.log('  ' + muted('This example intentionally retains memory after each request.'));
        const demoEngine = new Engine(example.root);
        const result = await run(demoEngine, example.name, example.input);
        if ((await resultsMenu(demoEngine, result, run, true)) === 'quit') return;
        console.log('  ' + mint('Back in ') + clip(basename(root) || root, width() - 12));
        continue;
      } else if (picked === 'suggested' && next) {
        cmd = next.command;
        o = next.args;
        if (next.command === 'service') {
          const yes = await serviceConfirmation(o.scenario);
          if (isCancel(yes) || !yes) continue;
        } else if (next.effect === 'run') {
          const yes = await confirm({
            message: 'Run this check on trusted project code?',
            initialValue: false,
          });
          if (isCancel(yes) || !yes) continue;
        }
      } else if (cmd === 'size') {
        const task = await (await import('./size/menu.js')).buildTask(root, pick);
        if (!task) continue;
        cmd = task.command;
        o = task.options;
      } else if (cmd === 'leaks') {
        const options = await leakTarget(root);
        if (!options) continue;
        o = options;
      } else if (cmd === 'resources') {
        const selected = await workload(root);
        if (!selected) continue;
        o = selected;
      } else if (cmd === 'noise') {
        // It times a plain command in a copy, as resources does, but not a service scenario.
        const selected = await workload(root, undefined, false);
        if (!selected) continue;
        o = selected;
      } else if (cmd === 'compare') {
        // Reads the two newest scans of one command. It takes no session and runs no project code.
      } else if (cmd === 'service') {
        const yes = await serviceConfirmation();
        if (isCancel(yes) || !yes) continue;
      } else if (cmd === 'guard' || cmd === 'investigate') {
        const ref = await text({
          message:
            cmd === 'guard'
              ? 'Compare your working tree against which commit?'
              : 'Enter a known good commit to check against HEAD',
          defaultValue: cmd === 'guard' ? 'HEAD' : undefined,
        });
        if (isCancel(ref) || !ref.trim()) continue;
        const metric = await pick('What should stay within limits?', [
          { value: 'speed', label: 'Elapsed time', hint: 'Compare running time' },
          ...savings.map((item) => ({ ...item, hint: 'Also check elapsed time' })),
        ]);
        if (!metric) continue;
        const selected = await workload(root);
        if (!selected) continue;
        o = { ...selected, base: ref.trim(), goal: metric as Options['goal'] };
      } else if (cmd === 'optimize' || picked === 'save' || picked === 'start') {
        cmd = 'optimize';
        const goal =
          picked === 'start'
            ? 'speed'
            : await pick(
                picked === 'save' ? 'Which resource should we reduce?' : 'What matters most?',
                picked === 'save'
                  ? savings
                  : [
                      { value: 'speed', label: 'Speed' },
                      { value: 'balanced', label: 'Speed and memory' },
                      ...savings,
                    ],
              );
        if (!goal) continue;
        const amount =
          picked === 'optimize'
            ? await pick('How long should the search run?', [
                { value: '90', label: 'Quick search', hint: 'up to 90 seconds' },
                { value: '300', label: 'Deep search', hint: 'up to 5 minutes' },
                { value: '1800', label: 'Extended search', hint: 'up to 30 minutes' },
              ])
            : '180';
        if (!amount) continue;
        const about = savings.some((s) => s.value === goal)
          ? 'Keep a saving only if results match and elapsed time stays within +5%.'
          : '';
        const selected = await workload(root, Number(amount), true, about);
        if (!selected) continue;
        o = {
          ...selected,
          goal: goal as Options['goal'],
          deep: Number(amount) >= 300,
          budget: Number(amount),
        };
      } else if (cmd === 'scan') {
        const selected = await workload(root);
        if (!selected) continue;
        o = selected;
        if (!o.scenario && !o.whole && !o.profileCommand) {
          const app = execution(root, o).argv?.[0]?.split(/[\\/]/).at(-1) ?? '';
          if (/^(?:node|tsx|python(?:3(?:\.\d+)?)?)(?:\.exe)?$/i.test(app)) {
            const depth = await pick('How much detail?', [
              { value: 'full', label: 'Full scan', hint: 'map the project and count repeated calls' },
              { value: 'quick', label: 'Quick scan', hint: 'sampled files only · skip call counts' },
            ]);
            if (!depth) continue;
            if (depth === 'quick') o.quick = true;
          }
        }
      } else if (cmd === 'history') {
        const data = await e.execute('history');
        const key = await pick(
          'Choose a session',
          data.history!.map((s) => ({
            value: s.id,
            label: new Date(s.created).toLocaleString() + ' · ' + commandLabel(s.command),
            hint: (s.verdict === 'open' ? 'measured' : s.verdict) + ' · ' + s.id.slice(-5),
          })),
        );
        if (!key) continue;
        session = key;
        cmd = 'status';
        o = { session };
      } else if (saved && cmd !== 'inspect' && cmd !== 'doctor' && cmd !== 'studio' && cmd !== 'check') {
        o.session = saved.id;
        if (['plan', 'go', 'prepare'].includes(cmd)) {
          const opts = await strategy(e, saved, cmd);
          if (!opts) continue;
          o = opts;
        }
        if (cmd === 'context') {
          const choice = await pick(
            'Inspect a measured function',
            priorities(saved.scan).map((h) => {
              const info = opportunity(saved.scan, h);
              return {
                value: symbolId(h.symbol),
                label: h.symbol.name,
                hint: (info.share * 100).toFixed(1) + '% · ' + costName(info.kind) + ' · ' + h.symbol.file,
              };
            }),
          );
          if (!choice) continue;
          o.focus = choice;
        }
        if (cmd === 'verify') {
          const id = await pick(
            'Which copy did you edit?',
            saved.attempts.map((a) => ({
              value: a.id,
              label: a.id + ' · ' + subject(a.focus),
              hint: a.result?.status ?? 'ready',
            })),
          );
          if (!id) continue;
          o.attempt = id;
        }
        if (cmd === 'apply' || cmd === 'undo') {
          if (cmd === 'apply') {
            const diff = await run(e, 'diff', o);
            if (diff.draftChanged) {
              next = safeContinuations(diff)[0];
              continue;
            }
            o.attempt = diff.attempt?.id;
          }
          const ok = await confirm({
            message:
              cmd === 'apply'
                ? 'Apply these changes to your source files?'
                : 'Restore the files changed by this patch?',
            initialValue: false,
          });
          if (isCancel(ok) || !ok) continue;
        }
      }
      if (cmd === 'check') {
        const { check } = await run(e, cmd, { ...o, dryRun: true });
        if (check?.status !== 'preview' || !check.planHash) continue;
        const yes = await confirm({
          message: check.runsCode
            ? 'Run these checks? Use only trusted project code and disposable data.'
            : 'Measure the listed build files?',
          initialValue: false,
        });
        if (isCancel(yes) || !yes) continue;
        o = { checks: check.path, only: check.only, planHash: check.planHash };
      }
      const v = await run(e, cmd, { ...o, ...limits });
      next = v.actions?.[0];
      if (v.session) session = v.session;
      const followup = await resultsMenu(e, v, run);
      if (followup === 'quit') return;
      if (typeof followup === 'object' && followup) {
        next = followup;
        follow = true;
      }
    } catch (error) {
      if (error instanceof MenuInterrupt) throw error;
      next = undefined;
      const failure = problem(error);
      console.error('  ' + failure.error + (failure.hint ? '\n  ' + failure.hint : ''));
    }
  }
}
function serviceConfirmation(scenario = 'fast-service.json') {
  return confirm({
    message: 'Start ' + plain(scenario) + ' in the original project? Use trusted code and disposable data.',
    initialValue: false,
  });
}
