// fast-anything probe for Node.js (JavaScript and TypeScript). Preloaded with NODE_OPTIONS=--require.
// It does nothing unless FAST_PROBE_SPEC names a ProbeSpec file, never throws into the program, and
// writes probe-<pid>.json (profile, census) and cases-<pid>.jsonl (capture) into spec.out_dir at exit.
// Child node processes inherit the environment and write their own files; worker threads write
// probe-<pid>-w<threadId>.json. See fa_core::protocol for the format.
"use strict";

if (!process.env.FAST_PROBE_SPEC || globalThis.__faProbeLoaded) return;
const began = Date.now(); // loading the probe takes a while that is not the program's

const fs = require("node:fs");
const path = require("node:path");

// The originals, taken before anything is hooked: the probe's own file writes must not be timed.
const io = {
  readFileSync: fs.readFileSync,
  writeFileSync: fs.writeFileSync,
  renameSync: fs.renameSync,
  mkdirSync: fs.mkdirSync,
  existsSync: fs.existsSync,
  readSync: fs.readFileSync,
  statSync: fs.statSync,
  readdirSync: fs.readdirSync,
  dateNow: Date.now,
};
const MAX_WRITES = 20000; // fa_core::protocol::MAX_WRITES
const MAX_DIGEST_FILE = 16 * 1024 * 1024; // a bigger file is only measured

let spec = null;
try {
  // a seed is a 64-bit integer: written with 16 digits or more it is read as text, so that no two seeds become one
  spec = JSON.parse(io.readFileSync(process.env.FAST_PROBE_SPEC, "utf8").replace(/("seed"\s*:\s*)(\d{16,})(?![\d.eE])/g, '$1"$2"'));
} catch {
  // an unreadable spec switches the probe off
}
if (!spec || typeof spec !== "object" || (spec.version || 1) > 1 || !spec.out_dir) return;
// the same defaults as the Rust side (fa_core::protocol::ProbeSpec)
if (spec.io === undefined) spec.io = true;
if (spec.limit === undefined) spec.limit = 300;
// the thread Node starts for module.register() hooks inherits NODE_OPTIONS: it has nothing to measure
if (require("node:worker_threads").isInternalThread) return;
globalThis.__faProbeLoaded = true;

try {
  start();
} catch (error) {
  // the probe must never stop the program
  if (process.env.FAST_PROBE_DEBUG) process.stderr.write(`fast-anything probe: ${error && error.stack}\n`);
}

