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
  if (!callers.size) return 0;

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

  let moved = 0;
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
      for (let j = i; j <= end; j++) {
        if (samples[j] !== caller) continue;
        const line = lines.find((l) => info.left.get(l) > 0);
        if (line === undefined) break;
        const us = Math.min(weightOf(j), selfUs.get(caller) || 0);
        if (!(us > 0)) continue;
        info.left.set(line, info.left.get(line) - 1);
        changes(caller).remaining = info.left;
        changes(callee).receivedUs += us;
        selfUs.set(caller, selfUs.get(caller) - us);
        selfUs.set(callee, (selfUs.get(callee) || 0) + us);
        moved += us;
      }
    }
    i = end + 1;
  }
  return moved;
}

module.exports = { recoverLostFrames, calledAs, calls };
