// fast-anything: the census and capture probes. They watch the target functions: the source of the
// module that defines one gets a small binder added (see wrap.cjs) that hands its binding to __faBind, and the
// binding is replaced by a Proxy that counts calls (census) or records them as cases (capture).
// Edge cases are not run here: at exit the recorded inputs are handed to the harness in a separate process
// (writing files, starting programs and the network blocked), so the user's own process is never asked to run
// invented inputs. Case ids carry the process (and thread) id, so they stay unique when the cases of several
// processes are put together; `limit` applies to each process on its own.
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const util = require("node:util");
const vm = require("node:vm");
const wire = require("./wire.cjs");
const effects = require("./effects.cjs");
const wrap = require("./wrap.cjs");

const hr = process.hrtime.bigint;
const writeFileSync = fs.writeFileSync;
const types = util.types;

const ENV_SPEC = "FAST_PROBE_SPEC";
const DERIVED_AT_MS = 1700000000000; // the clock of the default pin of the harness (pin.cjs), which edge cases are asked under
const GLOBAL_BUDGET = 256 * 1024 * 1024; // characters of kept cases, over all targets

/** A small deterministic random source (the program's own Math.random is never touched). */
function lcg(seed) {
  let s = seed >>> 0;
  return (n) => {
    s = (Math.imul(s, 1103515245) + 12345) >>> 0;
    return s % n;
  };
}

// ------------------------------------------------------------------ structural fingerprint (census)

const FP_DEPTH = 3;
const FP_ELEMENTS = 64;
/** Values read to tell the inputs of one function apart. Past this the count costs more than it tells. */
const FP_BUDGET = 2_000_000;
// Cap extra work on long strings per target, in UTF-16 code units. A
// partial string must never count as a fully inspected input.
const FP_LONG_TEXT = 8 * 1024 * 1024;
/** By this many values read, a function whose inputs are mostly new ones is given up: no cache of a sane size serves it. */
const FP_EARLY = 200_000;
class InputsTooLarge extends Error {}
const float = new Float64Array(1);
const floatBits = new Uint32Array(float.buffer);
const keyHashes = new Map();
/** The names of fields come back with every value: their hash is worked out once. */
function keyHash(key) {
  let hash = keyHashes.get(key);
  if (hash === undefined) {
    hash = 0x811c9dc5;
    for (let i = 0; i < key.length; i++) hash = Math.imul(hash ^ key.charCodeAt(i), 16777619);
    if (keyHashes.size < 10000) keyHashes.set(key, hash);
  }
  return hash;
}
const typedArrayProto = Object.getPrototypeOf(Uint8Array.prototype);
const viewSize = Object.getOwnPropertyDescriptor(typedArrayProto, "length").get;
const viewType = Object.getOwnPropertyDescriptor(typedArrayProto, Symbol.toStringTag).get;
const mapEntries = Map.prototype.entries;
const setValues = Set.prototype.values;
const mapNext = Object.getPrototypeOf(mapEntries.call(new Map())).next;
const setNext = Object.getPrototypeOf(setValues.call(new Set())).next;
const dateTime = Date.prototype.getTime;
function functionName(fn) {
  const name = wire.read(fn, "name");
  if (name === undefined) return "";
  if (typeof name !== "string") throw new TypeError("non-string function name");
  return name;
}
const mapSize = Object.getOwnPropertyDescriptor(Map.prototype, "size").get;
const setSize = Object.getOwnPropertyDescriptor(Set.prototype, "size").get;

/** A cheap structural fingerprint of a value (depth 3, 64 elements per container) as a 32-bit hash pair.
 *  `left.values` is how many values may still be read. */
function fingerprint(value, left) {
  return structuralHash(value, left);
}

