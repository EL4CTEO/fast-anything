// fast-anything harness for Node.js (JavaScript and TypeScript). Started inside a source tree:
//     node harness.mjs
// It reads one JSON request per line on stdin and answers each with one JSON line on stdout (the
// protocol of fa_core::protocol). Anything the program prints goes to stderr, so the channel stays clean.
//
// The main thread only talks to the outside and keeps time. The code under test runs in a worker
// thread, so a call that never returns can be stopped (reply: ok false, error "timeout") without
// losing the harness: the worker is terminated and a fresh one is started with the same handles.
// A worker that dies on its own (a timer that throws, a rejected promise nobody handles, process.exit in a
// callback) is noticed at once: the next request starts a fresh one, so it is never blamed for the crash.
import { Worker, isMainThread, parentPort, workerData } from 'node:worker_threads';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import fs from 'node:fs';
import path from 'node:path';
import util from 'node:util';

// The real clock and timers, taken before anything is patched: the harness's own timing and its call
// timeout never go through the pinned world.
const pin = createRequire(import.meta.url)('./pin.cjs');

const PROTOCOL_VERSION = 1;
// how long a file may take to load; FAST_HARNESS_LOAD_TIMEOUT_S changes it (the tests use a short one)
const LOAD_TIMEOUT_MS = (Number(process.env.FAST_HARNESS_LOAD_TIMEOUT_S) || 60) * 1000;
const isTypeScriptFile = (file) => /\.[cm]?tsx?$/i.test(file);

if (isMainThread) await supervise();
else await work();

// ---------------------------------------------------------------------------------------- main thread

// The protocol uses LF as its only record delimiter. Node's readline also
// splits on U+2028 and U+2029, which are valid characters inside JSON strings.
async function* requests(input) {
  input.setEncoding('utf8');
  let partial = '';
  for await (const chunk of input) {
    let start = 0;
    for (let end = chunk.indexOf('\n'); end !== -1; end = chunk.indexOf('\n', start)) {
      yield partial + chunk.slice(start, end);
      partial = '';
      start = end + 1;
    }
    partial += chunk.slice(start);
  }
  if (partial) yield partial;
}

