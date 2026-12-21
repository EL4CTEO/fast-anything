import { existsSync, readFileSync, writeFileSync, mkdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import {
  symbolId,
  type Command,
  type Attempt,
  type Scan,
  type Session,
  type Result,
  type Choice,
  type View,
  type Options,
  type Progress,
  options,
  version,
} from './model.js';
import { atomic, bin, errorText, hash, launchEditor, tools, worker } from './system.js';
import { coverage, integrate, protectedSource } from './languages.js';
import { snapshot, copy } from './checkout.js';
import { Vault, commit, diagnoseExcludedProgram, git, safe } from './workspace.js';
import { plan, brief, targets } from './planner.js';
import { recipe } from './recipes.js';
import { question, advise } from './advisor.js';
import { nonce } from './system.js';
import { focusContext, opportunity, priorities } from './insights.js';
import { guide } from './guidance.js';
import { report } from './report.js';

export function best(s: Session) {
  const passing = s.attempts.filter(
    (a) => (!s.comparison || s.comparison.includes(a.id)) && a.result?.status === 'keep' && a.result.timing,
  );
  const ordered = passing.sort((a, b) => b.result!.timing!.low - a.result!.timing!.low);
  const fastest = ordered[0];
  if (!fastest) return;
  // A new toolchain needs a measurable advantage over an in-language fix.
  return (
    ordered.find(
      (a) => a.choice.kind === 'local' && a.result!.timing!.high >= fastest.result!.timing!.low,
    ) ?? fastest
  );
}
function request(s: Session, state: string) {
  return {
    state,
    base: join(state, 'base'),
    argv: s.execution?.argv ?? s.request.argv,
    jsBuild: s.execution?.build,
    jsCheck: s.execution?.typecheck,
    jsImports: s.execution?.imports,
    jsConfig: s.execution?.config,
    jsLinks: s.modules,
    whole: s.request.whole,
    profileCommand: s.request.profileCommand,
    test: s.execution?.test ?? s.request.test,
    workload: s.request.workload,
  };
}
function select(s: Session, id?: string) {
  const a = id ? s.attempts.find((a) => a.id === id) : s.attempts.at(-1);
  if (!a) throw new Error('No matching attempt. Run prepare first.');
  return a;
}
function visibleScan(data: Scan) {
  const { flame: _, links: _links, ...other } = data;
  const hot = data.hot.slice(0, 12);
  const primary = data.level === 'workload' ? [] : priorities(data).slice(0, 5);
  for (const h of primary) if (!hot.includes(h)) hot.push(h);
  const opportunities = primary.map((h) => opportunity(data, h));
  for (const row of data.hot.slice(12))
    if (hot.length < 18 && row.rewrites?.length && !hot.includes(row)) hot.push(row);
  return { ...other, flame: [], hot, opportunities, issues: data.issues.slice(0, 10) };
}
export class Engine {
  readonly vault: Vault;
  readonly progress: Progress;
  readonly signal?: AbortSignal;
  constructor(root: string, progress: Progress = () => {}, signal?: AbortSignal) {
    this.signal = signal;
    this.vault = new Vault(root);
    this.progress = progress;
  }
  async execute(command: Command, input: Options = {}): Promise<View> {
    this.signal?.throwIfAborted();
    return guide(await this.perform(command, input));
  }
  private async perform(command: Command, input: Options): Promise<View> {
    const o = options.parse(input),
      v = this.vault;
    if (o.quick && (command !== 'scan' || o.whole || o.profileCommand))
      throw new Error('--quick requires a Python, JavaScript or TypeScript scan');
    if (command === 'inspect') {
      const { inspectProject } = await import('./ts/project.js');
      const project = inspectProject(v.root);
      return { action: command, root: v.root, project };
    }
    if (command === 'doctor' || command === 'languages') {
      const info = tools(true);
      info.worker = existsSync(bin)
        ? (await worker<{ version: string }>({ op: 'version' }, this.progress, this.signal)).version
        : null;
      info.profiler = existsSync(
        join(bin, '..', 'fa-profiler' + (process.platform === 'win32' ? '.exe' : '')),
      )
        ? 'installed'
        : null;
      return {
        action: command,
        root: v.root,
        tools: info,
        support: coverage,
        message:
          'Replay    Python · JavaScript · TypeScript\nProfile   Ruby · PHP · Go · Java · Kotlin · C · C++ · C# · CUDA · Swift · R · PowerShell · Rust\nWorkload  Any executable with observable output\nPort      ' +
          targets(v.root)
            .filter((t) => !t.manual)
            .map((t) => t.language)
            .join(' · ') +
          '\nScope     ' +
          coverage.sources.length +
          ' recognized source families and custom text files\nEngine    ' +
          version,
      };
    }
    if (command === 'history')
      return {
        action: command,
        history: v
          .list()
          .slice(0, 30)
          .map((key) => {
            const s = v.load(key);
            return {
              id: s.id,
              command: s.scan.command,
              created: s.created,
              verdict: s.applied
                ? 'applied'
                : s.undone
                  ? 'undone'
                  : best(s)
                    ? 'verified'
                    : (s.attempts.at(-1)?.result?.status ?? 'open'),
            };
          }),
      };
    if (command === 'init') {
      const path = join(v.root, 'fast.toml');
      if (existsSync(path))
        throw new Error('fast.toml already exists. Review it with fast-anything inspect.');
      const { execution, configText } = await import('./ts/project.js');
      writeFileSync(path, configText(execution(v.root, o, true)), { flag: 'wx' });
      return { action: command, message: 'Created ' + path };
    }
    // Session metadata is replaced atomically. A person can inspect the last
    // saved measurement while an agent is verifying a separate trial.
    const readOnly = command === 'status' || command === 'context' || (command === 'plan' && !o.agent);
    const perform = async (): Promise<View> => {
      if (o.whole && o.profileCommand) throw new Error('Choose --whole or --profile-command');
      if (o.target && o.mode === 'native') throw new Error('--target cannot be combined with --native');
      if (o.workload && o.argv?.length) throw new Error('Pass a named workload or an argv');
      const isNew = command === 'scan' || (command === 'go' && !o.session);
      if (isNew && o.session) throw new Error('Scanning starts a new session');
      if (
        !isNew &&
        (o.argv?.length ||
          o.workload ||
          o.test ||
          o.whole ||
          o.profileCommand ||
          o.workspace ||
          o.script ||
          o.noInfer)
      )
        throw new Error('Change workload or checks by starting a new scan');
      const busy = readOnly && v.hasWriter();
      if (busy && command === 'status' && !o.session && !v.list().length)
        return { action: command, busy: true };
      const s = isNew ? await this.scan(o) : v.load(o.session);
      const state = v.dir(s.id),
        base = join(state, 'base');
      const reply = (details: Partial<View> = {}): View => ({
        action: command,
        session: s.id,
        ...(busy ? { busy: true } : {}),
        applied: s.applied,
        undone: s.undone,
        winner: best(s)?.id,
        ...(['scan', 'status', 'go'].includes(command) ? { execution: s.execution } : {}),
        ...details,
      });
      if (command === 'scan') return reply({ scan: visibleScan(s.scan) });
      if (command === 'context') {
        if (o.attempt && o.focus) throw new Error('Choose --focus or --attempt for context.');
        const attempt = o.attempt ? select(s, o.attempt) : undefined;
        const context = focusContext(s.scan, attempt ? symbolId(attempt.focus) : o.focus);
        const flags = attempt?.result?.replay?.buildFlags;
        if (flags?.length)
          context.constraints.push('The replay restored these build flags · ' + flags.join(', ') + '.');
        return reply({ context });
      }
      if (command === 'status')
        return reply({
          scan: visibleScan(s.scan),
          attempts: s.attempts,
          ...(!busy && !best(s) && s.attempts.length && !s.attempts.at(-1)?.result
            ? { workspace: join(state, s.attempts.at(-1)!.id, 'edit') }
            : {}),
          message: s.applied ? 'Applied ' + s.applied : s.undone ? 'Undone ' + s.undone : undefined,
        });
      if (command === 'report')
        return reply({ attempts: s.attempts, report: report(s, state, best(s)?.id) });
      if (command === 'diff') {
        const a = select(s, o.attempt ?? best(s)?.id);
        const patch = a.patch
          ? readFileSync(join(state, a.id, 'change.patch'), 'utf8')
          : v.patch(s, a, targets(base).find((t) => t.language === a.choice.language)?.extension).patch;
        if (a.patch && hash(patch) !== a.patch) throw new Error('Saved patch changed. Verify again.');
        let draftChanged = false;
        if (a.patch && existsSync(join(state, a.id, 'edit'))) {
          try {
            const current = v.patch(
              s,
              a,
              targets(base).find((t) => t.language === a.choice.language)?.extension,
            );
            draftChanged = hash(current.patch) !== a.patch;
          } catch {
            draftChanged = true;
          }
        }
        return reply({ attempt: a, diff: patch, ...(draftChanged ? { draftChanged: true } : {}) });
      }
      if (command === 'apply' || command === 'undo') {
        const undo = command === 'undo';
        if (undo && !s.applied) throw new Error('Nothing applied in this session');
        if (!undo && s.applied) throw new Error('Already applied. Undo first.');
        const id = undo ? s.applied : best(s)?.id;
        if (!id || (o.attempt && o.attempt !== id))
          throw new Error('Only the winning attempt can be applied or undone');
        const a = select(s, id);
        v.deliver(s, a, undo);
        if (existsSync(join(state, 'PROOF.md')) || existsSync(join(state, 'report.html')))
          report(s, state, best(s)?.id);
        return reply({
          attempt: a,
          message:
            (undo ? 'Reverted ' : 'Applied ') +
            a.id +
            (a.build && !undo ? '\nRebuild after checkout with ' + a.build.join(' ') : ''),
        });
      }
      if (s.applied) throw new Error('Undo the applied attempt or start another scan');
      if (command === 'verify') {
        const a = select(s, o.attempt);
        if (s.comparison && !s.comparison.includes(a.id)) s.comparison = [a.id];
        await this.verify(s, a, o);
        return reply({
          attempt: a,
        });
      }
      const opts = { ...s.request, ...o };
      if (o.target && !o.mode) opts.mode = 'port';
      if (o.mode && !o.target) delete opts.target;
      if (o.focus || o.bundle || o.also || o.mode === 'port' || o.target) {
        opts.also = o.also;
        opts.bundle = o.bundle;
      }
      let p = plan(s.scan, base, opts);
      const shouldAsk =
        command === 'plan' || (command === 'go' && (o.agent === 'codex' || o.agent === 'claude'));
      if (o.agent && shouldAsk && !o.strategy && p.choices.filter((c) => c.available).length > 1) {
        this.progress('Reviewing the measured hotspot with ' + o.agent);
        const audit = join(state, 'advice-' + nonce());
        await copy(v, s, audit, this.progress, this.signal);
        const reply = await launchEditor(o.agent, audit, question(p, s.scan), state, true, this.signal);
        try {
          p = advise(p, reply);
        } catch (e) {
          p.warnings.push(
            'No valid agent recommendation. Using the local ranking. ' + errorText(e).slice(0, 100),
          );
        }
      }
      if (command === 'plan')
        return reply({
          plan: p,
        });
      const choices = p.choices.filter((c) => !o.strategy || o.strategy === c.strategy);
      if (!choices.length) throw new Error('Strategy unavailable for this focus');
      const make = async (choice: Choice) => {
        if (protectedSource(p.focus.file))
          throw new Error('Choose an application source file outside test and configuration paths');
        const runtime = s.scan.hot.find((h) => symbolId(h.symbol) === symbolId(p.focus))?.runtime;
        // A cancelled checkout can have an edit folder but no saved attempt.
        // Leave any such folder untouched when creating another trial.
        let number = s.attempts.length + 1;
        while (existsSync(join(state, 'a' + number)) || s.attempts.some((a) => a.id === 'a' + number))
          number++;
        const a: Attempt = {
          id: 'a' + number,
          implementation: 'custom',
          focus: p.focus,
          additional: p.additional,
          choice,
          runtime,
        };
        const dir = join(state, a.id),
          workspace = join(dir, 'edit');
        mkdirSync(dir, { mode: 0o700 });
        await copy(v, s, workspace, this.progress, this.signal);
        const task = brief(s, a);
        atomic(join(dir, 'TASK.md'), task);
        s.attempts.push(a);
        s.comparison?.push(a.id);
        v.save(s);
        return { a, workspace, task, dir };
      };
      if (command === 'prepare') {
        const { a, workspace, task } = await make(choices[0]!);
        return reply({
          attempt: a,
          workspace,
          brief: task,
        });
      }
      const initial = s.attempts.length;
      // A forced target can never inherit a winner from a previous run.
      s.comparison = [];
      let todo: Partial<View> = {};
      let candidates = choices.filter((c) => c.available);
      if (!o.agent && p.additional?.length && p.additional.some((x) => !x.rewrite))
        candidates = candidates.slice(0, 1);
      else if (!o.agent && /\.[cm]?[jt]sx?$/i.test(p.focus.file)) {
        const local = candidates.filter((c) => c.rewrite);
        candidates = local.length ? local : candidates.slice(0, 1);
      }
      const queue = candidates.slice(0, o.limit ?? 3);
      if (p.mode === 'auto' && queue.length >= 2) {
        for (const kind of ['local', 'port']) {
          const alternative = candidates.find((c) => c.kind === kind);
          if (alternative && !queue.some((c) => c.kind === kind)) queue[queue.length - 1] = alternative;
        }
      }
      for (const choice of queue) {
        this.signal?.throwIfAborted();
        this.progress('Preparing ' + choice.strategy + ' · ' + choice.language);
        const { a, workspace, task, dir } = await make(choice);
        if (!o.agent && !(await recipe(workspace, a))) {
          if (!todo.workspace) todo = { workspace, brief: task, attempt: a };
          if (choice.kind === 'port' && queue.every((c) => c.kind === 'port')) break;
          continue;
        }
        a.implementation = o.agent ? 'editor' : 'builtin';
        const rounds = o.agent ? (o.rounds ?? 1) : 1;
        for (let i = 0; i < rounds; i++) {
          if (o.agent) {
            this.progress('Editor · ' + choice.strategy + ' · round ' + (i + 1));
            try {
              await launchEditor(
                o.agent,
                workspace,
                task + (i ? '\nPrevious check failed. ' + a.result?.reason : ''),
                dir,
                false,
                this.signal,
              );
            } catch (e) {
              this.signal?.throwIfAborted();
              a.result = { status: 'rejected', reason: errorText(e) };
              v.save(s);
              break;
            }
          }
          await this.verify(s, a, o);
          if (a.result?.status === 'keep') break;
        }
      }
      if (s.attempts.length === initial)
        throw new Error('No selected compiler on PATH. Use plan to inspect requirements.');
      const winner = best(s);
      return reply({
        scan: visibleScan(s.scan),
        plan: p,
        attempts: s.attempts,
        report: report(s, state, winner?.id),
        ...(!winner ? todo : {}),
      });
    };
    return readOnly ? perform() : v.locked(perform);
  }
  private async scan(o: Options) {
    const v = this.vault;
    const { execution } = await import('./ts/project.js');
    const selected = execution(v.root, o);
    if (selected.script) this.progress('Package script · ' + selected.script + ' in ' + selected.workspace);
    this.progress('Snapshotting project');
    const { id, base, state, tree, modules, commit } = await snapshot(v, this.progress, this.signal);
    try {
      const scan = await worker<Scan>(
        {
          op: 'scan',
          jsLinks: modules,
          base,
          state,
          argv: selected.argv,
          workload: o.workload,
          test: selected.test,
          jsBuild: selected.build,
          jsCheck: selected.typecheck,
          jsImports: selected.imports,
          jsConfig: selected.config,
          alloc: o.alloc,
          quick: o.quick,
          whole: o.whole,
          profileCommand: o.profileCommand,
        },
        this.progress,
        this.signal,
      );
      integrate(scan, base);
      if (scan.built && scan.level === 'replay') {
        this.progress('Resolving generated modules to their TypeScript sources');
        const { mapEmitted } = await import('./ts/emitted.js');
        mapEmitted(scan, base);
      }
      if (scan.hot.some((h) => /\.[cm]?[jt]sx?$/i.test(h.symbol.file))) {
        this.progress('Checking measured functions for local optimizations');
        const { catalog } = await import('./ts/rewrites.js');
        catalog(scan, base);
      }
      const s: Session = {
        id,
        commit,
        modules,
        tree,
        root: v.root,
        created: new Date().toISOString(),
        request: o,
        execution: selected,
        scan,
        attempts: [],
      };
      v.save(s);
      return s;
    } catch (error) {
      let hasBuild = !!selected.build?.length;
      if (!hasBuild && existsSync(join(base, 'fast.toml'))) {
        try {
          hasBuild = /^\s*build\s*=/m.test(readFileSync(join(base, 'fast.toml'), 'utf8'));
        } catch {}
      }
      const diagnosed = diagnoseExcludedProgram(v.root, base, errorText(error), hasBuild);
      if (this.signal?.aborted) await v.discardPending(id);
      if (diagnosed) throw new Error(diagnosed);
      throw error;
    }
  }
  private async verify(s: Session, a: Attempt, o: Options) {
    const v = this.vault,
      state = v.dir(s.id),
      dir = join(state, a.id);
    const previousPatch = a.patch;
    if (a.result)
      (a.previous ??= []).push({
        at: a.verifiedAt,
        patch: a.patch,
        result: a.result,
        implementation: a.implementation,
      });
    delete a.verifiedAt;
    delete a.result;
    delete a.files;
    delete a.patch;
    delete a.paths;
    v.save(s);
    try {
      this.progress('Checking patch scope');
      const language = targets(join(state, 'base')).find((t) => t.language === a.choice.language);
      const { patch, paths } = v.patch(s, a, language?.extension);
      const key = hash(patch);
      if (previousPatch && previousPatch !== key && !o.agent) a.implementation = 'custom';
      const proof = join(dir, 'proof-' + key.slice(0, 16));
      if (existsSync(proof)) {
        const { renameSync } = await import('node:fs');
        renameSync(proof, proof + '-' + Date.now());
      }
      this.progress('Creating the verification copy');
      await copy(v, s, proof, this.progress, this.signal);
      git(proof, ['apply', '--index', '--whitespace=nowarn', '-'], Buffer.from(patch));
      commit(proof, 'Trial ' + a.id);
      atomic(join(dir, 'change.patch'), patch);
      a.patch = key;
      a.paths = paths;
      if (a.choice.kind === 'port') {
        const target = language;
        if (!target || !paths.some((p) => p.startsWith('native/') && p.endsWith('.' + target.extension)))
          throw new Error('Expected ' + a.choice.language + ' sources under native/');
        a.build =
          o.build ??
          a.build ??
          (existsSync(join(proof, 'native/build.py'))
            ? ['python', 'native/build.py']
            : existsSync(join(proof, 'native/build.mjs'))
              ? ['node', 'native/build.mjs']
              : undefined);
        if (!a.build?.length) throw new Error('A port requires a reproducible build command');
      } else if (o.build?.length) throw new Error('A custom target build is only available in port mode');
      const files: NonNullable<Attempt['files']> = {};
      const seal = (path: string) => {
        const src = safe(join(state, 'base'), path),
          dst = safe(proof, path);
        if (!statSync(dst).isFile()) throw new Error('Expected file ' + path);
        files[path] = [existsSync(src) ? hash(readFileSync(src)) : null, hash(readFileSync(dst))];
      };
      for (const path of paths) seal(path);
      // Mutation probes and build outputs live only in this trial. Interrupting one
      // can never leave a corrupted baseline behind for a future attempt.
      const baseline = join(dir, 'control-' + nonce());
      this.progress('Creating the reference copy');
      await copy(v, s, baseline, this.progress, this.signal);
      const result = await worker<Result>(
        {
          ...request(s, state),
          base: baseline,
          additional: a.additional?.map(({ focus, runtime }) => ({ focus, runtime })),
          op: 'verify',
          candidate: proof,
          target: a.focus,
          runtimeTarget: a.runtime,
          diff: patch,
          build: a.build,
          runs: o.runs ?? s.request.runs,
          gain: o.gain ?? s.request.gain,
        },
        this.progress,
        this.signal,
      );
      for (const path of paths)
        if (hash(readFileSync(safe(proof, path))) !== files[path]![1])
          throw new Error('Build changed submitted sources');
      if (a.build) {
        for (const artifact of a.artifacts ?? []) {
          if (!existsSync(join(proof, artifact)) || existsSync(join(state, 'base', artifact)))
            throw new Error('Missing or conflicting build artifact ' + artifact);
          seal(artifact);
        }
      }
      a.files = files;
      a.result = result;
    } catch (e) {
      if (this.signal?.aborted) {
        a.result = {
          status: 'inconclusive',
          reason: 'Verification cancelled. The edited copy is available for another check.',
        };
        v.save(s);
        report(s, state, best(s)?.id);
        throw new Error(
          'Verification cancelled. Resume with fast-anything verify --session ' +
            s.id +
            ' --attempt ' +
            a.id,
        );
      }
      const reason = errorText(e);
      const missing =
        /no replayable calls were recorded|unstable or unavailable original|inconclusive replay|missing or partial write trace|insufficient whole-workload evidence/i;
      a.result = { status: missing.test(reason) ? 'inconclusive' : 'rejected', reason };
    }
    a.verifiedAt = new Date().toISOString();
    this.progress(a.id + ' · ' + a.result.status + ' · ' + a.result.reason.split('\n')[0]);
    v.save(s);
    report(s, state, best(s)?.id);
  }
}