function structuralHash(value, left, method, self) {
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  const mix = (text) => {
    for (let i = 0; i < text.length; i++) {
      const c = text.charCodeAt(i);
      h1 = Math.imul(h1 ^ c, 16777619);
      h2 = Math.imul(h2 + c, 2246822519) ^ (h2 >>> 13);
    }
  };
  const word = (n) => {
    h1 = Math.imul(h1 ^ n, 16777619);
    h1 ^= h1 >>> 15;
    h2 = Math.imul(h2 + n, 2246822519) ^ (h2 >>> 13);
  };
  const visit = (v, depth) => {
    if (--left.values < 0) throw new InputsTooLarge();
    switch (typeof v) {
      case "string":
        // Frame the string even when its contents include our separators.
        word(2);
        word(v.length);
        if (v.length > 200) {
          const remaining = (left.longText ?? FP_LONG_TEXT) - v.length;
          if (remaining < 0) throw new InputsTooLarge();
          left.longText = remaining;
        }
        mix(v);
        mix("\u0001");
        return;
      case "number":
        float[0] = v === v ? v : NaN; // one bit pattern for every NaN
        word(1);
        word(floatBits[0]);
        word(floatBits[1]);
        return;
      // Repeated flags in method receivers need no new string on each visit.
      // Keep the original conversion even if the application has replaced String.
      case "boolean": {
        const text = String(v);
        if (text === "true") mix("booleantrue\u0001");
        else if (text === "false") mix("booleanfalse\u0001");
        else mix("boolean" + text + "\u0001");
        return;
      }
      case "undefined": {
        const text = String(v);
        mix(text === "undefined" ? "undefinedundefined\u0001" : "undefined" + text + "\u0001");
        return;
      }
      case "bigint":
        mix(typeof v + String(v) + "\u0001");
        return;
      case "function":
        mix("f" + functionName(v) + "\u0001");
        return;
      case "symbol":
        mix("y\u0001");
        return;
    }
    if (v === null) {
      mix("z\u0001");
      return;
    }
    if (types.isProxy(v)) throw new TypeError("proxy input");
    if (depth >= FP_DEPTH) {
      mix("o...\u0001");
      return;
    }
    if (Array.isArray(v)) {
      mix("a" + v.length + "[");
      for (let i = 0; i < v.length && i < FP_ELEMENTS; i++) visit(wire.read(v, i), depth + 1);
      mix("]");
    } else if (types.isTypedArray(v)) {
      const length = viewSize.call(v);
      mix("t" + viewType.call(v) + length + "[");
      const n = Math.min(length, FP_ELEMENTS);
      // Count each inspected element and keep signed zero distinct.
      for (let i = 0; i < n; i++) visit(v[i], depth + 1);
      mix("]");
    } else if (types.isMap(v)) {
      mix("m" + mapSize.call(v) + "{");
      // Destructuring an entry would call a user-replaced Array iterator.
      const entries = mapEntries.call(v);
      for (let n = 0; n < FP_ELEMENTS; n++) {
        const step = mapNext.call(entries);
        if (step.done) break;
        const entry = step.value;
        visit(entry[0], depth + 1);
        visit(entry[1], depth + 1);
      }
      mix("}");
    } else if (types.isSet(v)) {
      mix("e" + setSize.call(v) + "{");
      const values = setValues.call(v);
      for (let n = 0; n < FP_ELEMENTS; n++) {
        const step = setNext.call(values);
        if (step.done) break;
        visit(step.value, depth + 1);
      }
      mix("}");
    } else if (types.isDate(v)) {
      mix("d" + dateTime.call(v));
    } else {
      const keys = Object.keys(v);
      const ctor = wire.read(v, "constructor");
      mix("o" + (typeof ctor === "function" ? functionName(ctor) : "") + keys.length + "{");
      for (let i = 0; i < keys.length && i < FP_ELEMENTS; i++) {
        word(keyHash(keys[i]));
        visit(wire.read(v, keys[i]), depth + 1);
      }
      mix("}");
    }
  };
  if (method === undefined) {
    visit(value, 0);
  } else {
    // The strict wrapper's arguments and Proxy apply's list have own data
    // slots. Read only that outer list directly. Application arrays still go
    // through wire.read. Do not copy the slots or run an application iterator.
    if (--left.values < 0) throw new InputsTooLarge();
    const length = value.length + (method ? 1 : 0);
    mix("a" + length + "[");
    if (method) visit(self, 1);
    const end = Math.min(value.length, method ? FP_ELEMENTS - 1 : FP_ELEMENTS);
    for (let i = 0; i < end; i++) visit(value[i], 1);
    mix("]");
  }
  return h1 * 4294967296 + (h2 >>> 0);
}

// ------------------------------------------------------------------ edge cases

const NON_ASCII = ["é", "日本", "\u{1f44d}\u{1f3fd}", "é", "\u{1f600}"];
const BIG = 4096;
const EDGE_SAMPLE = 20;
const EDGE_LIMIT = 100;
const GROW = [2, 4, 16, 64, 256, 512];
const isTyped = (v) => ArrayBuffer.isView(v) && !(v instanceof DataView) && !Buffer.isBuffer(v);

/** Inputs where a rewrite and the original tend to part ways, of the same kind as the recorded value. */
function edgeValues(v, depth = 0) {
  if (typeof v === "number") {
    if (Number.isInteger(v)) return [0, 1, -1, 2, 255, 256, 65536, 2147483647, -2147483648, 2 ** 32, Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER].filter((x) => x !== v);
    return [NaN, Infinity, -Infinity, -0, 0, 1e308, 5e-324, 0.1 + 0.2];
  }
  if (typeof v === "bigint") return [0n, 1n, -1n, 2n ** 64n, -(2n ** 63n)].filter((x) => x !== v);
  if (typeof v === "string") {
    const cs = [...v];
    const mid = cs.length >> 1;
    return [
      "",
      cs.slice(0, mid).join("") + NON_ASCII[0] + cs.slice(mid).join(""),
      v + NON_ASCII[1],
      NON_ASCII[2] + v,
      v + NON_ASCII[3],
      v + NON_ASCII[4],
      " ",
      v + "\u0000",
    ];
  }
  if (typeof v === "boolean") return [!v];
  if (Array.isArray(v)) {
    const out = [[]];
    if (v.length) {
      out.push(v.slice(0, 1));
      for (const e of edgeValues(v[0], depth + 1).slice(0, 4)) out.push([e, ...v.slice(1)]);
      out.push([...v, v[0]]); // a duplicate
      out.push([...v].reverse());
    }
    return out;
  }
  if (isTyped(v) && v.length) {
    const out = [new v.constructor(0), new v.constructor(v.buffer.slice(v.byteOffset, v.byteOffset + v.BYTES_PER_ELEMENT))];
    for (const e of edgeValues(v[0], depth + 1).slice(0, 4)) {
      const copy = new v.constructor(v);
      try {
        copy[0] = e;
        out.push(copy);
      } catch {
        // value does not fit this element type
      }
    }
    return out;
  }
  if (Buffer.isBuffer(v) && v.length) return [Buffer.alloc(0), v.subarray(0, 1)];
  if (v !== null && typeof v === "object" && depth === 0 && Object.getPrototypeOf(v) === Object.prototype) {
    const out = [];
    for (const key of Object.keys(v).slice(0, 6)) {
      for (const e of edgeValues(v[key], 1).slice(0, 3)) out.push({ ...v, [key]: e });
    }
    return out;
  }
  return [];
}

