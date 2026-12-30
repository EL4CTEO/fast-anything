// fast-anything wire format for Node.js: the table of fa_core::wire, both directions.
// No dependencies. Used by probe.cjs (recording) and harness.mjs (replaying).
//
// A value is JSON; what JSON cannot say is an object with a "$t" tag:
//   float (NaN, Infinity, -Infinity, -0.0), int (BigInt), bytes (Buffer, Uint8Array, ArrayBuffer,
//   DataView), ndarray (other typed arrays), set, map, dict (an object whose keys are not in sorted order),
//   datetime (Date), undefined, object (class instances, errors, regular expressions), shared + ref (shared
//   and cyclic values), opaque (not data).
// A key that is "t" after one or more "$" gets one more "$" ("$t" is written "$$t", "$$t" as "$$$t"), and
// reading takes it off again.
//
// A plain JSON object is an object whose keys are in sorted order (by code point). The order of keys is part of
// a value (it decides what iterating gives) and JSON objects do not keep it, so an object whose keys are in any
// other order is written {"$t":"dict","v":[[key,value],...]} in its own order, and rebuilt in that order.
//
// Shared and cyclic containers: the first time one is written it is wrapped as
//   {"$t":"shared","id":N,"v":<the normal encoding>}
// and every later mention is {"$t":"ref","id":N}. Ids count from 1 in order of first appearance.
"use strict";

const { Buffer } = require("node:buffer");
const util = require("node:util");
const types = util.types;

const TAG = "$t";
const DEFAULT_LIMITS = { maxDepth: 200, maxItems: 4e6, maxBytes: 64 * 1024 * 1024 };

/** Thrown when a value is too deep or too big to be recorded. `wireLimit` is true. */
class WireLimit extends Error {
  constructor(message) {
    super(message);
    this.name = "WireLimit";
    this.wireLimit = true;
  }
}

/** Thrown when a wire value cannot be turned back into a JavaScript value. */
class WireError extends Error {
  constructor(message) {
    super(message);
    this.name = "WireError";
  }
}

const DTYPE = {
  Int8Array: "int8",
  Uint8ClampedArray: "uint8c",
  Int16Array: "int16",
  Uint16Array: "uint16",
  Int32Array: "int32",
  Uint32Array: "uint32",
  Float32Array: "float32",
  Float64Array: "float64",
  BigInt64Array: "int64",
  BigUint64Array: "uint64",
  Float16Array: "float16",
};
const DTYPE_CTOR = {};
for (const [ctor, dtype] of Object.entries(DTYPE)) if (typeof globalThis[ctor] === "function") DTYPE_CTOR[dtype] = globalThis[ctor];

const hasOwn = Object.prototype.hasOwnProperty;

/** Assigns a data property even for the key "__proto__". */
function setKey(object, key, value) {
  if (key === "__proto__") Object.defineProperty(object, key, { value, enumerable: true, writable: true, configurable: true });
  else object[key] = value;
}

const ESCAPED_KEY = /^\$+t$/;
const UNESCAPE_KEY = /^\$\$+t$/;
const escapeKey = (key) => (ESCAPED_KEY.test(key) ? "$" + key : key);
const unescapeKey = (key) => (UNESCAPE_KEY.test(key) ? key.slice(1) : key);

const opaque = (cls, repr, whole) => ({ [TAG]: "opaque", class: String(cls), repr: whole ? String(repr) : String(repr).slice(0, 200) });

/** The source of a class and of the classes it extends, as code with strings and comments blanked. */
const traitsCache = new WeakMap();
/**
 * What a class needs when its instances are rebuilt from data: `privates` (the source uses #private fields, whose
 * state is not visible from outside, so an instance cannot be rebuilt) and `construct` (it has arrow-function or
 * function-valued fields, which only the constructor can put back).
 */