async function supervise() {
  // The protocol goes out on the real stdout; everything else the program prints goes to stderr.
  const channel = 1;
  const stderrWrite = process.stderr.write.bind(process.stderr);
  process.stdout.write = (chunk, encoding, callback) => stderrWrite(chunk, encoding, callback);

  function send(object) {
    const buffer = Buffer.from(JSON.stringify(object) + '\n', 'utf8');
    let offset = 0;
    while (offset < buffer.length) {
      try {
        offset += fs.writeSync(channel, buffer, offset, buffer.length - offset);
      } catch (error) {
        if (error && error.code === 'EAGAIN') continue; // a full pipe: wait for the reader
        throw error;
      }
    }
  }

  const loads = []; // [{handle, request}] already served, to be replayed in a fresh worker
  let nextHandle = 0;
  let sessionPin = null; // the world of this session: set by `hello`, the default one without it
  let worker = null;
  let dead = false; // the worker ended by itself (or was stopped): the next request needs a fresh one
  let waiting = null; // { resolve, id }
  let nextId = 0;
  sessionPin = pin.normalizePin(null);

  function start() {
    dead = false;
    worker = new Worker(fileURLToPath(import.meta.url), {
      workerData: { cwd: process.cwd(), pin: sessionPin },
      stdout: true,
      stderr: true,
    });
    const mine = worker;
    let reported = false;
    mine.stdout.on('data', (chunk) => stderrWrite(chunk));
    mine.stderr.on('data', (chunk) => stderrWrite(chunk));
    mine.on('message', (message) => {
      if (mine === worker && waiting && waiting.id === message.id) {
        const done = waiting;
        waiting = null;
        done.resolve({ reply: message.reply });
      }
    });
    // 'error' and 'exit' both mean the worker is gone: whoever waits is told, and nobody waiting is told on stderr
    const gone = (text) => {
      if (mine !== worker || reported) return;
      reported = true;
      dead = true;
      if (waiting) {
        const done = waiting;
        waiting = null;
        done.resolve({ crashed: text });
      } else
        stderrWrite(`fast-anything harness: the code under test stopped after its last answer: ${text}\n`);
    };
    // An uncaught error ends the worker and 'exit' follows it. Whoever waits is told at 'exit': by then every
    // answer the worker had already posted has been delivered, so a call that answered and crashed right after
    // keeps its answer. Told at 'error', it could lose it: the two arrive on different ports, in either order.
    let crash = null;
    mine.on('error', (error) => {
      if (mine !== worker) return;
      dead = true;
      if (crash === null) crash = error && error.message ? error.message : String(error);
    });
    mine.on('exit', (code) =>
      gone(crash !== null ? crash : `the code under test ended the process (exit code ${code})`),
    );
  }

  /** Sends one request to the worker; resolves with its reply, or says it timed out or crashed. */
  function ask(request, timeoutMs) {
    return new Promise((resolve) => {
      const id = ++nextId;
      let timer = null;
      const finish = (value) => {
        if (timer) clearTimeout(timer);
        resolve(value);
      };
      waiting = { id, resolve: finish };
      if (timeoutMs > 0) {
        timer = setTimeout(() => {
          if (waiting && waiting.id === id) {
            waiting = null;
            resolve({ timeout: true });
          }
        }, timeoutMs);
      }
      worker.postMessage({ id, request });
    });
  }

  async function restart() {
    const old = worker;
    worker = null;
    waiting = null;
    try {
      if (old) await old.terminate();
    } catch {
      // already gone
    }
    start();
    for (const { handle, request } of loads) await ask({ ...request, handle }, LOAD_TIMEOUT_MS);
  }

  /**
   * A worker that is alive: the first one (made when the first call comes, so it is born in the pinned world
   * of the session), or a fresh one (with the loaded functions again) when the last one ended on its own.
   */
  async function ready() {
    if (!worker) start();
    else if (dead) await restart();
  }

  for await (const line of requests(process.stdin)) {
    if (!line.trim()) continue;
    let request;
    try {
      request = JSON.parse(exactSeeds(line));
    } catch (error) {
      send({ ok: false, error: `the request is not JSON: ${error.message}` });
      continue;
    }
    switch (request.op) {
      case 'hello': {
        if ((request.version || 0) > PROTOCOL_VERSION)
          send({
            ok: false,
            error: `protocol version ${request.version} is newer than this harness knows`,
          });
        else {
          sessionPin = pin.normalizePin(request.pin);
          // a worker born before this pin (a second hello) lives in another world: it goes, with what it loaded
          if (worker && loads.length === 0) {
            const old = worker;
            worker = null;
            waiting = null;
            try {
              await old.terminate();
            } catch {
              // already gone
            }
          }
          send({
            ok: true,
            language: looksLikeTypeScript() ? 'typescript' : 'javascript',
            runtime: process.versions.node,
          });
        }
        break;
      }
      case 'bye': {
        send({ ok: true });
        try {
          const old = worker;
          worker = null; // its ending is expected: nobody is told
          if (old) await old.terminate();
        } catch {
          // exiting anyway
        }
        process.exit(0);
        break;
      }
      case 'load': {
        await ready();
        const handle = ++nextHandle;
        const outcome = await ask({ ...request, handle }, LOAD_TIMEOUT_MS);
        if (outcome.reply) {
          if (outcome.reply.ok) loads.push({ handle, request });
          send(outcome.reply);
        } else {
          send({
            ok: false,
            error: outcome.timeout
              ? 'timeout: the file did not finish loading'
              : outcome.crashed || 'the module could not be loaded',
          });
          await restart();
        }
        break;
      }
      case 'call':
      case 'bench': {
        await ready();
        const limit =
          request.op === 'call'
            ? Number(request.timeout_s) * 1000
            : (Number(request.min_time_s) || 0) * 20000 + 30000;
        const outcome = await ask(request, limit > 0 ? limit : 0);
        if (outcome.reply) send(outcome.reply);
        else if (outcome.timeout) {
          send({ ok: false, error: 'timeout' });
          await restart();
        } else {
          send({ ok: false, error: outcome.crashed || 'the harness lost the code under test' });
          await restart();
        }
        break;
      }
      default:
        send({ ok: false, error: `unknown request ${request.op}` });
    }
  }
  try {
    const old = worker;
    worker = null;
    if (old) await old.terminate();
  } catch {
    // the input ended
  }
  process.exit(0);
}