/** A short version of a recorded value, so edge cases stay cheap when the real inputs are big. */
function small(v) {
  if (Array.isArray(v) || isTyped(v)) return v.slice(0, 8);
  if (typeof v === "string") return [...v].slice(0, 64).join("");
  return v;
}

/** The value repeated `factor` times, or null past BIG items or characters. */
function bigger(v, factor) {
  if (isTyped(v)) {
    if (!v.length || v.length * factor > BIG) return null;
    const res = new v.constructor(v.length * factor);
    for (let i = 0; i < factor; i++) res.set(v, i * v.length);
    return res;
  }
  if (!(typeof v === "string" || Array.isArray(v)) || !v.length || v.length * factor > BIG) return null;
  return typeof v === "string" ? v.repeat(factor) : Array.from({ length: factor }, () => v).flat(1);
}

// ------------------------------------------------------------------ the recorder

/** A few names out of many, for one note instead of one for each. */
const shortList = (ids) => ids.slice(0, 3).join(", ") + (ids.length > 3 ? ` and ${ids.length - 3} more` : "");

const ctorName = (e) => {
  try {
    if (e !== null && typeof e === "object") {
      const proto = Object.getPrototypeOf(e);
      const name = proto && proto.constructor && proto.constructor.name;
      if (name) return name;
    }
  } catch {
    // fall through
  }
  return e === null ? "null" : typeof e;
};

/** The functions our own wrappers made: a function that is one of these is never wrapped again. */
const proxies = new WeakSet();

// The engine never inlines a Proxy, and a small method of a busy program is called tens of millions of
// times. A function of its own that only counts costs next to nothing. The text is compiled once for each
// target: closures of one place in the source share what the engine learned about their calls.
const COUNTING = `(t, original, apply, construct, compare) => {
  "use strict";
  return {
    method: { METHOD() {
      t.calls++;
      if (t.incomplete === null) compare(t, arguments, this);
      return apply(original, this, arguments);
    } }.METHOD,
    plain: function () {
      if (new.target) return construct(original, arguments, new.target);
      t.calls++;
      if (t.incomplete === null) compare(t, arguments, this);
      return apply(original, this, arguments);
    },
  };
}`;
const SAME_FIELDS = new Set(["name", "length", "prototype", "arguments", "caller"]);

/**
 * A plain function that counts the calls of `original`, or null when the program could tell the two apart
 * more easily than a Proxy: it carries properties of its own, or it may read them through its own name.
 */
function countingFunction(t, original, compare) {
  try {
    if (Reflect.ownKeys(original).some((key) => !SAME_FIELDS.has(key))) return null;
    if (Object.getPrototypeOf(original) !== Function.prototype || !Object.isExtensible(original)) return null;
    const constructs = Object.prototype.hasOwnProperty.call(original, "prototype");
    if (constructs) {
      if (types.isGeneratorFunction(original)) return null;
      const name = original.name.replace(/\$/g, "\\$&");
      if (name && new RegExp(`(?<![\\w$])${name}\\s*(?:\\?\\.|\\.|\\[)|\\barguments\\s*\\.\\s*callee`).test(Function.prototype.toString.call(original))) return null;
    }
    const made = vm.runInThisContext(COUNTING, { filename: __filename })(t, original, Reflect.apply, Reflect.construct, compare);
    const counting = constructs ? made.plain : made.method;
    for (const key of ["length", "name", "prototype"]) {
      const own = Object.getOwnPropertyDescriptor(original, key);
      if (own) Object.defineProperty(counting, key, own);
      else delete counting[key];
    }
    return counting;
  } catch {
    return null;
  }
}

