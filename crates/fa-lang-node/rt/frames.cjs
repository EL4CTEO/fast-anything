// fast-anything: gives back the samples that V8 charged one frame too high.
//
// When a sample lands in engine code that runs without a frame of its own (the loop behind
// Array.prototype.includes or indexOf called from optimized code, an interpreter handler that
// calls a helper), V8 cannot see the function that made the call. The sample is charged to that
// function's caller, as time of its own, at the line where the caller is waiting in the call. A
// function whose cost sits in such code then looks idle, and its caller looks busy.
//
// Two facts in the profile show these samples. The caller's ticks sit on a line that calls the
// function by name. And the samples next to them in time are the function's own. A sample is moved
// to the function only when both hold, and never more samples than the ticks on such lines.
//
// The code of a file outside its functions has no name and no line that calls it: Node's loader runs it.
// There the samples next to them in time decide alone, because the loader itself only waits for the file.
//
// The function that made the call can also have been compiled into its caller, and is then lost with it. So
// when the code that gets the sample makes no such call, and one function below it does and was seen at
// work more often, the sample is that function's. V8 can also name the caller and not know where in it: it then
// gives the line the caller starts on. That line runs once, so a sample that falls between two of the function
// below is no sample of that line.
"use strict";

const SPECIAL = new Set(["(program)", "(idle)", "(garbage collector)"]);
// A longer line is minified or generated code: it holds the caller's own work and many calls, so
// a tick on it does not say the caller was waiting in one of them.
const LONGEST_LINE = 300;