/**
 * A seed is a 64-bit integer and JSON.parse reads numbers as doubles: past 2^53 two seeds would become the same one.
 * A seed written with 16 digits or more is turned into a string first (pin.cjs reads it back exactly).
 */
function exactSeeds(line) {
  return line.includes('"seed"') ? line.replace(/("seed"\s*:\s*)(\d{16,})(?![\d.eE])/g, '$1"$2"') : line;
}

/** Whether the folder looks like a TypeScript project: a tsconfig.json, or .ts files at its top or in src. */
function looksLikeTypeScript() {
  try {
    if (fs.existsSync('tsconfig.json')) return true;
    for (const folder of ['.', 'src']) {
      if (
        fs.existsSync(folder) &&
        fs.readdirSync(folder).some((name) => /\.[cm]?ts$/i.test(name) && !/\.d\.[cm]?ts$/i.test(name))
      )
        return true;
    }
  } catch {
    // unreadable folder: say JavaScript
  }
  return false;
}

// ---------------------------------------------------------------------------------------- the worker

async function work() {
  const require = createRequire(import.meta.url);
  // Start the configured compiler on a constant, project-independent module.
  // No application code is loaded until after the replay restrictions below.
  // Even a warm tsx cache must initialize the compiler for new trial sources.
  if (process.execArgv.includes('tsx') || process.execArgv.includes('tsx/esm')) {
    await import('./compiler-ready.mts');
  } else if (process.execArgv.includes('tsx/cjs')) {
    require('./compiler-ready.cts');
  }
  const wire = require('./wire.cjs');
  const wrap = require('./wrap.cjs');
  const effects = require('./effects.cjs');
  const outside = require('./outside.cjs');
  const sandbox = require('./sandbox.cjs');
  const workers = require('./workers.cjs');
  const hr = pin.real.hrtimeBigint; // the harness times itself with the real clock, never the pinned one
  const root = workerData.cwd;
  const flags = JSON.parse(process.env.FAST_HARNESS_BUILD_FLAGS || '{}');
  delete process.env.FAST_HARNESS_BUILD_FLAGS;
  for (const [name, value] of Object.entries(flags)) {
    if (!wrap.buildFlags.includes(name) || typeof value !== 'boolean')
      throw new Error('Invalid recorded build flag');
    if (Object.hasOwn(globalThis, name)) {
      if (Object.getOwnPropertyDescriptor(globalThis, name)?.value !== value)
        throw new Error('Conflicting build flag ' + name);
    } else {
      Object.defineProperty(globalThis, name, {
        value,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
  }
  const sessionPin = pin.normalizePin(workerData.pin);
  sandbox.guardChannel();

  // Every project module that loads gets a registry of its top-level names appended, so a function that is
  // not exported can be reached, and classes can be found again when values are rebuilt.
  const registry = new Map();
  globalThis.__faBind = {
    expose(file, names) {
      registry.set(wrap.fold(path.normalize(file)), names);
      classCache.clear();
    },
    fn() {},
    member() {},
    miss() {},
  };
  const classCache = new Map();
  const cfg = { root, exclude: [], mode: 'expose', targets: [], timing: false };
  const rewriter = wrap.makeRewriter(cfg);
  wrap.installRewriter(rewriter, cfg, {
    loading: (delta) => outside.loading(delta),
    onLoaded: (url) => outside.moduleImported(url),
  });
  // the outside world is closed for everything that runs here: see closed.cjs
  effects.closeWorld();
  outside.configure(null, effects);
  outside.guardExtensions();
  const displayPath = (f) => rewriter.project.rel(path.resolve(f)) || wrap.posix(path.resolve(f));
  outside.patchBuiltins({ files: true, displayPath });
  outside.installLoadPatching();
  outside.close(displayPath, root);
  // worker threads the project starts are closed and pinned too, and tell this thread what they were refused
  const board = workers.makeBoard();
  workers.install({ root, board });
  // while edge cases are derived the sandbox goes over the closed world: its refusals are the ones the code meets
  if (process.env.FAST_PROBE_EDGE_SANDBOX === '1') sandbox.block();
  // the pinned world goes in last of the harness's own modules and before any module of the project is loaded
  pin.install(sessionPin);

  const handles = new Map();

  function classOf(name) {
    if (classCache.has(name)) return classCache.get(name);
    let found;
    for (const names of registry.values()) {
      const getter = names[name];
      if (!getter) continue;
      try {
        const value = getter();
        if (typeof value === 'function' && wire.isClass(value) && value.name === name) {
          found = value;
          break;
        }
      } catch {
        // not initialised
      }
    }
    if (found) classCache.set(name, found);
    return found;
  }

  const isPromise = (v) =>
    v !== null && (typeof v === 'object' || typeof v === 'function') && typeof v.then === 'function';

  const typeOf = (error) => {
    if (error !== null && typeof error === 'object') {
      const proto = Object.getPrototypeOf(error);
      if (proto && proto.constructor && proto.constructor.name) return proto.constructor.name;
    }
    return error === null ? 'null' : typeof error;
  };
  /** The text without the place of this copy: the original and the candidate live in different folders. */
  const placeless = (text) => {
    for (const form of [root, JSON.stringify(root).slice(1, -1), root.replaceAll('\\', '/')])
      text = text.replaceAll(form, '<project>');
    return text;
  };
  /** What an error carries besides its type and message: `code`, `errno`, a cause, the fields a program gave it. */
  const detailOf = (error) => {
    if (error === null || typeof error !== 'object') return undefined;
    try {
      const { fields } = wire.encode(error);
      return fields && Object.keys(fields).some((k) => k !== 'message')
        ? JSON.parse(placeless(JSON.stringify(fields)))
        : undefined;
    } catch {
      return undefined; // it cannot be written down: the type and the message still count
    }
  };
  const messageOf = (error) =>
    placeless(
      String(
        error !== null && typeof error === 'object' && error.message !== undefined ? error.message : error,
      ),
    );

  /** Finds the function a dotted name points at: how to call it and what `this` is. */
  function resolve(namespace, file, name) {
    const names = registry.get(wrap.fold(path.normalize(file)));
    const segments = name.split('.');
    let holder;
    const getter = names && names[segments[0]];
    if (getter) {
      try {
        holder = getter();
      } catch {
        holder = undefined;
      }
    }
    if (holder === undefined) {
      holder = namespace[segments[0]];
      if (
        holder === undefined &&
        namespace.default &&
        (typeof namespace.default === 'object' || typeof namespace.default === 'function')
      )
        holder = namespace.default[segments[0]];
    }
    if (holder === undefined) throw new Error(`${segments[0]} is not defined in ${file}`);
    if (segments.length === 1) {
      if (typeof holder !== 'function') throw new Error(`${name} is not a function`);
      return { fn: holder, kind: 'function', holder: undefined };
    }
    for (const seg of segments.slice(1, -1)) {
      const next =
        holder && (holder[seg] !== undefined ? holder[seg] : holder.prototype && holder.prototype[seg]);
      if (next === undefined || next === null) throw new Error(`${seg} was not found on ${segments[0]}`);
      holder = next;
    }
    const last = segments[segments.length - 1];
    let owner = null;
    let kind = 'static';
    if (wrap.ownsMember(holder, last)) owner = holder;
    else if (
      typeof holder === 'function' &&
      holder.prototype &&
      Object.prototype.hasOwnProperty.call(holder.prototype, last)
    ) {
      owner = holder.prototype;
      kind = 'method';
    } else if (holder && typeof holder === 'object' && last in holder) owner = holder;
    if (!owner) throw new Error(`${last} was not found on ${segments.slice(0, -1).join('.')}`);
    const desc = Object.getOwnPropertyDescriptor(owner, last);
    let fn = desc && 'value' in desc ? desc.value : desc && desc.get;
    if (typeof fn !== 'function') fn = owner[last];
    if (typeof fn !== 'function') throw new Error(`${name} is not a function`);
    return { fn, kind: owner === holder && typeof holder !== 'function' ? 'function' : kind, holder };
  }

  async function load(request) {
    const target = request.target || {};
    const abs = path.resolve(root, target.file || '');
    let namespace;
    effects.takeIdle();
    workers.takeRefusals(board);
    try {
      namespace = await import(pathToFileURL(abs).href);
    } catch (error) {
      return {
        ok: false,
        error: `${target.file} could not be loaded: ${error && error.message ? error.message : error}`,
      };
    }
    let found;
    try {
      found = resolve(namespace, abs, target.name || '');
    } catch (error) {
      return { ok: false, error: `${target.name} was not found in ${target.file}: ${error.message}` };
    }
    handles.set(request.handle, { ...found, file: abs });
    const reply = {
      ok: true,
      handle: request.handle,
      language: isTypeScriptFile(abs) ? 'typescript' : 'javascript',
    };
    // what the module reached for while it loaded and was refused (a database file it opens, a request it makes)
    effects.absorb(workers.takeRefusals(board).lines);
    const refusedAtLoad = effects.takeIdle();
    if (!refusedAtLoad.effects_ok) Object.assign(reply, refusedAtLoad);
    return reply;
  }

  /** Fresh copies of the recorded inputs: arguments, then the receiver. */
  function inputsOf(entry, input) {
    const decoder = new wire.Decoder(classOf);
    const args = (input.args || []).map((w) => decoder.dec(w));
    // Snapshot before decoding the receiver, which may have its own internal aliases.
    const sharedArgs = decoder.refs.size > 0;
    const hasThis = input.this !== undefined && input.this !== null;
    const thisValue = hasThis ? decoder.dec(input.this) : undefined;
    const receiver = entry.kind === 'static' ? entry.holder : thisValue;
    return { args, receiver, hasThis, thisValue, sharedArgs };
  }

  const isPlain = (v) =>
    v !== null && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype;
  const plainArray = (v) => Array.isArray(v) && Object.getPrototypeOf(v) === Array.prototype;

  /**
   * Hands the call the containers the previous call got, holding this call's values. A caller may fill the
   * same array again and ask once more, so an answer remembered by the identity of an argument is wrong here.
   */
  function reuseContainers(entry, { args, sharedArgs }) {
    const last = entry.lastArgs;
    // A shared value is encoded at its first occurrence (arguments precede the receiver).
    // Never refill it or save it for the next call: two slots could overwrite the same container.
    if (sharedArgs) {
      entry.lastArgs = undefined;
      return;
    }
    entry.lastArgs = args;
    if (!last) return;
    for (let i = 0; i < args.length && i < last.length; i++) {
      const [old, now] = [last[i], args[i]];
      if (
        old === null ||
        typeof old !== 'object' ||
        Object.isFrozen(old) ||
        Object.isSealed(old) ||
        !Object.isExtensible(old)
      )
        continue;
      try {
        if (plainArray(old) && plainArray(now)) {
          for (const key of Object.keys(old)) delete old[key];
          old.length = now.length;
          for (let k = 0; k < now.length; k++) old[k] = now[k];
        } else if (isPlain(old) && isPlain(now)) {
          for (const key of Object.keys(old)) delete old[key];
          for (const key of Object.keys(now))
            Object.defineProperty(old, key, Object.getOwnPropertyDescriptor(now, key));
        } else if (
          (old instanceof Map && now instanceof Map) ||
          (old instanceof Set && now instanceof Set)
        ) {
          old.clear();
          for (const item of now) old instanceof Map ? old.set(item[0], item[1]) : old.add(item);
        } else continue;
        args[i] = old;
      } catch {
        // a container that cannot be filled again: the call gets the fresh one
      }
    }
  }

  const answered = new WeakSet(); // containers an earlier call returned

  /**
   * What a returned value shows its caller beyond its data: places that cannot be changed any more, places
   * that hold an argument itself, empty slots and named properties of an array, and containers an earlier call already returned (changing one changes the other).
   */
  function look(value, args) {
    const traits = [];
    const reused = [];
    // an argument, or a value directly inside one, handed back as it is and not as a copy
    const given = new Map();
    args.forEach((arg, i) => {
      if (arg === null || typeof arg !== 'object' || given.has(arg) || util.types.isProxy(arg)) return;
      given.set(arg, `argument ${i + 1}`);
      const inside = Array.isArray(arg)
        ? arg.slice(0, 4096)
        : isPlain(arg)
          ? Object.values(arg).slice(0, 4096)
          : [];
      for (const v of inside)
        if (v !== null && typeof v === 'object' && !given.has(v)) given.set(v, `part of argument ${i + 1}`);
    });
    const queue = [[value, '$']];
    const seen = new Set();
    for (let n = 0; n < queue.length && n < 64; n++) {
      const [v, at] = queue[n];
      if (v === null || typeof v !== 'object' || seen.has(v) || util.types.isProxy(v)) continue;
      seen.add(v);
      const list = Array.isArray(v);
      if (
        !list &&
        !isPlain(v) &&
        !(v instanceof Map) &&
        !(v instanceof Set) &&
        !(v instanceof Date) &&
        !ArrayBuffer.isView(v)
      )
        continue;
      if (Object.isFrozen(v) && !ArrayBuffer.isView(v)) traits.push(`frozen ${at}`);
      else if (Object.isSealed(v)) traits.push(`sealed ${at}`);
      else if (!Object.isExtensible(v)) traits.push(`fixed ${at}`);
      if (list) {
        // keys of an array come in index order first, then the named ones
        const keys = Object.keys(v);
        let named = keys.length;
        while (named > 0 && !/^\d+$/.test(keys[named - 1])) named--;
        if (named < v.length) traits.push(`empty slots in ${at}`); // `forEach` skips them, unlike undefined
        for (let k = keys.length - 1; k >= named; k--) {
          let text = '?';
          try {
            const field = Object.getOwnPropertyDescriptor(v, keys[k]);
            text = 'value' in field ? JSON.stringify(wire.encode(field.value)).slice(0, 200) : 'accessor';
          } catch {
            // the name alone still counts
          }
          traits.push(`named ${at}.${keys[k]}=${text}`);
        }
      }
      if (given.has(v)) traits.push(`${given.get(v)} at ${at}`);
      else {
        if (answered.has(v)) reused.push(at);
        else answered.add(v);
      }
      if (list) for (let k = 0; k < v.length && k < 8; k++) queue.push([v[k], `${at}[${k}]`]);
      else if (isPlain(v))
        for (const key of Object.keys(v).slice(0, 16)) {
          const field = Object.getOwnPropertyDescriptor(v, key);
          if ('value' in field) queue.push([field.value, `${at}.${key}`]);
        }
    }
    return { traits, reused };
  }

  function invoke(entry, inputs, ctx) {
    return effects.run(ctx, () => Reflect.apply(entry.fn, inputs.receiver, inputs.args));
  }

  async function call(request) {
    const entry = handles.get(request.handle);
    if (!entry) return { ok: false, error: `unknown handle ${request.handle}` };
    const input = request.case || {};
    let inputs;
    try {
      inputs = inputsOf(entry, input);
    } catch (error) {
      return { ok: false, error: `the recorded inputs cannot be rebuilt: ${messageOf(error)}` };
    }
    reuseContainers(entry, inputs);
    let before;
    try {
      const watched = inputs.hasThis ? [...inputs.args, inputs.thisValue] : inputs.args;
      before = JSON.stringify(wire.encodeAll(watched));
    } catch {
      before = null;
    }
    workers.takeRefusals(board); // what a worker of an earlier call was refused since is not this call's
    const started = hr();
    let raised = null;
    let didRaise = false;
    let waited = false;
    let value;
    const stubbed = request.mode === 'stubbed';
    const ctx = effects.newWorld(stubbed ? 'stubbed' : 'pure', input.effects || []);
    const restoreEnv = stubbed ? effects.applyEnv(ctx) : null;
    try {
      value = invoke(entry, inputs, ctx);
      waited = isPromise(value);
      if (waited) value = await value;
    } catch (error) {
      raised = error;
      didRaise = true;
    } finally {
      if (restoreEnv) restoreEnv();
    }
    const dur = Number(hr() - started) / 1e9;
    const reply = { ok: true, dur_s: dur };
    try {
      if (didRaise)
        reply.raised = { type: typeOf(raised), message: messageOf(raised), detail: detailOf(raised) };
      else reply.result = wire.encode(value);
    } catch (error) {
      return { ok: false, error: `the result cannot be written down: ${messageOf(error)}` };
    }
    try {
      const seen = didRaise ? { traits: [], reused: [] } : look(value, inputs.args);
      if (waited) seen.traits.unshift('promise');
      if (seen.traits.length) reply.traits = seen.traits;
      if (seen.reused.length) reply.reused = seen.reused;
    } catch {
      // a value that cannot be looked at further: its data still counts
    }
    if (before !== null) {
      try {
        const watched = inputs.hasThis ? [...inputs.args, inputs.thisValue] : inputs.args;
        const after = wire.encodeAll(watched);
        const afterArgs = inputs.hasThis ? after.slice(0, -1) : after;
        const beforeAll = JSON.parse(before);
        const beforeArgs = inputs.hasThis ? beforeAll.slice(0, -1) : beforeAll;
        if (JSON.stringify(afterArgs) !== JSON.stringify(beforeArgs)) reply.args_after = afterArgs;
        if (
          inputs.hasThis &&
          JSON.stringify(after[after.length - 1]) !== JSON.stringify(beforeAll[beforeAll.length - 1])
        )
          reply.this_after = after[after.length - 1];
      } catch {
        // an input that cannot be written again is reported as unchanged
      }
    }
    effects.absorb(workers.takeRefusals(board).lines, ctx);
    Object.assign(reply, effects.outcome(ctx));
    return reply;
  }

  async function bench(request) {
    const entry = handles.get(request.handle);
    if (!entry) return { ok: false, error: `unknown handle ${request.handle}` };
    const input = request.case || {};
    const minTime = Number(request.min_time_s) || 0;
    const maxIters = Math.max(1, Number(request.max_iters) || 1);
    let size = 1000;
    try {
      size = JSON.stringify([input.args, input.this]).length + 1;
    } catch {
      // keep the guess
    }
    const perBatchCap = Math.max(1, Math.min(1024, Math.floor((8 * 1024 * 1024) / size)));
    let iters = 0;
    let total = 0n;
    let batch = 1;
    const budgetStart = hr();
    const stubbed = request.mode === 'stubbed';
    const restoreEnv = stubbed ? effects.applyEnv(effects.newWorld('stubbed', input.effects || [])) : null;
    const refused = [];
    let refusedAny = false;
    workers.takeRefusals(board);
    const pureWorld = effects.newWorld('pure', []); // nothing is handed out in pure mode, so one world serves every run
    try {
      while (iters < maxIters) {
        const n = Math.min(batch, maxIters - iters, perBatchCap);
        const prepared = [];
        try {
          for (let i = 0; i < n; i++) prepared.push(inputsOf(entry, input));
        } catch (error) {
          return { ok: false, error: `the recorded inputs cannot be rebuilt: ${messageOf(error)}` };
        }
        const t0 = hr();
        for (const inputs of prepared) {
          pin.again(); // every run of the call starts in the same world, without the timers the last run left
          try {
            const ctx = stubbed ? effects.newWorld('stubbed', input.effects || []) : pureWorld;
            try {
              const out = invoke(entry, inputs, ctx);
              if (isPromise(out)) await out;
            } finally {
              if (ctx.refusedAny) {
                refusedAny = true;
                for (const line of ctx.refused)
                  if (refused.length < 5 && !refused.includes(line)) refused.push(line);
              }
            }
          } catch {
            // a call that raises is still a call
          }
        }
        const took = hr() - t0;
        total += took;
        iters += n;
        if (Number(total) / 1e9 >= minTime) break;
        if (Number(hr() - budgetStart) / 1e9 > minTime * 20 + 20) break; // something is wrong: do not run forever
        const perCall = Number(took) / n / 1e9;
        // grow the batch so one batch lasts a few milliseconds
        batch = perCall > 0 ? Math.max(1, Math.min(perBatchCap, Math.ceil(0.005 / perCall))) : perBatchCap;
      }
    } finally {
      if (restoreEnv) restoreEnv();
    }
    for (const line of workers.takeRefusals(board).lines) {
      refusedAny = true;
      if (refused.length < 5 && !refused.includes(line)) refused.push(line);
    }
    const reply = { ok: true, iters, total_s: Number(total) / 1e9, effects_ok: !refusedAny };
    if (refused.length) reply.refused = refused;
    return reply;
  }

  parentPort.on('message', async ({ id, request }) => {
    let reply;
    // every load, call and bench run starts in its pin: the session's, or the one the case carries
    const casePin =
      request.op !== 'load' && request.case && request.case.pin
        ? pin.normalizePin(request.case.pin)
        : sessionPin;
    pin.begin(casePin, request.op === 'load' ? 'load' : 'run');
    workers.setPin(casePin);
    try {
      if (request.op === 'load') reply = await load(request);
      else if (request.op === 'call') reply = await call(request);
      else if (request.op === 'bench') reply = await bench(request);
      else reply = { ok: false, error: `unknown request ${request.op}` };
    } catch (error) {
      reply = { ok: false, error: `the harness failed: ${messageOf(error)}` };
    } finally {
      pin.end(sessionPin);
    }
    parentPort.postMessage({ id, reply });
  });
}