function start() {
  const { isMainThread, threadId } = require("node:worker_threads");
  const nodeModule = require("node:module");
  const wrap = require("./wrap.cjs");
  const mode = spec.mode || "profile";
  // timing outside calls (or listing the writes) is the only profile work that needs outside.cjs: without it the file is not even loaded
  const noOutside = { loading() {}, moduleLoaded() {}, moduleImported() {} };
  const outside = mode === "profile" && !spec.io && !spec.writes ? noOutside : require("./outside.cjs");
  if (spec.seed !== undefined && spec.seed !== null) seedRandomness();
  if (outside.setRoot) outside.setRoot(spec.root); // a project that sits under the temporary folder is still the project

  const hr = process.hrtime.bigint;
  const startedAt = hr();
  // From the start of the command to here, for the process fast-anything started itself.
  const boot = spec.started_us && spec.starter === process.ppid && require("node:worker_threads").isMainThread
    ? Math.max(0, began / 1e3 - spec.started_us / 1e6) : null;
  let watchedFrom = null; // when the CPU profile began
  const project = new wrap.Project(spec.root, spec.exclude);
  const notes = [];
  const note = (text) => {
    if (notes.length < 200 && !notes.includes(text)) notes.push(text);
  };
  const pid = process.pid;
  // A later subprocess can reuse a PID in the same scan. Keep both files of
  // a capture together even if only one file from the earlier run survived.
  const stem = isMainThread ? String(pid) : `${pid}-w${threadId}`;
  let reportFile, casesFile;
  for (let attempt = 0; ; attempt++) {
    const id = attempt === 0 ? stem : `${stem}-r${attempt}`;
    reportFile = path.join(spec.out_dir, `probe-${id}.json`);
    casesFile = path.join(spec.out_dir, `cases-${id}.jsonl`);
    if (!io.existsSync(reportFile) && !io.existsSync(casesFile)) break;
  }

  let session = null; // inspector, profile mode
  let recorder = null; // census and capture
  let finished = false;
  let edgesStarted = false;
  const importsApi = { cjs: [], esm: new Map(), firstParent: new Map(), specs: new Map() };
  let sawTypeScript = false; // a TypeScript file was loaded by this process

  // ---------------------------------------------------------------- profile: CPU sampling

  // Loaders such as tsx keep the .ts URL while collapsing many methods onto
  // the same generated line. Resolve the column in the loader's in-memory
  // map. Only accept coordinates in this exact module. Emitted .js files
  // are handled separately by the app after builds.
  const sourceMaps = new Map();
  const laidOut = new Map(); // modules that got their lines back (layout.cjs), by file
  const layout = (file, text, lead) => {
    try {
      const laid = require("./layout.cjs").relayout(file, text, lead, { codeOnly: wrap.codeOnly, fold: wrap.fold });
      if (!laid) return null;
      // the same file loaded twice (as two URLs, or as two kinds of module) has two texts: neither can be trusted
      laidOut.set(wrap.fold(path.normalize(file)), laidOut.has(wrap.fold(path.normalize(file))) ? null : laid);
      return laid.text;
    } catch {
      return null; // a map that cannot be read: the module stays as the loader made it
    }
  };
  const laidOutOf = (file) => laidOut.get(wrap.fold(path.normalize(file)));
  const sourceLine = (file, frame, fallback) => {
    if (frame.columnNumber < 0 || frame.lineNumber < 0) return fallback;
    try {
      const laid = laidOutOf(file);
      if (laid) return laid.find(frame.lineNumber + 1, frame.columnNumber) || fallback;
      if (!sourceMaps.has(file)) sourceMaps.set(file, require("node:module").findSourceMap?.(file));
      const loc = sourceMaps.get(file)?.findEntry(frame.lineNumber, frame.columnNumber);
      if (!loc?.originalSource || !Number.isSafeInteger(loc.originalLine) || loc.originalLine < 0 ||
          loc.generatedLine !== frame.lineNumber) return fallback;
      const original = wrap.scriptPath(loc.originalSource);
      if (original && path.relative(file, original) === "") return loc.originalLine + 1;
    } catch { /* a missing or invalid map leaves the runtime position intact */ }
    return fallback;
  };

  function startProfiler() {
    const inspector = require("node:inspector");
    session = new inspector.Session();
    session.connect();
    const interval = Math.max(50, Math.round((spec.interval_s > 0 ? spec.interval_s : 0.002) * 1e6));
    session.post("Profiler.enable");
    session.post("Profiler.setSamplingInterval", { interval });
    session.post("Profiler.start");
    watchedFrom = hr();
  }

  function stopProfiler() {
    if (!session) return null;
    let profile = null;
    try {
      session.post("Profiler.stop", (err, result) => {
        if (!err && result) profile = result.profile;
      });
      session.disconnect();
    } catch {
      // no profile
    }
    session = null;
    return profile;
  }

  /** Turns a V8 cpuprofile into functions, edges and stacks. */
  function convertProfile(profile, into) {
    const nodes = profile.nodes;
    const byId = new Map();
    for (const n of nodes) byId.set(n.id, n);
    const parentOf = new Map();
    for (const n of nodes) for (const c of n.children || []) parentOf.set(c, n.id);
    // what the probe itself spends reading the profile at exit (inside node:inspector) is not the program's
    const probeOwn = new Set();
    for (const n of nodes) {
      if (n.callFrame.url === "node:inspector") {
        const todo = [n.id];
        while (todo.length) {
          const id = todo.pop();
          probeOwn.add(id);
          for (const c of (byId.get(id) || {}).children || []) todo.push(c);
        }
      }
    }
    const selfUs = new Map();
    const samples = profile.samples || [];
    const deltas = profile.timeDeltas || [];
    const defaultUs = Math.max(50, Math.round((spec.interval_s || 0.002) * 1e6));
    const weights = new Array(samples.length).fill(0);
    const spacing = [];
    for (let i = 0; i < samples.length; i++) {
      const dt = i + 1 < deltas.length ? deltas[i + 1] : defaultUs;
      if (dt > 0 && i + 1 < deltas.length) spacing.push(dt);
      if (probeOwn.has(samples[i])) continue;
      weights[i] = dt > 0 ? dt : 0;
      selfUs.set(samples[i], (selfUs.get(samples[i]) || 0) + weights[i]);
    }
    // How far apart the samples really were. A busy machine, or a timer coarser than the interval
    // that was asked for, spaces them further apart, and a count of samples is only as good as this.
    if (spacing.length >= 20) {
      spacing.sort((a, b) => a - b);
      const mean = spacing.reduce((a, b) => a + b, 0) / spacing.length;
      into.interval_s = Math.max(mean, spacing[spacing.length >> 1]) / 1e6;
    }
    // Samples that V8 charged to the caller of the function they belong to go back to it (frames.cjs).
    const lineChanges = new Map();
    try {
      const sources = new Map();
      const linesOf = (url) => {
        if (sources.has(url)) return sources.get(url);
        let lines = null;
        try {
          const file = wrap.scriptPath(url);
          const laid = file && laidOutOf(file);
          if (laid) lines = laid.code.split("\n");
          // a loader that rewrites the file moves its lines: the ticks would point at other text
          else if (file && project.describe(file).project && !nodeModule.findSourceMap?.(file)) {
            const st = io.statSync(file);
            if (st.isFile() && st.size <= 4 * 1024 * 1024) {
              // Ignore apparent calls in comments and literals. Blank across line
              // boundaries to cover block comments without moving line ticks.
              const source = io.readFileSync(file, "utf8");
              lines = wrap.codeOnly(source, { jsx: /\.[cm]?[jt]sx$/i.test(file) }).split(/\r?\n/);
            }
          }
        } catch {
          lines = null;
        }
        sources.set(url, lines);
        return lines;
      };
      require("./frames.cjs").recoverLostFrames(profile, selfUs, (i) => weights[i], linesOf, lineChanges);
    } catch (error) {
      if (process.env.FAST_PROBE_DEBUG) process.stderr.write(`fast-anything probe: ${error && error.stack}\n`);
    }
    // order: parents before children
    const root = nodes.find((n) => !parentOf.has(n.id)) || nodes[0];
    const order = [];
    const queue = [root.id];
    while (queue.length) {
      const id = queue.pop();
      order.push(id);
      const n = byId.get(id);
      for (const c of (n && n.children) || []) queue.push(c);
    }
    const subtree = new Map();
    for (let i = order.length - 1; i >= 0; i--) {
      const id = order[i];
      const n = byId.get(id);
      let sum = selfUs.get(id) || 0;
      for (const c of n.children || []) sum += subtree.get(c) || 0;
      subtree.set(id, sum);
    }

    const funcs = [];
    const funcIndex = new Map();
    const funcOfNode = new Map();
    const functionFor = (node) => {
      const cf = node.callFrame;
      const key = `${cf.url}|${cf.lineNumber}|${cf.columnNumber}|${cf.functionName}`;
      let idx = funcIndex.get(key);
      if (idx !== undefined) return idx;
      let entry;
      const special = cf.functionName === "(program)" || cf.functionName === "(idle)" || cf.functionName === "(garbage collector)";
      if (special) entry = { file: "<v8>", line: 0, name: cf.functionName, project: false, package: null };
      else if (!cf.url) entry = { file: "<built-in>", line: Math.max(0, cf.lineNumber + 1), name: cf.functionName || "(anonymous)", project: false, package: null };
      else if (cf.url.startsWith("node:") || cf.url.startsWith("wasm:")) {
        entry = { file: cf.url, line: Math.max(0, cf.lineNumber + 1), name: cf.functionName || "(anonymous)", project: false, package: null };
      } else {
        const file = wrap.scriptPath(cf.url);
        let line = Math.max(0, cf.lineNumber + 1);
        if (file) {
          const d = project.describe(file);
          const top = !cf.functionName && cf.lineNumber === 0 && cf.columnNumber === 0;
          const laid = d.project && !top && laidOutOf(file);
          if (laid && !laid.find(cf.lineNumber + 1, cf.columnNumber)) {
            // a helper the loader added (what an exported name is read through): its time goes to its callers
            entry = { file: "<loader>", line: 0, name: cf.functionName || "(anonymous)", project: false, package: null };
            idx = funcs.length;
            funcs.push({ ...entry, self_s: 0, total_s: 0, calls: null, distinct_args: null });
            funcIndex.set(key, idx);
            return idx;
          }
          if (d.project && !top) line = sourceLine(file, cf, line);
          const name = top ? "(module)" : d.project ? wrap.qualify(file, cf.functionName, line) : cf.functionName || "(anonymous)";
          entry = { file: d.file, line, name, project: d.project, package: d.package };
        } else entry = { file: cf.url, line, name: cf.functionName || "(anonymous)", project: false, package: null };
      }
      idx = funcs.length;
      funcs.push({ ...entry, self_s: 0, total_s: 0, calls: null, distinct_args: null });
      funcIndex.set(key, idx);
      return idx;
    };
    // The probe's own functions (our hooks sit between the program and what it calls) are transparent: what they
    // call counts for the program's frames above them. The time they spend themselves is not the program's: it is
    // reported under one made-up function, "(probe)", so it can be told from the program's own.
    let probeFunc = -1;
    const probeFunction = () => {
      if (probeFunc < 0) {
        probeFunc = funcs.length;
        funcs.push({ file: "<fast-anything>", line: 0, name: "(probe)", project: false, package: null, self_s: 0, total_s: 0, calls: null, distinct_args: null });
      }
      return probeFunc;
    };
    const rtPrefix = wrap.fold(wrap.posix(__dirname)) + "/";
    const probeFrames = new Map();
    const isProbeFrame = (n) => {
      const url = n.callFrame.url;
      if (!url) return false;
      let known = probeFrames.get(url);
      if (known === undefined) {
        const file = wrap.scriptPath(url);
        known = !!file && wrap.fold(wrap.posix(file)).startsWith(rtPrefix);
        probeFrames.set(url, known);
      }
      return known;
    };
    // what the probe's own code calls for its own use (a regular expression, the clock it times with) is the probe's too
    const probeInternal = new Set();
    const OWN_CALLS = /^(?:RegExp: |hrtimeBigInt$|hrtime$)/;
    for (const id of order) {
      const n = byId.get(id);
      if (n === root || !OWN_CALLS.test(n.callFrame.functionName || "")) continue;
      const parentId = parentOf.get(id);
      const parent = byId.get(parentId);
      if (parent && (isProbeFrame(parent) || probeInternal.has(parentId))) probeInternal.add(id);
    }
    const isProbeOwn = (n) => isProbeFrame(n) || probeInternal.has(n.id);
    // A hook calls the real thing on a line marked /*fa:real*/: the time spent there (a database working on a
    // statement, a module being compiled) is the program's, even though the sample sits in the hook's frame.
    const realLines = new Map();
    const realLinesOf = (url) => {
      let known = realLines.get(url);
      if (known !== undefined) return known;
      known = new Set();
      try {
        const file = wrap.scriptPath(url);
        const text = file ? io.readFileSync(file, "utf8") : "";
        text.split(/\r?\n/).forEach((line, i) => {
          if (line.includes("/*fa:real*/")) known.add(i + 1);
        });
      } catch {
        // the file cannot be read now: all of its time stays the probe's
      }
      realLines.set(url, known);
      return known;
    };
    /** How much of the self time of a probe frame was spent in the real call it makes (microseconds). */
    const delegatedUs = (n, total) => {
      if (probeInternal.has(n.id) || !Array.isArray(n.positionTicks) || n.positionTicks.length === 0) return 0;
      const marks = realLinesOf(n.callFrame.url);
      let all = 0;
      let real = 0;
      for (const t of n.positionTicks) {
        all += t.ticks;
        if (marks.has(t.line)) real += t.ticks;
      }
      return all > 0 ? (total * real) / all : 0;
    };
    for (const id of order) {
      const n = byId.get(id);
      if (n === root) continue;
      if ((subtree.get(id) || 0) > 0 && !isProbeOwn(n)) funcOfNode.set(id, functionFor(n));
    }

    // The time of a frame, shared out over the lines V8 saw it at. A loader's map moves the lines.
    const moved = new Map();
    const lineMover = (url) => {
      const file = wrap.scriptPath(url);
      const laid = laidOutOf(file);
      if (laid) return (line) => laid.lines[line - 1] || 0;
      const map = nodeModule.findSourceMap?.(file);
      if (!map && laid === undefined) return (line) => line;
      if (!map) return () => 0;
      // Without columns a line only says something when all of its code comes from one line of this file.
      const from = new Map();
      try {
        const own = map.payload;
        if (own.sources.length === 1 && path.relative(file, wrap.scriptPath(own.sources[0]) || path.resolve(path.dirname(file), own.sources[0])) === "")
          require("./layout.cjs").decode(own.mappings).forEach((segments, i) => {
            const lines = new Set(segments.filter((s) => s.length > 1).map((s) => s[2] + 1));
            if (lines.size === 1) from.set(i + 1, [...lines][0]);
          });
      } catch {
        from.clear();
      }
      return (line) => from.get(line) || 0;
    };
    const addLines = (n, f, us) => {
      if (!funcs[f].project || !Array.isArray(n.positionTicks)) return;
      // The worker counts calls separately. A recovered sample is no longer the caller's own
      // work, and identifies the callee but no particular line inside it, unless it was seen at one only.
      // The line a function starts on is also what V8 gives when it knows none.
      const change = lineChanges.get(n.id);
      const received = change?.receivedUs || 0;
      const seenAt = new Set(n.positionTicks.map((t) => t.line));
      if (received > 0 && (seenAt.size !== 1 || seenAt.has(n.callFrame.lineNumber + 1))) {
        us -= received;
        // A few samples with a line say nothing about many without one.
        if (us < received) return;
      }
      if (!(us > 0)) return;
      const positions = change?.remaining
        ? Array.from(change.remaining, ([line, ticks]) => ({ line, ticks }))
        : n.positionTicks;
      const url = n.callFrame.url;
      if (!moved.has(url)) moved.set(url, lineMover(url));
      const lineOf = moved.get(url);
      let all = 0;
      for (const t of positions) all += t.ticks;
      if (!all) return;
      for (const t of positions) {
        if (!t.ticks) continue;
        const line = lineOf(t.line);
        if (!line) continue;
        const lines = (funcs[f].lines ||= new Map());
        lines.set(line, (lines.get(line) || 0) + (us * t.ticks) / all / 1e6);
      }
    };

    // self and total time per function (a recursive function counts its outermost frames once)
    const onPath = new Map();
    const edgeTotals = new Map();
    const stackTotals = new Map();
    const pathFrames = [];
    const pairOnPath = new Map();
    // iterative depth-first walk with enter/leave markers
    const stack = [{ id: root.id, state: 0 }];
    while (stack.length) {
      const top = stack[stack.length - 1];
      const n = byId.get(top.id);
      const f = funcOfNode.get(top.id);
      if (top.state === 0) {
        top.state = 1;
        if (f !== undefined) {
          const us = selfUs.get(top.id) || 0;
          funcs[f].self_s += us / 1e6;
          if (us > 0) addLines(n, f, us);
          top.counted = !onPath.get(f);
          if (top.counted) funcs[f].total_s += (subtree.get(top.id) || 0) / 1e6;
          onPath.set(f, (onPath.get(f) || 0) + 1);
          pathFrames.push(f);
          const parentFunc = pathFrames.length >= 2 ? pathFrames[pathFrames.length - 2] : undefined;
          if (parentFunc !== undefined) {
            const pk = parentFunc * 1e7 + f;
            top.pairKey = pk;
            top.pairCounted = !pairOnPath.get(pk);
            pairOnPath.set(pk, (pairOnPath.get(pk) || 0) + 1);
            if (top.pairCounted) edgeTotals.set(pk, (edgeTotals.get(pk) || 0) + (subtree.get(top.id) || 0) / 1e6);
          }
          if (us > 0) {
            const key = pathFrames.join(",");
            stackTotals.set(key, (stackTotals.get(key) || 0) + us / 1e6);
          }
        }
        if (f === undefined && n !== root && (selfUs.get(top.id) || 0) > 0 && isProbeOwn(n)) {
          const all = selfUs.get(top.id);
          const parentFunc = pathFrames.length ? pathFrames[pathFrames.length - 1] : undefined;
          // what the hook handed to the real call is the calling function's own time
          const handed = parentFunc === undefined ? 0 : delegatedUs(n, all);
          if (handed > 0) {
            funcs[parentFunc].self_s += handed / 1e6;
            const key = pathFrames.join(",");
            stackTotals.set(key, (stackTotals.get(key) || 0) + handed / 1e6);
          }
          const us = all - handed;
          if (us > 0) {
            const p = probeFunction();
            funcs[p].self_s += us / 1e6;
            funcs[p].total_s += us / 1e6;
            if (parentFunc !== undefined) edgeTotals.set(parentFunc * 1e7 + p, (edgeTotals.get(parentFunc * 1e7 + p) || 0) + us / 1e6);
            const key = [...pathFrames, p].join(",");
            stackTotals.set(key, (stackTotals.get(key) || 0) + us / 1e6);
          }
        }
        for (const c of n.children || []) if ((subtree.get(c) || 0) > 0) stack.push({ id: c, state: 0 });
      } else {
        if (f !== undefined) {
          onPath.set(f, onPath.get(f) - 1);
          pathFrames.pop();
          if (top.pairKey !== undefined) pairOnPath.set(top.pairKey, pairOnPath.get(top.pairKey) - 1);
        }
        stack.pop();
      }
    }

    // The two are sums of the same samples taken in a different order: rounding may leave the total a hair under.
    for (const f of funcs) {
      if (f.total_s < f.self_s) f.total_s = f.self_s;
      if (f.lines) f.lines = [...f.lines].sort((a, b) => b[1] - a[1]).slice(0, 40);
    }
    into.functions = funcs;
    into.edges = [...edgeTotals.entries()].map(([k, total]) => ({ caller: Math.floor(k / 1e7), callee: k % 1e7, total_s: total, calls: null }));
    const maxStacks = Math.max(1, spec.max_stacks | 0 || 2000);
    into.stacks = [...stackTotals.entries()]
      .sort((a, b) => b[1] - a[1])
      .slice(0, maxStacks)
      .map(([k, self]) => ({ frames: k.split(",").map(Number), self_s: self }));
  }

  // ---------------------------------------------------------------- profile: outside calls

  const perKey = new Map(); // "kind key" -> everything counted for that question
  const EXACT_CALLS = 20; // the first calls of a kind and key always get their calling site looked up
  const SAMPLE_ONE_IN = 50; // later ones: one in 50, chosen at random so a regular pattern cannot hide a second site
  const draw = lcg(0x51ed);

  /** The innermost project frame of the current stack: file, name, definition line, calling line. */
  function captureSite(direct) {
    const oldPrepare = Error.prepareStackTrace;
    const oldLimit = Error.stackTraceLimit;
    let frames = null;
    try {
      Error.stackTraceLimit = 60;
      Error.prepareStackTrace = (_error, callSites) => callSites;
      const holder = {};
      Error.captureStackTrace(holder, captureSite);
      frames = holder.stack;
    } catch {
      frames = null;
    } finally {
      Error.prepareStackTrace = oldPrepare;
      Error.stackTraceLimit = oldLimit;
    }
    if (!Array.isArray(frames)) return null;
    for (const frame of frames) {
      let file = null;
      try {
        file = wrap.scriptPath(frame.getFileName());
      } catch {
        file = null;
      }
      if (!file) continue;
      const d = project.describe(file);
      if (!d.project) {
        // `direct`: only a call the project's own code made. The probe's frames stand between.
        if (direct && path.dirname(file) !== __dirname && !file.startsWith("node:")) return null;
        continue;
      }
      const current = frame.getLineNumber() || 0;
      const definition = typeof frame.getEnclosingLineNumber === "function" ? frame.getEnclosingLineNumber() || 0 : 0;
      const fname = frame.getFunctionName();
      // the code of the module itself starts at 1:1; any other function without a name is an anonymous one
      const enclosingColumn = typeof frame.getEnclosingColumnNumber === "function" ? frame.getEnclosingColumnNumber() || 0 : 0;
      const topLevel = !fname && definition === 1 && enclosingColumn === 1;
      const line = sourceLine(file, { lineNumber: current - 1, columnNumber: (frame.getColumnNumber() || 0) - 1 }, current);
      const defLine = topLevel ? definition : sourceLine(file, { lineNumber: definition - 1, columnNumber: enclosingColumn - 1 }, definition);
      const name = topLevel ? "(module)" : wrap.qualify(file, fname || "", defLine);
      return { file: d.file, name, defLine, line };
    }
    return null;
  }

  // Bound the total number of (site, input) pairs per operation. The last
  // available slot is still exact until a different input arrives.
  function countInput(e, values, fp) {
    if (e.room < 0) return;
    if (fp === undefined || (e.room === 0 && !values.has(fp))) {
      e.room = -1;
      return;
    }
    const before = values.size;
    values.add(fp);
    e.room -= values.size - before;
  }

  const ioSink = {
    begin(kind, key) {
      const pk = `${kind}\u0000${key}`;
      let e = perKey.get(pk);
      if (!e) {
        e = { kind, key, n: 0, count: 0, total_s: 0, sample: null, fps: new Set(), room: 5000, missedSite: false, sites: new Map() };
        perKey.set(pk, e);
      }
      e.n++;
      // capturing a stack is the expensive part: the first 20 calls of a kind and key, then one in 50
      // A question asked from more than one place is looked up every time (its counts per site must be right);
      // one asked from a single place is looked up one time in 50, at random.
      let weight = 0;
      if (e.n <= EXACT_CALLS || e.sites.size > 1) weight = 1;
      else if (draw(SAMPLE_ONE_IN) === 0) weight = SAMPLE_ONE_IN;
      // A library's own timer is part of the call it serves (a database driver), not a sleep of the program.
      return { e, weight, site: weight ? captureSite(key === "setTimeout") : null };
    },
    end(token, durS, sample, fp) {
      const e = token.e;
      e.count++;
      e.total_s += durS;
      if (e.sample === null && sample !== undefined) e.sample = sample;
      if (!token.weight) {
        e.missedSite = true;
        countInput(e, e.fps, fp);
        return;
      }
      const s = token.site;
      const sk = s ? `${s.file}\u0000${s.name}\u0000${s.line}` : "";
      let site = e.sites.get(sk);
      if (!site) {
        site = { site: s, wc: 0, wt: 0, fps: e.sites.size ? new Set() : e.fps };
        e.sites.set(sk, site);
      }
      countInput(e, site.fps, fp);
      site.wc += token.weight; // each looked-up call stands for `weight` calls
      site.wt += token.weight * durS;
    },
  };

  /** One group per question and calling site; counts and time are shared out by what the looked-up calls saw. */
  function ioReport() {
    const out = [];
    for (const e of perKey.values()) {
      const sites = [...e.sites.values()];
      const wc = sites.reduce((a, x) => a + x.wc, 0);
      const wt = sites.reduce((a, x) => a + x.wt, 0);
      // When sampling missed a site, a later second caller makes the split
      // unknowable. Never project the whole operation's count onto each site.
      const known = e.room >= 0 && (!e.missedSite || sites.length <= 1);
      const make = (site, count, total, values = e.fps) => ({
        kind: e.kind,
        key: e.key,
        count,
        total_s: total,
        site_file: site ? site.file : null,
        site_name: site ? site.name : null,
        site_def_line: site && site.defLine > 0 ? site.defLine : null,
        site_line: site && site.line > 0 ? site.line : null,
        sample: e.sample,
        distinct: known && values.size ? values.size : null,
      });
      // A timer nobody in the project set is not reported.
      const own = e.key === "setTimeout";
      if (!sites.length) {
        if (!own) out.push(make(null, e.count, e.total_s));
        continue;
      }
      let left = e.count;
      sites.sort((a, b) => b.wc - a.wc);
      sites.forEach((x, i) => {
        const count = i === sites.length - 1 ? left : Math.min(left, Math.round((e.count * x.wc) / wc));
        left -= count;
        const share = wt > 0 ? x.wt / wt : x.wc / wc;
        if (count > 0 && (x.site || !own)) out.push(make(x.site, count, e.total_s * share, x.fps));
      });
    }
    return out.sort((a, b) => b.total_s - a.total_s).slice(0, 2000);
  }

  // ---------------------------------------------------------------- profile: imports

  const loadChain = []; // files of the modules being loaded right now (CommonJS)
  const builtinSeen = new Set();

  function displayModule(request, file) {
    const bare = typeof request === "string" && !request.startsWith(".") && !path.isAbsolute(request) && !/^[A-Za-z]:[\\/]/.test(request);
    if (bare) return request;
    if (!file) return String(request);
    const d = project.describe(file);
    if (d.package) {
      const parts = wrap.posix(file).split("/");
      const at = parts.lastIndexOf("node_modules");
      return parts.slice(at + 1).join("/");
    }
    return d.file;
  }

  function installLoaderObservers(options) {
    const Module = nodeModule.Module || nodeModule;
    const original = Module._load;
    const frames = [];
    Module._load = function load(request, parent, isMain) {
      if (typeof request !== "string") return original.apply(this, arguments); /*fa:real*/
      let filename = null;
      let fresh = false;
      try {
        filename = Module._resolveFilename(request, parent, isMain);
        if (!sawTypeScript && /\.[cm]?tsx?$/i.test(filename)) sawTypeScript = true;
        const builtin = typeof Module.isBuiltin === "function" && Module.isBuiltin(filename);
        if (builtin) {
          fresh = !builtinSeen.has(filename);
          builtinSeen.add(filename);
        } else fresh = Module._cache[filename] === undefined;
      } catch {
        return original.apply(this, arguments); /*fa:real*/
      }
      if (!fresh) return original.apply(this, arguments); /*fa:real*/
      const frame = { child: 0n };
      frames.push(frame);
      loadChain.push(filename);
      let by = parent && !isMain ? importerOf(loadChain.slice(0, -1)) : null;
      // a package required from an ES module (through createRequire) has no loading module above it: the parent's file says who
      if (by === null && parent && !isMain && typeof parent.filename === "string") by = importerOfFile(parent.filename);
      const t0 = hr();
      let exported;
      let ok = false;
      try {
        exported = original.apply(this, arguments); /*fa:real*/
        ok = true;
        return exported;
      } finally {
        const total = hr() - t0;
        frames.pop();
        loadChain.pop();
        if (frames.length) frames[frames.length - 1].child += total;
        if (ok) {
          try {
            if (options.timing && !isMain) {
              const isFile = path.isAbsolute(filename);
              const d = isFile ? project.describe(filename) : null;
              importsApi.cjs.push({
                module: displayModule(request, isFile ? filename : null),
                file: d ? d.file : null,
                project: d ? d.project : false,
                package: d ? d.package : null,
                self_s: Number(total - frame.child) / 1e9,
                total_s: Number(total) / 1e9,
                imported_by: by,
              });
            }
            if (options.patch) outside.moduleLoaded(filename, exported);
          } catch {
            // measuring must not break loading
          }
        }
      }
    };
  }

  /** The nearest project module in a chain of modules being loaded: who pulled the next one in. */
  function importerOf(chain) {
    for (let i = chain.length - 1; i >= 0; i--) {
      const d = project.describe(chain[i]);
      if (d.project) return d.file;
    }
    return null;
  }

  /** The project module a file belongs to or was first imported by (following the ES module import chain). */
  function importerOfFile(file) {
    for (let current = file, hops = 0; current && hops < 100; hops++) {
      const d = project.describe(current);
      if (d.project) return d.file;
      current = importsApi.firstParent.get(path.normalize(current));
    }
    return null;
  }

  importsApi.enter = (file) => {
    const key = path.normalize(file);
    importsApi.esm.set(key, { start: hr(), self: null });
  };
  importsApi.exit = (file) => {
    const rec = importsApi.esm.get(path.normalize(file));
    if (rec && rec.self === null) rec.self = hr() - rec.start;
  };

  const urlToFile = (url) => {
    const file = wrap.scriptPath(url);
    return file ? path.normalize(file) : null;
  };

  function esmImports() {
    const out = [];
    const totals = new Map();
    const children = new Map();
    for (const [file] of importsApi.esm) {
      const parent = importsApi.firstParent.get(file);
      if (parent) {
        if (!children.has(parent)) children.set(parent, []);
        children.get(parent).push(file);
      }
    }
    const totalOf = (file, seen) => {
      if (totals.has(file)) return totals.get(file);
      if (seen.has(file)) return 0;
      seen.add(file);
      const rec = importsApi.esm.get(file);
      let sum = rec && rec.self !== null ? Number(rec.self) / 1e9 : 0;
      for (const c of children.get(file) || []) sum += totalOf(c, seen);
      totals.set(file, sum);
      return sum;
    };
    for (const [file, rec] of importsApi.esm) {
      const parentFile = importsApi.firstParent.get(file);
      if (!parentFile && !importsApi.specs.has(file)) continue; // the entry module: not an import
      if (rec.self === null) continue;
      const d = project.describe(file);
      let by = null;
      for (let p = parentFile, hops = 0; p && hops < 100; hops++) {
        const pd = project.describe(p);
        if (pd.project) {
          by = pd.file;
          break;
        }
        p = importsApi.firstParent.get(p);
      }
      out.push({
        module: displayModule(importsApi.specs.get(file) || file, file),
        file: d.file,
        project: d.project,
        package: d.package,
        self_s: Number(rec.self) / 1e9,
        total_s: totalOf(file, new Set()),
        imported_by: by,
      });
    }
    return out;
  }

  // ---------------------------------------------------------------- the report

  function baseReport() {
    const argv = Array.isArray(process.argv) ? process.argv.map(String) : [];
    const script = argv[1] || "";
    let language = "javascript";
    // TypeScript when the entry file, a watched file or any loaded file is TypeScript, or the project has a tsconfig.json
    const tsTarget = (spec.targets || []).some((t) => /\.[cm]?tsx?$/i.test(String(t.file)));
    let tsconfig = false;
    try {
      tsconfig = fs.existsSync(path.join(spec.root || process.cwd(), "tsconfig.json"));
    } catch {
      tsconfig = false;
    }
    if (/\.[cm]?tsx?$/i.test(script) || tsTarget || sawTypeScript || tsconfig || [...importsApi.esm.keys()].some((f) => /\.[cm]?tsx?$/i.test(f))) language = "typescript";
    let cpu = null;
    try {
      const u = process.cpuUsage();
      cpu = (u.user + u.system) / 1e6;
    } catch {
      cpu = null;
    }
    let rss = null;
    try {
      rss = process.resourceUsage().maxRSS * 1024;
    } catch {
      rss = null;
    }
    return {
      version: 1,
      language,
      runtime: process.versions.node,
      pid,
      argv,
      wall_s: Number(hr() - startedAt) / 1e9,
      cpu_s: cpu,
      peak_rss_bytes: rss,
      // convertProfile fills in the measured interval when it has enough samples.
      interval_s: 0,
      functions: [],
      edges: [],
      stacks: [],
      io: [],
      imports: [],
      allocs: [],
      tests: [],
      calls_seen: {},
      writes: [],
      writes_dropped: 0,
      notes,
    };
  }

  function writeAtomic(file, text) {
    const tmp = `${file}.tmp${pid}`;
    io.writeFileSync(tmp, text);
    io.renameSync(tmp, file);
  }

  function finish() {
    if (finished) return;
    finished = true;
    const report = baseReport();
    try {
      if (mode === "profile") {
        if (watchedFrom !== null) {
          report.watched_s = Number(hr() - watchedFrom) / 1e9;
          if (boot !== null) report.ran_s = boot + report.watched_s;
        }
        const profile = stopProfiler();
        report.wall_s = Number(hr() - startedAt) / 1e9;
        if (profile) convertProfile(profile, report);
        else note("the CPU profile could not be read");
        if (spec.io) report.io = ioReport();
        const all = [...importsApi.cjs, ...esmImports()].filter((i) => i.total_s >= 0.00002).sort((a, b) => b.total_s - a.total_s).slice(0, 500);
        report.imports = all;
      } else if (recorder) {
        recorder.fillReport(report);
        if (mode === "capture") {
          try {
            recorder.writeCases(casesFile);
          } catch (error) {
            note(`the cases could not be written: ${error && error.message}`);
          }
        }
      }
    } catch (error) {
      note(`the probe could not finish its report: ${error && error.message}`);
    }
    try {
      if (writes) {
        report.writes = writes.final();
        report.writes_dropped = writes.dropped;
      }
    } catch (error) {
      note(`the list of writes could not be finished: ${error && error.message}`);
    }
    try {
      writeAtomic(reportFile, JSON.stringify(report));
    } catch {
      // nowhere to write: nothing to do
    }
  }

  /** A small seeded random source, so which calls get their site looked up does not depend on Math.random. */
  function lcg(seed) {
    let state = seed >>> 0;
    return (n) => {
      state = (Math.imul(state, 1103515245) + 12345) >>> 0;
      return (state >>> 8) % n;
    };
  }

  /** Capture only: boundary inputs asked of the original, in a separate process, once the workload is over. */
  function deriveEdges() {
    if (!recorder || mode !== "capture" || spec.edge_cases === false || edgesStarted) return;
    edgesStarted = true;
    try {
      recorder.deriveEdges(__dirname, 6);
    } catch (error) {
      note(`edge cases could not be derived: ${error && error.message}`);
    }
  }

  // ---------------------------------------------------------------- outside writes

  /** The files under a folder, with the digest of each, in sorted order: what a folder holds is the list of what its files hold. */
  function treeDigest(folder, budget) {
    const out = [];
    const walk = (dir, rel) => {
      for (const name of io.readdirSync(dir).sort()) {
        const full = path.join(dir, name);
        const here = rel ? `${rel}/${name}` : name;
        const st = io.statSync(full);
        if (st.isDirectory()) walk(full, here);
        else if (st.isFile()) {
          budget.left -= st.size;
          out.push([here, budget.left < 0 || st.size > MAX_DIGEST_FILE ? { size: st.size } : outside.digestOf(io.readSync(full))]);
        } else out.push([here, "other"]);
      }
    };
    walk(folder, "");
    return outside.digestOf({ tree: out });
  }

  /** 16 hex characters of what a file or folder holds right now (`removed` when the call took it away). */
  function fileDigest(slot) {
    if (slot.removed) return "removed";
    try {
      const st = io.statSync(slot.file);
      if (st.isDirectory()) return treeDigest(slot.file, { left: MAX_DIGEST_FILE });
      if (st.size > MAX_DIGEST_FILE) return outside.digestOf({ size: st.size });
      return outside.digestOf(io.readSync(slot.file));
    } catch {
      return "gone";
    }
  }

  // The calls that changed something outside, in the order they were made (spec.writes). A slot is taken when
  // the call is made and filled when it is done: a file is only read once the write has finished.
  const writes = spec.writes
    ? {
        list: [],
        dropped: 0,
        reserve(desc) {
          if (this.list.length >= MAX_WRITES) {
            this.dropped++;
            return null;
          }
          const slot = { kind: desc.kind, key: desc.key, digest: desc.digest === undefined ? null : desc.digest, file: desc.file, removed: !!desc.removed, done: false, cancelled: false };
          this.list.push(slot);
          return slot;
        },
        complete(slot, digest) {
          if (slot.done) return;
          slot.done = true;
          if (digest !== undefined) slot.digest = digest;
          else if (slot.file) slot.digest = fileDigest(slot);
          else if (slot.digest === null) slot.digest = outside.digestOf(null);
        },
        cancel(slot) {
          if (slot.done) return;
          slot.done = true;
          slot.cancelled = true;
        },
        /** The list as the report has it: what was still open (a stream never closed) is finished with what is there now. */
        final() {
          for (const slot of this.list) this.complete(slot);
          return this.list.filter((slot) => !slot.cancelled).map((slot) => ({ kind: slot.kind, key: slot.key, digest: slot.digest }));
        },
      }
    : null;

  // ---------------------------------------------------------------- seeded runs and the stop file

  /** Every random source of this process (and of each worker thread) becomes one deterministic stream. */
  function seedRandomness() {
    const pin = require("./pin.cjs");
    let seed = pin.toSeed(spec.seed);
    // A process that was started by a seeded process carries the mark of the run it belongs to (the path of this run's
    // spec): another run that starts inside it, with a spec of its own, is a root again.
    const mark = String(process.env.FAST_PROBE_SPEC);
    if (!isMainThread) seed = pin.deriveSeed(seed, `worker ${threadId}`);
    else if (process.env.FAST_PROBE_CHILD === mark) {
      // a program started by the program: its seed comes from the seed and its own command line (the project's folder written as ".")
      const root = wrap.posix(spec.root || process.cwd());
      const line = [...process.execArgv, ...process.argv.slice(1)].map((a) => wrap.posix(String(a)).split(root).join(".")).join("\u0000");
      seed = pin.deriveSeed(seed, line);
    }
    process.env.FAST_PROBE_CHILD = mark;
    pin.installRandomness(seed);
  }

  /**
   * The program is stopped by a file that appears: the report is written as at exit, and the process ends. Programs
   * it started look for the same file; the process waits a moment for them (on Windows a child ends the moment its
   * parent does, and could not write its report), but never longer than a second and a half.
   */
  function watchStopFile(file) {
    const children = new Set();
    try {
      const { ChildProcess } = require("node:child_process");
      const original = ChildProcess.prototype.spawn;
      ChildProcess.prototype.spawn = function (...args) {
        const result = original.apply(this, args); /*fa:real*/
        if (this.pid) {
          children.add(this);
          this.once("exit", () => children.delete(this));
        }
        return result;
      };
    } catch {
      // no children are tracked: the process ends at once
    }
    const now = io.dateNow;
    let deadline = 0;
    const timer = setInterval(() => {
      if (deadline === 0) {
        let found = false;
        try {
          found = io.existsSync(file);
        } catch {
          found = false;
        }
        if (!found) return;
        deadline = now() + 1500;
      }
      if (children.size === 0 || now() >= deadline) process.exit(0);
    }, 25);
    if (typeof timer.unref === "function") timer.unref();
  }

  // ---------------------------------------------------------------- set up

  if (mode === "profile") {
    startProfiler();
    const hooked = !!(spec.io || spec.writes);
    if (hooked) {
      outside.configure(spec.io ? ioSink : null, null);
      if (writes) outside.listWrites(writes);
      outside.guardExtensions();
      outside.patchBuiltins({ files: true, timers: !!spec.io, mutators: !!spec.writes, processes: true, displayPath: (p) => project.rel(path.resolve(p)) || wrap.posix(path.resolve(p)) });
    }
    installLoaderObservers({ timing: true, patch: hooked });
    const rewriter = wrap.makeRewriter({ root: spec.root, exclude: spec.exclude, mode: "none", targets: [], timing: true, layout });
    globalThis.__faImp = importsApi;
    wrap.installRewriter(rewriter, { root: spec.root, exclude: spec.exclude, mode: "none", targets: [], timing: true }, {
      onResolve(specifier, parentURL, url) {
        if (!sawTypeScript && url && /\.[cm]?tsx?$/i.test(url)) sawTypeScript = true;
        const file = url && url.startsWith("file:") ? urlToFile(url) : null;
        const parent = parentURL && parentURL.startsWith("file:") ? urlToFile(parentURL) : null;
        if (!file || !parent) return; // the entry module is not an import
        if (!importsApi.specs.has(file)) importsApi.specs.set(file, specifier);
        if (!importsApi.firstParent.has(file)) importsApi.firstParent.set(file, parent);
      },
      loading: (delta) => outside.loading(delta),
      onLoaded(url) {
        if (hooked) outside.moduleImported(url);
      },
    });
  } else if (mode === "census" || mode === "capture") {
    const capture = require("./capture.cjs");
    recorder = capture.createRecorder(spec, { note, tag: isMainThread ? String(pid) : `${pid}w${threadId}` });
    const targets = [...recorder.targets.values()].map((t) => ({ id: t.id, file: t.file, name: t.name }));
    const unusable = new Map();
    for (const t of targets) {
      const why = wrap.unusableReason(t.name);
      if (why) unusable.set(why, [...(unusable.get(why) || []), t.id]);
    }
    for (const [why, ids] of unusable) note(`${capture.shortList(ids)} cannot be watched: ${why}`);
    globalThis.__faBind = recorder.hook;
    const cfg = { root: spec.root, exclude: spec.exclude, mode: "wrap", targets, timing: false };
    const rewriter = wrap.makeRewriter(cfg);
    const effects = mode === "capture" && spec.effects !== false ? require("./effects.cjs") : null;
    const hooked = !!(effects || spec.writes);
    if (hooked) {
      outside.configure(null, effects);
      if (writes) outside.listWrites(writes);
      outside.guardExtensions();
      outside.patchBuiltins({ files: true, mutators: true, processes: true, displayPath: (f) => project.rel(path.resolve(f)) || wrap.posix(path.resolve(f)) });
      installLoaderObservers({ timing: false, patch: true });
    }
    wrap.installRewriter(rewriter, cfg, {
      loading: (delta) => outside.loading(delta),
      onLoaded(url) {
        if (hooked) outside.moduleImported(url);
      },
    });
  }

  if (spec.stop_file) watchStopFile(spec.stop_file);

  // The report is written when the process exits (normally, through process.exit() or after an uncaught error).
  process.on("exit", () => {
    if (finished) return;
    deriveEdges();
    finish();
  });

  if (isMainThread) {
    for (const [signal, code] of [["SIGINT", 130], ["SIGTERM", 143]]) {
      const handler = () => {
        try {
          finish();
        } catch {
          // keep going
        }
        // re-raise only when the program installed no handler of its own
        if (process.listenerCount(signal) <= 1) {
          process.removeListener(signal, handler);
          try {
            process.kill(process.pid, signal);
          } catch {
            process.exit(code);
          }
        }
      };
      try {
        process.on(signal, handler);
      } catch {
        // signals are not available here
      }
    }
  }
}