function classTraits(ctor) {
  let known = traitsCache.get(ctor);
  if (known) return known;
  known = { privates: false, construct: false };
  try {
    const { codeOnly } = require("./wrap.cjs");
    for (let c = ctor, hops = 0; typeof c === "function" && c !== Function.prototype && hops < 20; c = Object.getPrototypeOf(c), hops++) {
      const text = Function.prototype.toString.call(c);
      if (!/^class[\s{]/.test(text)) break;
      const code = codeOnly(text);
      if (/#[A-Za-z_$]/.test(code)) known.privates = true;
      if (/(?:^|[;{}\n])[ \t]*(?:(?:public|private|protected|readonly|declare)[ \t]+)*[A-Za-z_$][\w$]*[ \t]*(?::[^=;\n]*)?=[ \t]*(?:async[ \t]+)?(?:function\b|\([^)]*\)[ \t]*(?::[^=;{]*)?=>|[A-Za-z_$][\w$]*[ \t]*=>)/.test(code)) known.construct = true;
    }
  } catch {
    // unknown source: treat the class as plain
  }
  traitsCache.set(ctor, known);
  return known;
}

let streamClasses = null;
/** Classes whose instances are handles, not data. Loaded once, lazily (requiring them at start-up is not free). */
function handleClasses() {
  if (streamClasses) return streamClasses;
  streamClasses = [];
  const add = (load) => {
    try {
      const c = load();
      if (typeof c === "function") streamClasses.push(c);
    } catch {
      // module not available in this runtime
    }
  };
  add(() => require("node:stream").Stream);
  add(() => require("node:net").Server);
  add(() => require("node:child_process").ChildProcess);
  add(() => require("node:worker_threads").Worker);
  for (const name of ["ReadableStream", "WritableStream", "TransformStream", "AbortController", "AbortSignal", "MessagePort"]) add(() => globalThis[name]);
  return streamClasses;
}

const nativeCache = new WeakMap();
/** True when the class is implemented by the runtime itself, not written in JavaScript. */
function isNativeClass(ctor) {
  let known = nativeCache.get(ctor);
  if (known === undefined) {
    try {
      known = /\{\s*\[native code\]\s*\}\s*$/.test(Function.prototype.toString.call(ctor));
    } catch {
      known = true;
    }
    nativeCache.set(ctor, known);
  }
  return known;
}

const NATIVE_DATA = new Set(["Object", "Array", "Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "EvalError", "URIError", "AggregateError"]);

function ctorName(value) {
  let proto;
  try {
    proto = Object.getPrototypeOf(value);
  } catch {
    return "";
  }
  if (proto === null || proto === Object.prototype) return "Object";
  let ctor;
  try {
    ctor = read(proto, "constructor");
  } catch {
    return "";
  }
  const name = typeof ctor === "function" && read(ctor, "name");
  return typeof name === "string" ? name : "";
}

function isPlainObject(value) {
  const proto = Object.getPrototypeOf(value);
  if (proto === null || proto === Object.prototype) return true;
  // an object made in another realm (a vm context): its prototype's prototype is null
  return Object.getPrototypeOf(proto) === null && ctorName(value) === "Object";
}

/** What kind of thing `value` (an object) is, for both passes of the encoder. */
function kindOf(value) {
  if (types.isProxy(value)) throw new WireError("proxy values cannot be inspected");
  if (Array.isArray(value)) return "array";
  if (types.isDate(value)) return "date";
  if (Buffer.isBuffer(value)) return "buffer";
  if (types.isUint8Array(value)) return "bytes";
  if (types.isTypedArray(value)) return "typed";
  if (types.isArrayBuffer(value)) return "arraybuffer";
  if (types.isDataView(value)) return "dataview";
  if (types.isSet(value)) return "set";
  if (types.isMap(value)) return "map";
  if (types.isRegExp(value)) return "regexp";
  if (value instanceof URL || value instanceof URLSearchParams) return "url";
  if (types.isNativeError(value)) return "error";
  if (types.isPromise(value)) return "promise";
  if (types.isGeneratorObject(value)) return "generator";
  if (types.isWeakMap(value) || types.isWeakSet(value) || types.isModuleNamespaceObject(value) || types.isSharedArrayBuffer(value)) return "handle";
  if (types.isBoxedPrimitive(value)) return "boxed";
  if (isPlainObject(value)) return "plain";
  for (const cls of handleClasses()) if (value instanceof cls) return "handle";
  if (typeof read(value, "then") === "function") return "promise";
  const ctor = ctorName(value);
  if (ctor === "") return "instance";
  if (!NATIVE_DATA.has(ctor)) {
    let c;
    try {
      c = read(Object.getPrototypeOf(value), "constructor");
    } catch {
      return "handle";
    }
    if (typeof c === "function" && isNativeClass(c)) return "handle";
  }
  return "instance";
}

/**
 * Whether the keys, as they would be written, are in sorted order by Unicode code point. UTF-16 order agrees with it below U+D800 only, so a
 * key holding a character from there up is never called sorted (the object is written as a dict, which is always right).
 */
function inSortedOrder(keys) {
  for (let i = 0; i < keys.length; i++) {
    if (/[\ud800-\uffff]/.test(keys[i])) return false;
    if (i > 0 && !(keys[i - 1] < keys[i])) return false;
  }
  return true;
}

function ownKeys(value) {
  try {
    return Object.keys(value);
  } catch {
    return [];
  }
}

// Probes must never run an application getter to inspect a value. A call
// containing an accessor or proxy is not a replayable data sample.
function read(value, key) {
  for (let obj = value; obj != null; obj = Object.getPrototypeOf(obj)) {
    if (types.isProxy(obj)) throw new WireError("proxy values cannot be inspected");
    const field = Object.getOwnPropertyDescriptor(obj, key);
    if (!field) continue;
    if (!hasOwn.call(field, "value")) throw new WireError("property accessor cannot be inspected");
    return field.value;
  }
}

/** The values inside one container, in the order the encoder visits them (pass one only counts). */
function childrenOf(value, kind) {
  switch (kind) {
    case "array": {
      const out = [];
      for (let i = 0; i < value.length; i++) out.push(read(value, i));
      return out;
    }
    case "set":
      return [...Set.prototype.values.call(value)];
    case "map": {
      const out = [];
      for (const [k, v] of Map.prototype.entries.call(value)) out.push(k, v);
      return out;
    }
    case "plain":
    case "instance":
      return ownKeys(value).map((k) => read(value, k));
    case "error": {
      const out = ownKeys(value).filter((k) => k !== "message" && k !== "stack").map((k) => read(value, k));
      if (hasOwn.call(value, "cause")) out.push(read(value, "cause"));
      return out;
    }
    default:
      return [];
  }
}

/** The containers that appear more than once (or inside themselves) in `root`. */
function findShared(root, limits) {
  const shared = new Set();
  const seen = new Set();
  const inProgress = new Set();
  let visited = 0;
  // iterative depth-first walk: a stack of [value, kind, children, next index]
  const stack = [];
  const open = (value) => {
    if (value === null || typeof value !== "object") return;
    if (seen.has(value)) {
      shared.add(value);
      return;
    }
    seen.add(value);
    const kind = kindOf(value);
    const kids = childrenOf(value, kind);
    visited += kids.length + 1;
    if (visited > limits.maxItems) throw new WireLimit(`more than ${limits.maxItems} values in one case`);
    if (kids.length === 0) return;
    if (stack.length >= limits.maxDepth) throw new WireLimit(`nested deeper than ${limits.maxDepth} levels`);
    inProgress.add(value);
    stack.push([value, kids, 0]);
  };
  open(root);
  while (stack.length) {
    const top = stack[stack.length - 1];
    if (top[2] >= top[1].length) {
      inProgress.delete(top[0]);
      stack.pop();
      continue;
    }
    const child = top[1][top[2]++];
    if (child !== null && typeof child === "object" && inProgress.has(child)) shared.add(child);
    else open(child);
  }
  return shared;
}

class Encoder {
  constructor(limits, shared) {
    this.limits = limits;
    this.shared = shared;
    this.ids = new Map();
    this.nextId = 1;
    this.items = 0;
    this.bytes = 0;
  }

  count(bytes) {
    this.items += 1;
    this.bytes += bytes;
    if (this.items > this.limits.maxItems) throw new WireLimit(`more than ${this.limits.maxItems} values in one case`);
    if (this.bytes > this.limits.maxBytes) throw new WireLimit(`more than ${this.limits.maxBytes} bytes in one case`);
  }

  enc(value, depth) {
    switch (typeof value) {
      case "string":
        this.count(value.length + 2);
        // a lone surrogate has no JSON form: the opaque value carries the escaped text, so two different strings differ
        return value.isWellFormed() ? value : opaque("string", `ill-formed UTF-16: ${JSON.stringify(value)}`, true);
      case "number":
        this.count(8);
        if (Number.isFinite(value)) return Object.is(value, -0) ? { [TAG]: "float", v: "-0.0" } : value;
        return { [TAG]: "float", v: Number.isNaN(value) ? "NaN" : value > 0 ? "Infinity" : "-Infinity" };
      case "boolean":
        this.count(5);
        return value;
      case "undefined":
        this.count(9);
        return { [TAG]: "undefined" };
      case "bigint":
        this.count(24);
        return { [TAG]: "int", v: value.toString() };
      case "symbol":
        return opaque("symbol", value.toString());
      case "function":
        return opaque(isClass(value) ? "class" : "function", read(value, "name") || "anonymous");
      default:
        if (value === null) {
          this.count(4);
          return null;
        }
        return this.object(value, depth);
    }
  }

  object(value, depth) {
    if (depth > this.limits.maxDepth) throw new WireLimit(`nested deeper than ${this.limits.maxDepth} levels`);
    if (this.shared.has(value)) {
      const known = this.ids.get(value);
      if (known !== undefined) return { [TAG]: "ref", id: known };
      const id = this.nextId++;
      this.ids.set(value, id);
      return { [TAG]: "shared", id, v: this.container(value, depth) };
    }
    return this.container(value, depth);
  }

  fields(value, keys, depth) {
    const out = {};
    for (const key of keys) setKey(out, escapeKey(key), this.enc(read(value, key), depth + 1));
    return out;
  }

  container(value, depth) {
    const kind = kindOf(value);
    switch (kind) {
      case "array": {
        const out = new Array(value.length);
        for (let i = 0; i < value.length; i++) out[i] = this.enc(read(value, i), depth + 1);
        return out;
      }
      case "date": {
        this.count(40);
        const ms = Date.prototype.getTime.call(value);
        return { [TAG]: "datetime", v: Number.isNaN(ms) ? "Invalid Date" : Date.prototype.toISOString.call(value) };
      }
      case "buffer":
      case "bytes": {
        this.count(value.byteLength * 1.4 + 20);
        const out = { [TAG]: "bytes", b64: Buffer.from(value.buffer, value.byteOffset, value.byteLength).toString("base64") };
        if (kind === "buffer") out.class = "Buffer";
        return out;
      }
      case "typed": {
        this.count(value.byteLength * 1.4 + 40);
        const name = Object.prototype.toString.call(value).slice(8, -1);
        const dtype = DTYPE[name];
        if (!dtype) return opaque(name, "typed array of an unknown kind");
        return {
          [TAG]: "ndarray",
          dtype,
          shape: [value.length],
          b64: Buffer.from(value.buffer, value.byteOffset, value.byteLength).toString("base64"),
        };
      }
      case "arraybuffer":
        this.count(value.byteLength * 1.4 + 20);
        return { [TAG]: "bytes", class: "ArrayBuffer", b64: Buffer.from(value).toString("base64") };
      case "dataview":
        this.count(value.byteLength * 1.4 + 20);
        return {
          [TAG]: "bytes",
          class: "DataView",
          b64: Buffer.from(value.buffer, value.byteOffset, value.byteLength).toString("base64"),
        };
      case "set": {
        const items = [];
        for (const item of Set.prototype.values.call(value)) items.push(this.enc(item, depth + 1));
        return { [TAG]: "set", v: items };
      }
      case "map": {
        const pairs = [];
        for (const [k, v] of Map.prototype.entries.call(value)) pairs.push([this.enc(k, depth + 1), this.enc(v, depth + 1)]);
        return { [TAG]: "map", v: pairs };
      }
      case "url":
        this.count(40 + String(value).length);
        return { [TAG]: "object", class: value instanceof URL ? "URL" : "URLSearchParams", fields: { href: String(value) } };
      case "regexp":
        this.count(40);
        return { [TAG]: "object", class: "RegExp", fields: { source: value.source, flags: value.flags, lastIndex: value.lastIndex } };
      case "error": {
        const keys = ownKeys(value).filter((k) => k !== "message" && k !== "stack");
        const fields = { name: String(read(value, "name")), message: String(read(value, "message")) };
        for (const key of keys) if (key !== "name") setKey(fields, escapeKey(key), this.enc(read(value, key), depth + 1));
        if (hasOwn.call(value, "cause")) fields.cause = this.enc(read(value, "cause"), depth + 1);
        this.count(60);
        return { [TAG]: "object", class: ctorName(value) || "Error", fields };
      }
      case "boxed":
        this.count(16);
        return { [TAG]: "object", class: ctorName(value), fields: { value: this.enc(value.valueOf(), depth + 1) } };
      case "plain": {
        this.count(2);
        const keys = ownKeys(value);
        if (!inSortedOrder(keys.map(escapeKey))) {
          // the order of the keys is part of the value: a plain JSON object would lose it
          const pairs = [];
          for (const key of keys) pairs.push([key, this.enc(read(value, key), depth + 1)]);
          return { [TAG]: "dict", v: pairs };
        }
        const out = {};
        for (const key of keys) setKey(out, escapeKey(key), this.enc(read(value, key), depth + 1));
        return out;
      }
      case "instance": {
        this.count(20);
        const name = ctorName(value);
        const proto = Object.getPrototypeOf(value);
        const ctor = proto && read(proto, "constructor");
        if (typeof ctor === "function" && classTraits(ctor).privates) {
          return opaque(name, "the class has #private fields: its state cannot be written down or rebuilt");
        }
        // function-valued own fields (arrow functions in class fields) come from the constructor, not from data
        const keys = ownKeys(value).filter((k) => typeof read(value, k) !== "function");
        return { [TAG]: "object", class: name, fields: this.fields(value, keys.map(String), depth) };
      }
      case "promise":
        return opaque("Promise", "a promise is not data");
      case "generator":
        return opaque("Generator", "a generator is not data");
      default:
        return opaque(ctorName(value) || "object", "not data (a handle, stream or socket)");
    }
  }
}

/** True for a class constructor (as opposed to an ordinary function). */
function isClass(fn) {
  try {
    return /^class[\s{]/.test(Function.prototype.toString.call(fn));
  } catch {
    return false;
  }
}

/**
 * Encodes any JavaScript value into the wire format (a JSON-ready tree).
 * `limits` may set maxDepth, maxItems and maxBytes; past them it throws WireLimit.
 */
function encode(value, limits) {
  const lim = limits ? { ...DEFAULT_LIMITS, ...limits } : DEFAULT_LIMITS;
  const shared = value !== null && typeof value === "object" ? findShared(value, lim) : new Set();
  return new Encoder(lim, shared).enc(value, 0);
}

/**
 * Encodes several values that belong together (the arguments and the receiver of one call), so a value
 * shared between them is written once and referred to by id. Returns an array of the encodings.
 */
function encodeAll(values, limits) {
  const lim = limits ? { ...DEFAULT_LIMITS, ...limits } : DEFAULT_LIMITS;
  const shared = findShared(values, lim);
  const encoder = new Encoder(lim, shared);
  return values.map((v) => encoder.enc(v, 1));
}

/** True when the encoded tree holds something that is not data, at any depth. */
function hasOpaque(wire) {
  if (wire === null || typeof wire !== "object") return false;
  if (Array.isArray(wire)) return wire.some(hasOpaque);
  if (wire[TAG] === "opaque") return true;
  for (const key of Object.keys(wire)) if (hasOpaque(wire[key])) return true;
  return false;
}

/** The first opaque value in the tree, as "class: repr", or null. */
function firstOpaque(wire) {
  if (wire === null || typeof wire !== "object") return null;
  if (Array.isArray(wire)) {
    for (const item of wire) {
      const found = firstOpaque(item);
      if (found) return found;
    }
    return null;
  }
  if (wire[TAG] === "opaque") return wire.repr ? `${wire.class}, ${String(wire.repr).slice(0, 80)}` : wire.class;
  for (const key of Object.keys(wire)) {
    const found = firstOpaque(wire[key]);
    if (found) return found;
  }
  return null;
}

const FLOATS = { NaN: NaN, Infinity: Infinity, "-Infinity": -Infinity, "-0.0": -0, "-0": -0, "0.0": 0 };

class Decoder {
  constructor(classes) {
    this.classes = classes || (() => undefined);
    this.refs = new Map();
    this.pending = null;
  }

  /** Registers a container the moment it exists, so a cycle inside it can point back to it. */
  reg(container) {
    if (this.pending !== null) {
      this.refs.set(this.pending, container);
      this.pending = null;
    }
    return container;
  }

  dec(w) {
    if (w === null || typeof w !== "object") return w;
    if (Array.isArray(w)) {
      const out = this.reg([]);
      for (let i = 0; i < w.length; i++) out.push(this.dec(w[i]));
      return out;
    }
    const tag = w[TAG];
    if (tag === undefined) {
      const out = this.reg({});
      for (const key of Object.keys(w)) setKey(out, unescapeKey(key), this.dec(w[key]));
      return out;
    }
    switch (tag) {
      case "float": {
        const v = FLOATS[w.v];
        if (v === undefined && !(w.v in FLOATS)) {
          const n = Number(w.v);
          if (Number.isNaN(n)) throw new WireError(`unknown float ${w.v}`);
          return n;
        }
        return v;
      }
      case "int":
        return BigInt(w.v);
      case "undefined":
        return undefined;
      case "bytes":
        return this.bytes(w);
      case "ndarray":
        return this.ndarray(w);
      case "tuple": {
        const out = this.reg([]);
        for (const item of w.v) out.push(this.dec(item));
        return out;
      }
      case "set": {
        const out = this.reg(new Set());
        for (const item of w.v) out.add(this.dec(item));
        return out;
      }
      case "map": {
        const out = this.reg(new Map());
        for (const [k, v] of w.v) out.set(this.dec(k), this.dec(v));
        return out;
      }
      case "dict": {
        const out = this.reg({});
        for (const [k, v] of w.v) setKey(out, String(k), this.dec(v));
        return out;
      }
      case "date":
      case "datetime":
        return this.reg(new Date(w.v));
      case "object":
        return this.instance(w);
      case "shared": {
        if (!hasOwn.call(w, "v")) throw new WireError(`shared ${w.id} holds no value`);
        this.pending = w.id;
        const value = this.dec(w.v);
        if (this.pending !== null) {
          this.refs.set(w.id, value);
          this.pending = null;
        }
        return value;
      }
      case "ref": {
        if (hasOwn.call(w, "v")) throw new WireError(`ref ${w.id} carries a value: the first appearance is written as shared`);
        if (!this.refs.has(w.id)) throw new WireError(`reference ${w.id} points at nothing`);
        return this.refs.get(w.id);
      }
      case "opaque":
        throw new WireError(`${w.class} is not data and cannot be rebuilt`);
      default:
        throw new WireError(`unsupported wire tag ${tag}`);
    }
  }

  bytes(w) {
    const raw = Buffer.from(w.b64, "base64");
    if (w.class === "Buffer") return this.reg(raw);
    const ab = new ArrayBuffer(raw.length);
    new Uint8Array(ab).set(raw);
    if (w.class === "ArrayBuffer") return ab;
    if (w.class === "DataView") return new DataView(ab);
    return this.reg(new Uint8Array(ab));
  }

  ndarray(w) {
    const Ctor = DTYPE_CTOR[w.dtype];
    if (!Ctor) throw new WireError(`unsupported array type ${w.dtype}`);
    const raw = Buffer.from(w.b64, "base64");
    const ab = new ArrayBuffer(raw.length);
    new Uint8Array(ab).set(raw);
    return this.reg(new Ctor(ab));
  }

  instance(w) {
    const cls = w.class;
    const fields = w.fields || {};
    if (cls === "RegExp") {
      const re = this.reg(new RegExp(fields.source, fields.flags));
      re.lastIndex = fields.lastIndex || 0;
      return re;
    }
    if (cls === "URL" && typeof fields.href === "string") return this.reg(new URL(fields.href));
    if (cls === "URLSearchParams" && typeof fields.href === "string") return this.reg(new URLSearchParams(fields.href));
    if (cls === "Number" || cls === "String" || cls === "Boolean") return this.reg(Object(this.dec(fields.value)));
    let Class = cls ? this.classes(cls) : undefined;
    if (!Class && cls && /(^|[a-z])Error$/.test(cls) && typeof globalThis[cls] === "function") Class = globalThis[cls];
    if (typeof Class === "function" && Class.prototype && typeof Class.prototype === "object") {
      if (Class === Error || Class.prototype instanceof Error) return this.error(w, Class);
      let made = null;
      if (classTraits(Class).construct) {
        // function-valued fields exist only after the constructor ran; the recorded fields are put on top of it
        try {
          made = Reflect.construct(Class, []);
        } catch {
          made = null;
        }
      }
      if (made === null || typeof made !== "object") made = Object.create(Class.prototype);
      this.reg(made);
      for (const key of Object.keys(fields)) setKey(made, unescapeKey(key), this.dec(fields[key]));
      return made;
    }
    const out = this.reg({});
    for (const key of Object.keys(fields)) setKey(out, unescapeKey(key), this.dec(fields[key]));
    return out;
  }

  error(w, Class) {
    const fields = w.fields || {};
    let err;
    try {
      err = Reflect.construct(Error, [String(fields.message ?? "")], Class);
    } catch {
      err = new Error(String(fields.message ?? ""));
    }
    this.reg(err);
    for (const key of Object.keys(fields)) {
      if (key === "message") continue;
      if (key === "name") {
        if (fields.name !== err.name) Object.defineProperty(err, "name", { value: fields.name, enumerable: false, writable: true, configurable: true });
        continue;
      }
      setKey(err, unescapeKey(key), this.dec(fields[key]));
    }
    return err;
  }
}

/**
 * Rebuilds a JavaScript value from its wire encoding. `classes(name)` may return the class a
 * `object` tag names (so methods work again); without it, class instances come back as plain objects.
 */
function decode(wire, classes) {
  return new Decoder(classes).dec(wire);
}

/** Decodes several values that were written together by encodeAll (they share references). */
function decodeAll(wires, classes) {
  const d = new Decoder(classes);
  return wires.map((w) => d.dec(w));
}

module.exports = { read, TAG, Decoder, WireLimit, WireError, encode, encodeAll, decode, decodeAll, hasOpaque, firstOpaque, isClass, classTraits, DEFAULT_LIMITS };