/** What the source of a target says about the outside world it may reach (see edge cases and notes). */
function scanSource(t, fn) {
  let text = "";
  try {
    text = Function.prototype.toString.call(fn);
  } catch {
    text = "";
  }
  const names = new Set();
  for (const m of text.matchAll(/process\.env\.([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  for (const m of text.matchAll(/process\.env\[\s*(["'`])([^"'`$\\]+)\1\s*\]/g)) names.add(m[2]);
  t.envNames = [...names];
  const rest = text.replace(/process\.env\.[A-Za-z_$][\w$]*/g, "").replace(/process\.env\[\s*(["'`])[^"'`$\\]+\1\s*\]/g, "");
  t.envDynamic = /process\.env\b/.test(rest);
  // the clock and randomness are not "outside": a replay pins them (pin.cjs), so reading them leaves a target eligible
  t.reaches = /\bprocess\.(?:argv|cwd|memoryUsage|pid|exit|kill|chdir|stdin|stdout|stderr|on|once|emit|platform)\b|\brequire\s*\(|\bimport\s*\(|\bglobalThis\b/.test(text);
}

/**
 * Starts watching. `spec`: the ProbeSpec. `host`: { note(text), tag } where `tag` makes case ids unique across
 * processes and threads. Returns `hook` (what the rewritten modules call), `fillReport`, `writeCases`, `deriveEdges`.
 */
function createRecorder(spec, host) {
  const capture = spec.mode === "capture";
  const limit = Math.max(0, spec.limit | 0);
  const first = Math.floor(limit / 2);
  const resSize = limit - first;
  const rand = lcg(0xfa57);
  const limits = { maxBytes: Math.max(1024, spec.max_case_bytes || 4 * 1024 * 1024) };
  const useEffects = capture && spec.effects !== false;
  const tag = host.tag || String(process.pid);
  let budget = 0;

  const targets = new Map();
  for (const t of spec.targets || []) {
    const id = `${wrap.posix(t.file).replace(/^\.\//, "")}::${t.name}`;
    targets.set(id, {
      id,
      file: wrap.posix(t.file).replace(/^\.\//, ""),
      name: t.name,
      line: t.line || 0,
      calls: 0, // every call, recursive ones too
      outer: 0, // calls that were not made by the target itself (the ones that are recorded)
      active: 0,
      bound: false,
      original: null,
      thisKind: "none",
      generator: false,
      slots: new Array(limit).fill(null),
      distinct: new Set(),
      incomplete: null,
      inputPrefix: null,
      dropped: 0,
      tooBig: 0,
      touched: null,
      missedEarly: false,
      envNames: [],
      envDynamic: false,
      reaches: false,
      edges: [],
    });
  }

  const classRegistry = new Map(); // class name -> class, from the modules that hold targets

  /** Wraps `holder[segs...]` (a method, a static or a property holding a function). `say` reports problems. */
  function bindMember(t, holder, segs, say) {
    if (holder === undefined || holder === null) return say(`${t.id}: ${t.name.split(".")[0]} was not found`);
    if (typeof holder === "function" && wire.isClass(holder)) classRegistry.set(holder.name, holder);
    for (const seg of segs.slice(0, -1)) {
      const next = holder && (holder[seg] !== undefined ? holder[seg] : holder.prototype && holder.prototype[seg]);
      if (next === undefined || next === null) return say(`${t.id}: ${seg} was not found`);
      holder = next;
      if (typeof holder === "function" && wire.isClass(holder)) classRegistry.set(holder.name, holder);
    }
    const last = segs[segs.length - 1];
    let owner = null;
    let kind = "static";
    if (wrap.ownsMember(holder, last)) {
      // The symbol does not encode whether a method is static. Do not bind
      // the wrong implementation or report an unobserved method as unused.
      if (typeof holder === "function" && holder.prototype) {
        const other = Object.getOwnPropertyDescriptor(holder.prototype, last);
        if (other && (typeof other.value === "function" || typeof other.get === "function"))
          return say(`${t.id}: both static and instance methods have this name`);
      }
      owner = holder;
    } else if (typeof holder === "function" && holder.prototype && Object.prototype.hasOwnProperty.call(holder.prototype, last)) {
      owner = holder.prototype;
      kind = "method";
    }
    if (!owner) return say(`${t.id}: ${last} was not found on ${typeof holder === "function" ? holder.name : "the object"}`);
    const desc = Object.getOwnPropertyDescriptor(owner, last);
    const current = typeof desc.value === "function" ? desc.value : typeof desc.get === "function" ? desc.get : null;
    if (current === null) return say(`${t.id}: ${last} is not a function`);
    if (proxies.has(current)) return; // already watched
    // `new Shop` does not go through here, and `shop.constructor === Shop` must stay true
    if (last === "constructor") return say(`${t.id}: a constructor cannot be watched`);
    t.thisKind = kind;
    const wrapped = makeWrapper(t, current, kind === "method");
    t.original = current;
    try {
      Object.defineProperty(owner, last, typeof desc.value === "function" ? { ...desc, value: wrapped } : { ...desc, get: wrapped });
    } catch {
      return say(`${t.id}: ${last} cannot be replaced`);
    }
    t.bound = true;
  }

  const hook = {
    fn(id, get, set, mod, late) {
      const t = targets.get(id);
      if (!t || t.bound) return;
      const original = get();
      if (proxies.has(original)) return;
      if (typeof original !== "function") return host.note(`${id} is not a function, so it is not watched`);
      if (wire.isClass(original)) return host.note(`${id} is a class: its methods can be watched, its constructor cannot`);
      const wrapped = makeWrapper(t, original, false);
      let rebound = false;
      try {
        set(wrapped);
        rebound = true;
      } catch {
        // declared with const and not rewritten
      }
      const synced = syncExports(mod, original, wrapped);
      t.bound = rebound || synced;
      if (!t.bound) host.note(`${id} could not be watched: it is declared in a way that cannot be reassigned`);
      if (late && t.bound) host.note(`${id} was bound after its module finished loading: calls made while the module was still loading are not seen`);
    },
    member(id, get, segs, _mod, quiet, late) {
      const t = targets.get(id);
      if (!t || t.bound) return;
      bindMember(t, get(), segs, quiet ? () => {} : (text) => host.note(text));
      if (quiet) t.missedEarly = !t.bound; // not there yet (`Base.x = function () {}` comes later): the binder at the end tries again
      if ((late || (!quiet && t.missedEarly)) && t.bound) host.note(`${id} was bound after its module finished loading: calls made while the module was still loading are not seen`);
    },
    /** Targets that are not top-level bindings: `exports.f = function () {}`, `module.exports = { f() {} }`. */
    expo(id, mod, segs) {
      const t = targets.get(id);
      if (!t || t.bound) return;
      const exp = mod && mod.exports;
      if (exp === undefined || exp === null) return host.note(`${id} could not be watched: it is not a top-level name and the module exports nothing`);
      if (segs.length === 1 && typeof exp === "function" && exp.name === segs[0] && !proxies.has(exp) && !wire.isClass(exp)) {
        // module.exports = function name() {}
        const wrapped = makeWrapper(t, exp, false);
        mod.exports = wrapped;
        t.bound = true;
        return;
      }
      bindMember(t, exp, segs, (text) => host.note(`${id} could not be watched: it is not a top-level name and not found among the module's exports (${text.slice(id.length + 2)})`));
    },
    miss(id, error) {
      const t = targets.get(id);
      if (t && t.bound) return;
      const reason = error instanceof ReferenceError ? "no top-level name matches in its module" : error && error.message ? error.message : String(error);
      host.note(`${id} could not be watched: ${reason}`);
    },
    expose() {},
  };

  function syncExports(mod, original, wrapped) {
    if (!mod) return false;
    let changed = false;
    try {
      const d = Object.getOwnPropertyDescriptor(mod, "exports");
      const exp = d && "value" in d ? d.value : undefined;
      if (exp === original) {
        if (d.writable) {
          mod.exports = wrapped;
          changed = true;
        }
      } else if (exp && (typeof exp === "object" || typeof exp === "function")) {
        for (const key of Object.keys(exp)) {
          const kd = Object.getOwnPropertyDescriptor(exp, key);
          if (kd && kd.writable && kd.value === original) {
            exp[key] = wrapped;
            changed = true;
          }
        }
      }
    } catch {
      // read-only exports
    }
    return changed;
  }

  /** Whether this call is kept, and in which slot (the first half always, then a uniform sample). */
  function slotFor(t) {
    const n = t.outer;
    if (limit === 0) return -1;
    if (n <= first) return n - 1;
    const k = n - first;
    if (k <= resSize) return first + k - 1;
    const j = rand(k);
    return j < resSize ? first + j : -1;
  }

  function store(t, slot, seq, caseObject) {
    // Reservoir slots are chosen in call order. A late promise must not
    // displace a newer sample that has already filled the same slot.
    if (t.slots[slot]?.seq > seq) return;
    let line;
    try {
      line = JSON.stringify(caseObject);
    } catch {
      t.dropped++;
      return;
    }
    const bytes = Buffer.byteLength(line);
    if (bytes > limits.maxBytes) {
      t.tooBig++;
      return;
    }
    const old = t.slots[slot];
    const delta = bytes - (old ? old.bytes : 0);
    if (budget + delta > GLOBAL_BUDGET) {
      t.dropped++;
      return;
    }
    budget += delta;
    t.slots[slot] = { seq, line, bytes, id: caseObject.id };
  }

  /** Counts the inputs of one more call as new or seen before, until that costs too much. */
  function compareInputs(t, args, self) {
    const left = (t.left ??= { values: FP_BUDGET, hashed: 0, longText: FP_LONG_TEXT });
    try {
      // a method answers for its object too: the same argument on another object is another input
      if (left.values < FP_BUDGET - FP_EARLY && t.calls > 1000 && t.distinct.size * 2 > t.calls) t.incomplete = "most calls get an input of their own";
      else if (t.distinct.size < 1e6) {
        // A method stored on a plain object can read that object just like a prototype method.
        const receiver = t.thisKind === "method" || (t.thisKind === "static" && self !== null && typeof self === "object");
        t.distinct.add(structuralHash(args, left, receiver, self));
        left.hashed++;
      } else t.incomplete = "the count reached one million";
    } catch (error) {
      if (error instanceof InputsTooLarge) t.incomplete = "its inputs are too large to compare";
      else {
        t.incomplete = "an input could not be inspected without running application code";
        t.distinct.clear();
        return;
      }
    }
    if (t.incomplete) {
      // The cutoff call did not finish hashing. Keep counts only for a
      // contiguous prefix, never a partial fingerprint or the input values.
      if (left.hashed >= 64 && left.hashed === t.calls - 1)
        t.inputPrefix = { calls: left.hashed, distinct: t.distinct.size };
      t.distinct.clear();
    }
  }

  function makeWrapper(t, original, isMethod) {
    t.original = original;
    if (capture) {
      t.buildFlags = {};
      for (const name of wrap.buildFlags) {
        const flag = Object.getOwnPropertyDescriptor(globalThis, name);
        if (typeof flag?.value === "boolean") t.buildFlags[name] = flag.value;
      }
    }
    t.generator = types.isGeneratorFunction(original);
    scanSource(t, original);
    const proxy = (!capture && countingFunction(t, original, compareInputs)) || new Proxy(original, {
      apply(target, thisArg, args) {
        t.calls++;
        if (!capture) {
          if (!t.incomplete) compareInputs(t, args, thisArg);
          return Reflect.apply(target, thisArg, args);
        }
        // a call made by the target itself (recursion) is counted, but only the outermost call is recorded
        if (t.active > 0) return Reflect.apply(target, thisArg, args);
        t.outer++;
        t.active++;
        try {
          const seq = t.outer;
          const slot = slotFor(t);
          if (slot < 0) return Reflect.apply(target, thisArg, args);
          if (t.generator) {
            store(t, slot, seq, { id: `r${tag}-${seq}`, target: t.id, args: [], dur_s: 0, origin: "recorded", unusable: "a generator function: its calls cannot be replayed" });
            return Reflect.apply(target, thisArg, args);
          }
          return recordCall(t, slot, seq, target, thisArg, args, isMethod);
        } finally {
          t.active--;
        }
      },
    });
    proxies.add(proxy);
    return proxy;
  }

  /** The values of the environment variables the target's own source names, as `env` effects. */
  function envEffects(t) {
    const out = [];
    for (const name of t.envNames) {
      const value = Object.prototype.hasOwnProperty.call(process.env, name) ? process.env[name] : undefined;
      out.push({ kind: "env", key: name, request: { name }, response: wire.encode(value) });
    }
    return out;
  }

  function recordCall(t, slot, seq, target, thisArg, args, isMethod) {
    let before = null;
    let beforeArgsJson = null;
    let beforeThisJson = null;
    let unusable = null;
    const withThis = isMethod && thisArg !== undefined && thisArg !== null && typeof thisArg === "object";
    try {
      const values = withThis ? [...args, thisArg] : args.slice();
      const encoded = wire.encodeAll(values, limits);
      before = { args: withThis ? encoded.slice(0, -1) : encoded, this: withThis ? encoded[encoded.length - 1] : undefined };
      beforeArgsJson = JSON.stringify(before.args);
      beforeThisJson = withThis ? JSON.stringify(before.this) : null;
      const bad = wire.firstOpaque(encoded);
      if (bad) unusable = `an argument is not data (${bad})`;
    } catch (error) {
      if (error && error.wireLimit) t.tooBig++;
      else t.dropped++;
      return Reflect.apply(target, thisArg, args);
    }
    const ctx = useEffects ? effects.newRecording() : null;
    const env = useEffects ? envEffects(t) : [];
    const atMs = Date.now(); // the program's own clock: nothing is pinned while the program runs
    const started = hr();
    const done = (outcome, thrown) => {
      const dur = Number(hr() - started) / 1e9;
      const c = { id: `r${tag}-${seq}`, target: t.id, args: before.args };
      if (before.this !== undefined) c.this = before.this;
      try {
        if (thrown) c.raised = { type: ctorName(outcome), message: String(outcome && outcome.message !== undefined ? outcome.message : outcome) };
        else {
          const result = wire.encode(outcome, limits);
          c.result = result;
          const bad = wire.firstOpaque(result);
          if (bad && !unusable) unusable = `the result is not data (${bad})`;
        }
        const values = withThis ? [...args, thisArg] : args.slice();
        const after = wire.encodeAll(values, limits);
        const afterArgs = withThis ? after.slice(0, -1) : after;
        if (JSON.stringify(afterArgs) !== beforeArgsJson) c.args_after = afterArgs;
        if (withThis && JSON.stringify(after[after.length - 1]) !== beforeThisJson) c.this_after = after[after.length - 1];
      } catch (error) {
        if (error && error.wireLimit) t.tooBig++;
        else t.dropped++;
        return;
      }
      c.dur_s = dur;
      c.at_ms = atMs;
      c.origin = "recorded";
      const finish = () => {
        if (ctx) {
          const list = [...env, ...effects.effectsOf(ctx)];
          if (list.length) c.effects = list;
          if (ctx.failed && !unusable) unusable = ctx.failed;
          if (ctx.touched && !t.touched) t.touched = ctx.touched;
        }
        if (unusable) c.unusable = unusable;
        store(t, slot, seq, c);
      };
      if (ctx && ctx.pending.length) Promise.allSettled(ctx.pending).then(finish, finish);
      else finish();
    };
    let result;
    try {
      result = ctx ? effects.run(ctx, () => Reflect.apply(target, thisArg, args)) : Reflect.apply(target, thisArg, args);
    } catch (error) {
      done(error, true);
      throw error;
    }
    let then, nativePromise;
    if (result !== null && typeof result === "object") {
      try {
        then = wire.read(result, "then");
        nativePromise = types.isPromise(result) && wire.read(result, "constructor") === Promise && then === Promise.prototype.then;
      } catch {
        t.dropped++;
        return result;
      }
    }
    if (nativePromise) {
      return then.call(result,
        (value) => {
          done(value, false);
          return value;
        },
        (error) => {
          done(error, true);
          throw error;
        },
      );
    }
    if (typeof then === "function") unusable = unusable || "returns a custom thenable (not data)";
    done(result, false);
    return result;
  }

  /** Classes the decoder may rebuild: the ones in the watched modules and on the globals. */
  const classes = (name) => {
    if (classRegistry.has(name)) return classRegistry.get(name);
    let found;
    try {
      const cache = require("node:module")._cache;
      outer: for (const entry of Object.values(cache)) {
        const exp = entry && entry.exports;
        if (!exp) continue;
        if (typeof exp === "function" && exp.name === name && wire.isClass(exp)) {
          found = exp;
          break;
        }
        if (typeof exp === "object" || typeof exp === "function") {
          for (const key of Object.keys(exp)) {
            const v = exp[key];
            if (typeof v === "function" && v.name === name && wire.isClass(v)) {
              found = v;
              break outer;
            }
          }
        }
      }
    } catch {
      // no class found: the value comes back as a plain object
    }
    classRegistry.set(name, found);
    return found;
  };

  // ---------------------------------------------------------------- edge cases (derived in another process)

  /** Targets whose edge cases may be asked of the original: nothing outside was touched, nothing was changed. */
  function eligible() {
    const out = [];
    for (const t of targets.values()) {
      if (!t.bound || t.generator || !t.original || t.touched || t.envNames.length || t.envDynamic || t.reaches) continue;
      const kept = t.slots.filter(Boolean).sort((a, b) => a.seq - b.seq).map((s) => JSON.parse(s.line));
      if (!kept.length || kept.some((c) => c.args_after || c.this_after || (c.effects && c.effects.length))) continue;
      const usable = kept.filter((c) => !c.unusable && !c.raised && c.origin === "recorded");
      if (usable.length) out.push({ t, usable });
    }
    return out;
  }

  /** The inputs to ask about for one target: [{ args, this }] as wire values, never the recorded ones. */
  function candidatesOf(usable) {
    const seen = new Set(usable.map((c) => JSON.stringify(c.args) + "|" + JSON.stringify(c.this === undefined ? null : c.this)));
    const out = [];
    const add = (args, thisValue) => {
      if (out.length >= EDGE_LIMIT) return;
      let encoded;
      let key;
      try {
        encoded = wire.encodeAll(args, limits);
        key = JSON.stringify(encoded) + "|" + JSON.stringify(thisValue === undefined ? null : thisValue);
        if (seen.has(key) || wire.firstOpaque(encoded)) return;
      } catch {
        return;
      }
      seen.add(key);
      out.push({ args: encoded, this: thisValue });
    };
    const grown = [];
    for (const c of usable.slice(0, EDGE_SAMPLE)) {
      let base;
      try {
        const decoded = wire.decodeAll(c.args, classes);
        base = decoded.map(small);
      } catch {
        continue;
      }
      for (let i = 0; i < base.length; i++) {
        for (const e of edgeValues(base[i])) add(base.map((a, j) => (j === i ? e : a)), c.this);
        if (!grown.includes(i) && bigger(base[i], 2) !== null) grown.push(i);
      }
      if (c === usable[0]) {
        // the first recorded input, made bigger a step at a time (the helper process drops what takes too long)
        for (const i of grown) for (const factor of GROW) {
          const big = bigger(base[i], factor);
          if (big === null) break;
          add(base.map((a, j) => (j === i ? big : a)), c.this);
        }
      }
    }
    return out;
  }

  /**
   * Asks the original about boundary inputs in a separate process (the harness, with writing files, starting
   * programs and the network blocked), so the user's own process is never asked to run invented inputs. Returns
   * the number of edge cases kept. Blocks for at most `budgetS` seconds.
   */
  function deriveEdges(rtDir, budgetS) {
    const plan = [];
    const lines = [{ op: "hello", version: 1 }];
    for (const { t, usable } of eligible()) {
      const cands = candidatesOf(usable);
      if (!cands.length) continue;
      const loadAt = lines.length;
      lines.push({ op: "load", target: { file: t.file, name: t.name, line: t.line } });
      const handle = plan.filter((p) => p.load).length + 1;
      plan.push({ load: true, at: loadAt, t });
      for (const cand of cands) {
        const input = cand.this === undefined ? { args: cand.args } : { args: cand.args, this: cand.this };
        plan.push({ call: true, at: lines.length, t, cand });
        lines.push({ op: "call", handle, case: input, mode: "pure", timeout_s: 0.5 });
      }
    }
    if (!plan.length) return 0;
    lines.push({ op: "bye" });
    const cp = require("node:child_process");
    const spawnSync = cp.spawnSync.__faOriginal || cp.spawnSync;
    const env = { ...process.env, FAST_PROBE_EDGE_SANDBOX: "1" };
    delete env[ENV_SPEC];
    let result;
    try {
      result = spawnSync(process.execPath, [path.join(rtDir, "harness.mjs")], {
        input: lines.map((l) => JSON.stringify(l)).join("\n") + "\n",
        cwd: path.resolve(spec.root || process.cwd()),
        env,
        encoding: "utf8",
        timeout: Math.max(500, Math.round(budgetS * 1000)),
        maxBuffer: 512 * 1024 * 1024,
        stdio: ["pipe", "pipe", "ignore"],
        windowsHide: true,
      });
    } catch (error) {
      host.note(`edge cases could not be derived: ${error && error.message}`);
      return 0;
    }
    if (result.error && !result.stdout) {
      host.note(`edge cases could not be derived: ${result.error.message}`);
      return 0;
    }
    if (result.error) host.note("edge cases: the helper process ran out of time, so only some were derived");
    const replies = String(result.stdout || "").split("\n").filter((l) => l.trim());
    const counts = new Map();
    let kept = 0;
    for (const step of plan) {
      if (!step.call) continue;
      let reply;
      try {
        reply = JSON.parse(replies[step.at] || "null");
      } catch {
        break;
      }
      // a call the closed world had to refuse something for is not an answer of the original on its own
      if (!reply || !reply.ok || reply.raised || reply.args_after || reply.this_after || reply.effects_ok === false || reply.result === undefined || wire.firstOpaque(reply.result)) continue;
      const n = (counts.get(step.t) || 0) + 1;
      counts.set(step.t, n);
      // asked in the pinned world of the default pin: the case says at which clock, so a replay stands there too
      const c = { id: `e${tag}-${n}`, target: step.t.id, args: step.cand.args, result: reply.result, dur_s: reply.dur_s || 0, at_ms: DERIVED_AT_MS, origin: "edge" };
      if (step.cand.this !== undefined) c.this = step.cand.this;
      step.t.edges.push(JSON.stringify(c));
      kept++;
    }
    return kept;
  }

  return {
    targets,
    capture,
    hook,
    classes,
    deriveEdges,
    /** Writes the cases of this process. */
    writeCases(file) {
      const lines = [];
      for (const t of targets.values()) {
        const kept = t.slots.filter(Boolean).sort((a, b) => a.seq - b.seq);
        for (const s of kept) lines.push(s.line);
        for (const e of t.edges) lines.push(e);
      }
      const tmp = `${file}.tmp`;
      writeFileSync(tmp, lines.length ? lines.join("\n") + "\n" : "");
      fs.renameSync(tmp, file);
    },
    /** Fills the report: calls_seen, census functions, notes about what could not be watched. */
    fillReport(report) {
      const uncounted = new Map();
      const unwatched = new Map();
      const together = (notes, reason, id) => notes.set(reason, [...(notes.get(reason) || []), id]);
      for (const t of targets.values()) {
        report.calls_seen[t.id] = t.calls;
        if (capture && t.calls > 0 && t.buildFlags) {
          if (!report.build_flags) report.build_flags = {};
          report.build_flags[t.id] = t.buildFlags;
        }
        if (!capture) {
          report.functions.push({
            file: t.file,
            line: t.line,
            name: t.name,
            project: true,
            package: null,
            self_s: 0,
            total_s: 0,
            calls: t.bound || t.calls ? t.calls : null, // never watched is not the same as never called
            distinct_args: t.incomplete || !t.bound ? null : t.distinct.size,
            ...(t.bound && t.inputPrefix ? { input_prefix: t.inputPrefix } : {}),
          });
        }
        if (t.tooBig) report.notes.push(`${t.id}: ${t.tooBig} calls were too big to record`);
        if (t.dropped) report.notes.push(`${t.id}: ${t.dropped} calls could not be recorded`);
        if (t.incomplete) together(uncounted, t.incomplete, t.id);
        if (capture && t.calls > t.outer) report.notes.push(`${t.id}: it calls itself; ${t.calls - t.outer} recursive calls were counted but only the ${t.outer} outermost calls are recorded`);
        if (capture && t.touched) report.notes.push(`${t.id}: it reached the outside world (${t.touched}) in a way that is not recorded, so a replay refuses that part and no edge cases are derived`);
        if (capture && t.envNames.length) report.notes.push(`${t.id}: it reads process.env (${t.envNames.join(", ")}): those values are recorded as env effects`);
        if (capture && t.envDynamic) report.notes.push(`${t.id}: it reads process.env in a way that cannot be recorded (a computed name or the whole object): a replay uses the real environment`);
        if (!t.bound && t.calls === 0 && !wrap.unusableReason(t.name)) together(unwatched, "its module was not loaded, or it cannot be reached", t.id);
      }
      for (const [reason, ids] of uncounted) report.notes.push(`distinct input count unavailable because ${reason}: ${shortList(ids)}`);
      for (const [reason, ids] of unwatched) report.notes.push(`not watched in this process (${reason}): ${shortList(ids)}`);
    },
  };
}

module.exports = { createRecorder, shortList, fingerprint, edgeValues, bigger, small };