/** The name a call site would use: `run` for `Shop.run`, `get total` or `#run`. */
function calledAs(functionName) {
  const match = /([#\w$]+)$/.exec(functionName || "");
  return match ? match[1] : "";
}

/** Does this line of source call a function by this name? */
function calls(text, name) {
  const escaped = name.replace(/[$]/g, "\\$&");
  return new RegExp(`(?<![\\w$#])${escaped}\\s*(?:\\?\\.\\s*)?(?:\\(|\`|\\.(?:call|apply)\\s*\\()`).test(text);
}

/** Calls that optimized code makes into the engine without a frame. */
const WITHOUT_FRAME =
  /\bMath\s*\.\s*(?:a?(?:sin|cos|tan)h?|atan2|exp(?:m1)?|log(?:2|10|1p)?|pow|cbrt|hypot)\s*\(|\*\*|\.\s*(?:includes|indexOf|lastIndexOf)\s*\(/;

/** Where the text of a function starts and ends, or null when it cannot be told. */
function extent(text, starts, frame) {
  if (isFile(frame)) return [0, text.length];
  const from = starts[frame.lineNumber] + frame.columnNumber;
  const closing = (at, open, close) => {
    for (let depth = 0; at < text.length; at++) {
      if (text[at] === open) depth++;
      else if (text[at] === close && --depth === 0) return at + 1;
    }
    return -1;
  };
  let at = from;
  if (text[at] === "(") at = closing(at, "(", ")");
  else at += /^[\w$]*/.exec(text.slice(at, at + 200))[0].length;
  if (!(at > from)) return null;
  const [gap, arrow] = /^\s*(=>)?\s*/.exec(text.slice(at, at + 1000));
  at += gap.length;
  const end = text[at] === "{" ? closing(at, "{", "}") : arrow ? text.slice(at).search(/[;\n]|$/) + at : -1;
  return end > from ? [from, end] : null;
}

/** The frame of Node's loader that runs files: the native call for a module, or the one for CommonJS. */
function runsFiles(frame) {
  return frame.url.startsWith("node:internal/modules/") || (!frame.url && /^evaluate(Sync)?$/.test(frame.functionName));
}

/** The code of a file outside its functions. */
function isFile(frame) {
  return !frame.functionName && frame.lineNumber === 0 && frame.url !== "" && !frame.url.startsWith("node:");
}

/**
 * Moves lost samples from a caller to the callee they belong to.
 *
 * `profile` is a V8 CPU profile (nodes with children and positionTicks, samples, timeDeltas).
 * `selfUs` maps a node id to its own microseconds and `weightOf(i)` gives the microseconds of
 * sample i. `linesOf(url)` returns the source lines of a script, or null when they cannot be
 * trusted (no file, or a file whose lines a loader rewrote). For each affected node `lineChanges`
 * records the ticks left in the caller and any time received without a known line in the callee.
 * Changes `selfUs` and returns the microseconds moved.
 */
function recoverLostFrames(profile, selfUs, weightOf, linesOf, lineChanges = new Map()) {
  const nodes = profile.nodes || [];
  const samples = profile.samples || [];
  const byId = new Map();
  for (const n of nodes) byId.set(n.id, n);
  const parentOf = new Map();
  for (const n of nodes) for (const c of n.children || []) parentOf.set(c, n.id);

  // For every caller with ticks on a line that calls one of its children by name: how many
  // ticks each such line has left, and which lines name each child.
  const callers = new Map();
  for (const n of nodes) {
    if (n.callFrame && runsFiles(n.callFrame) && selfUs.get(n.id) > 0) {
      const files = (n.children || []).filter((c) => byId.get(c)?.callFrame && isFile(byId.get(c).callFrame));
      if (files.length) callers.set(n.id, { left: null, named: new Map(files.map((c) => [c, []])) });
      continue;
    }
    if (!n.callFrame || !n.callFrame.url || !Array.isArray(n.positionTicks) || !n.positionTicks.length) continue;
    if (!(n.children || []).length || !(selfUs.get(n.id) > 0)) continue;
    const lines = linesOf(n.callFrame.url);
    if (!lines) continue;
    const left = new Map();
    for (const t of n.positionTicks) left.set(t.line, (left.get(t.line) || 0) + t.ticks);
    const named = new Map();
    for (const c of n.children) {
      const child = byId.get(c);
      const name = child && child.callFrame ? calledAs(child.callFrame.functionName) : "";
      if (!name) continue;
      const at = [...left.keys()].filter((line) => {
        const text = lines[line - 1];
        return typeof text === "string" && text.length <= LONGEST_LINE && calls(text, name);
      });
      if (at.length) named.set(c, at);
    }
    if (named.size) callers.set(n.id, { left, named });
  }
  // The child of `caller` whose subtree holds `id`, if it is one a call line names.
  const childUnder = (caller, id) => {
    let at = id;
    for (let hops = 0; at !== undefined && hops < 10000; hops++) {
      const up = parentOf.get(at);
      if (up === caller) return callers.get(caller).named.has(at) ? at : undefined;
      at = up;
    }
    return undefined;
  };
  const transparent = (id) => {
    const n = byId.get(id);
    return !n || SPECIAL.has(n.callFrame.functionName);
  };
  const changes = (id) => {
    if (!lineChanges.has(id)) lineChanges.set(id, { remaining: null, receivedUs: 0 });
    return lineChanges.get(id);
  };

  // For the seen functions of a file: does their own text, without the functions inside it, make a call without a
  // frame (`engine`), and can a tick on their first line mean that the line is not known (`unsure`)?
  const files = new Map();
  const factsOf = (id) => {
    const { url } = byId.get(id).callFrame;
    if (!files.has(url)) {
      const known = new Map();
      const lines = url && linesOf(url);
      if (lines) {
        const text = lines.join("\n");
        const starts = [0];
        for (const line of lines) starts.push(starts[starts.length - 1] + line.length + 1);
        const seen = nodes.filter((n) => n.callFrame?.url === url).map((n) => [n.id, extent(text, starts, n.callFrame)]);
        const parts = [...new Map(seen.filter(([, part]) => part).map(([, part]) => [part.join(), part])).values()];
        for (const [node, part] of seen) {
          if (!part) continue;
          let own = text.slice(...part);
          for (const [a, b] of parts) {
            if (a < part[0] || b > part[1] || (a === part[0] && b === part[1])) continue;
            own = own.slice(0, a - part[0]) + " ".repeat(b - a) + own.slice(b - part[0]);
          }
          const [first, ...rest] = own.split("\n");
          known.set(node, {
            engine: WITHOUT_FRAME.test(own),
            unsure: rest.some((line) => line.trim()) && !/\b(?:for|while|do)\b/.test(first),
          });
        }
      }
      files.set(url, known);
    }
    return files.get(url).get(id);
  };
  const seenUs = new Map(selfUs);
  const startTicks = (n) => {
    const at = (n.positionTicks || []).filter((t) => t.line === n.callFrame.lineNumber + 1);
    return at.reduce((sum, t) => sum + t.ticks, 0);
  };
  /** The time a function was seen at a line of its own. */
  const sureUs = (id) => {
    const n = byId.get(id);
    const all = (n.positionTicks || []).reduce((sum, t) => sum + t.ticks, 0);
    return (seenUs.get(id) || 0) * (all > 0 && factsOf(id)?.unsure ? 1 - startTicks(n) / all : 1);
  };
  const makers = new Map();
  /** The function that made the call: `id`, or the only one below it that can have. */
  const maker = (id) => {
    if (makers.has(id)) return makers.get(id);
    let found = id;
    if (factsOf(id)?.engine === false) {
      const below = new Map();
      const todo = [...(byId.get(id).children || [])];
      while (todo.length) {
        const at = todo.pop();
        const n = byId.get(at);
        if (!n) continue;
        todo.push(...(n.children || []));
        if (!factsOf(at)?.engine) continue;
        const { url, lineNumber, columnNumber } = n.callFrame;
        const key = `${url}|${lineNumber}|${columnNumber}`;
        const best = below.get(key);
        if (best === undefined || (seenUs.get(at) || 0) > (seenUs.get(best) || 0)) below.set(key, at);
      }
      const [only] = below.values();
      if (below.size === 1 && (seenUs.get(only) || 0) > sureUs(id)) found = only;
    }
    makers.set(id, found);
    return found;
  };

  let moved = 0;
  for (const n of nodes) {
    if (!n.callFrame?.url || !(n.children || []).length || !(selfUs.get(n.id) > 0)) continue;
    let ticks = startTicks(n);
    if (!ticks || !factsOf(n.id)?.unsure) continue;
    const owner = maker(n.id);
    if (owner === n.id) continue;
    const left = callers.get(n.id)?.left || new Map(n.positionTicks.map((t) => [t.line, t.ticks]));
    const line = n.callFrame.lineNumber + 1;
    const last = samples.lastIndexOf(owner);
    for (let j = samples.indexOf(owner) + 1; j < last && ticks > 0; j++) {
      const us = samples[j] === n.id ? Math.min(weightOf(j), selfUs.get(n.id)) : 0;
      if (!(us > 0)) continue;
      left.set(line, --ticks);
      changes(n.id).remaining = left;
      changes(owner).receivedUs += us;
      selfUs.set(n.id, selfUs.get(n.id) - us);
      selfUs.set(owner, (selfUs.get(owner) || 0) + us);
      moved += us;
    }
  }
  for (let i = 0; i < samples.length; ) {
    const caller = samples[i];
    const info = callers.get(caller);
    if (!info) {
      i++;
      continue;
    }
    // A run of samples in the caller itself. Idle time and the collector do not end it.
    let end = i;
    for (let j = i; j < samples.length && (samples[j] === caller || transparent(samples[j])); j++) {
      if (samples[j] === caller) end = j;
    }
    let before = i - 1;
    while (before >= 0 && transparent(samples[before])) before--;
    let after = end + 1;
    while (after < samples.length && transparent(samples[after])) after++;
    const earlier = before >= 0 ? childUnder(caller, samples[before]) : undefined;
    const later = after < samples.length ? childUnder(caller, samples[after]) : undefined;
    // The same callee on both sides, or on one side with no other named callee on the other.
    const callee = earlier !== undefined && later !== undefined ? (earlier === later ? earlier : undefined) : (earlier ?? later);
    if (callee !== undefined) {
      const lines = info.named.get(callee);
      const owner = maker(callee);
      for (let j = i; j <= end; j++) {
        if (samples[j] !== caller) continue;
        const line = info.left && lines.find((l) => info.left.get(l) > 0);
        if (info.left && line === undefined) break;
        const us = Math.min(weightOf(j), selfUs.get(caller) || 0);
        if (!(us > 0)) continue;
        if (info.left) {
          info.left.set(line, info.left.get(line) - 1);
          changes(caller).remaining = info.left;
        }
        changes(owner).receivedUs += us;
        selfUs.set(caller, selfUs.get(caller) - us);
        selfUs.set(owner, (selfUs.get(owner) || 0) + us);
        moved += us;
      }
    }
    i = end + 1;
  }
  return moved;
}

module.exports = { recoverLostFrames, calledAs, calls };
