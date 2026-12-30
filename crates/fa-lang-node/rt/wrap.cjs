// fast-anything: source helpers shared by the probe and the harness (no dependencies).
//  - project paths and globs (what counts as project code),
//  - a code blanker (comments, strings and regexes emptied, same length and lines),
//  - class method names by line (so a profile can say Cart.total, not total),
//  - the source rewriter: adds code that reaches the target functions of a module, for both
//    CommonJS (Module.prototype._compile) and ES modules (module.registerHooks, or a small loader on
//    Node versions that do not have it). Function declarations are bound at the very top of the module,
//    classes and const/let/var right after their own statement, so calls made while the module is still
//    running are seen. TypeScript sources get plain JavaScript added, so Node's own type stripping still
//    works.
"use strict";

const path = require("node:path");
const fs = require("node:fs");
const { fileURLToPath, pathToFileURL } = require("node:url");
const nodeModule = require("node:module");

const readFileSync = fs.readFileSync;
const realpathSync = fs.realpathSync;

// ------------------------------------------------------------------ code blanker (from the 1.x scanner)

const REGEX_KEYWORDS = new Set([
  "return",
  "case",
  "throw",
  "in",
  "typeof",
  "void",
  "delete",
  "new",
  "yield",
  "await",
  "else",
  "do",
]);

const EXPR_BRACE_KEYWORDS = new Set([
  "return",
  "throw",
  "yield",
  "await",
  "typeof",
  "void",
  "delete",
  "in",
  "new",
  "default",
]);

const ID_START = /[\p{ID_Start}$_]/u;
const ID_CONT = /[\p{ID_Continue}$_\u200c\u200d]/u;

function identStartStep(src, i) {
  const code = src.charCodeAt(i);
  if ((code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95 || code === 36) return 1;
  if (code < 128) return 0;
  const cp = src.codePointAt(i);
  return ID_START.test(String.fromCodePoint(cp)) ? (cp > 0xffff ? 2 : 1) : 0;
}

function identContStep(src, i) {
  const code = src.charCodeAt(i);
  if (
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    (code >= 48 && code <= 57) ||
    code === 95 ||
    code === 36
  )
    return 1;
  if (code < 128) return 0;
  const cp = src.codePointAt(i);
  return ID_CONT.test(String.fromCodePoint(cp)) ? (cp > 0xffff ? 2 : 1) : 0;
}

function isJsxCloseTag(src, slashIdx) {
  let k = slashIdx + 1;
  while (k < src.length && (src[k] === " " || src[k] === "\t")) k++;
  if (src[k] === ">") return true;
  const first = k < src.length ? identStartStep(src, k) : 0;
  if (!first) return false;
  k += first;
  while (k < src.length) {
    const ch = src[k];
    if (ch === "." || ch === ":" || ch === "-") {
      k++;
      continue;
    }
    const step = identContStep(src, k);
    if (!step) break;
    k += step;
  }
  while (k < src.length && (src[k] === " " || src[k] === "\t")) k++;
  return src[k] === ">";
}

/** The source with string/regex contents and comments blanked out (same length, same lines). */
function codeOnly(src, { jsx = false } = {}) {
  // Copy untouched spans in one go. Search for newlines only inside the span being
  // blanked: looking for a CR past every block comment rescans the rest of an LF file.
  const out = [];
  let kept = 0;
  let sawNewline = true;
  const blank = (a, b, blockComment = false) => {
    const end = Math.min(b, src.length);
    if (a === end) return;
    out.push(src.slice(kept, a));
    for (let k = a; k < end; k++) {
      if (src[k] === "\n") {
        out.push(" ".repeat(k - a), "\n");
        a = k + 1;
        if (blockComment) sawNewline = true;
      } else if (blockComment && src[k] === "\r") sawNewline = true;
    }
    out.push(" ".repeat(end - a));
    kept = end;
  };
  let i = 0;
  let regexAllowed = true;
  let blockBraceNext = true;
  let afterDot = false;
  let afterLt = false;
  let noRegexBefore = -1;
  const braceStack = [];
  while (i < src.length) {
    const c = src[i];
    if (c === "/" && src[i + 1] === "/") {
      const end = src.indexOf("\n", i);
      blank(i, end < 0 ? src.length : end);
      i = end < 0 ? src.length : end;
    } else if (c === "/" && src[i + 1] === "*") {
      const end = src.indexOf("*/", i + 2);
      const stop = end < 0 ? src.length : end + 2;
      blank(i, stop, true);
      i = stop;
    } else if (c === '"' || c === "'" || c === "`") {
      let j = i + 1;
      while (j < src.length && src[j] !== c) j += src[j] === "\\" ? 2 : 1;
      blank(i + 1, j);
      i = j + 1;
      regexAllowed = false;
      blockBraceNext = false;
      afterDot = false;
      afterLt = false;
      sawNewline = false;
    } else if (
      c === "/" &&
      regexAllowed &&
      i >= noRegexBefore &&
      !(jsx && (src[i + 1] === ">" || (afterLt && isJsxCloseTag(src, i))))
    ) {
      let j = i + 1;
      let inClass = false;
      let closed = false;
      while (j < src.length) {
        const ch = src[j];
        if (ch === "\n" || ch === "\r") break;
        if (ch === "\\") {
          if (j + 1 >= src.length || src[j + 1] === "\n" || src[j + 1] === "\r") break;
          j += 2;
          continue;
        }
        if (ch === "[") inClass = true;
        else if (ch === "]") inClass = false;
        else if (ch === "/" && !inClass) {
          closed = true;
          break;
        }
        j++;
      }
      if (closed) {
        blank(i + 1, j);
        j++;
        while (j < src.length && /[A-Za-z]/.test(src[j])) j++;
        i = j;
        regexAllowed = false;
        blockBraceNext = false;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
      } else {
        // Unterminated on this line: fall back to treating `/` as division and don't rescan the same tail.
        noRegexBefore = j;
        i++;
        regexAllowed = true;
        blockBraceNext = false;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
      }
    } else if (c === " " || c === "\t" || c === "\r" || c === "\n") {
      if (c === "\n" || c === "\r") sawNewline = true;
      i++;
    } else {
      const startStep = identStartStep(src, i);
      if (startStep) {
        let j = i + startStep;
        while (j < src.length) {
          const step = identContStep(src, j);
          if (!step) break;
          j += step;
        }
        const word = src.slice(i, j);
        regexAllowed = !afterDot && REGEX_KEYWORDS.has(word);
        blockBraceNext = afterDot || !EXPR_BRACE_KEYWORDS.has(word);
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i = j;
      } else if (c >= "0" && c <= "9") {
        let j = i + 1;
        while (j < src.length && /[\w.]/.test(src[j])) j++;
        regexAllowed = false;
        blockBraceNext = false;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i = j;
      } else if ((c === "+" && src[i + 1] === "+") || (c === "-" && src[i + 1] === "-")) {
        regexAllowed = false;
        blockBraceNext = false;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i += 2;
      } else if (c === "=" && src[i + 1] === ">") {
        regexAllowed = true;
        blockBraceNext = true;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i += 2;
      } else if (c === "{") {
        braceStack.push(blockBraceNext);
        regexAllowed = true;
        blockBraceNext = true;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i++;
      } else if (c === "}") {
        const isBlock = braceStack.length > 0 ? braceStack.pop() : true;
        regexAllowed = isBlock;
        blockBraceNext = isBlock;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i++;
      } else if (c === "!") {
        // TypeScript postfix non-null assertion (`expr!`) keeps `/` as division; prefix `!` and `!=` allow regex.
        regexAllowed = src[i + 1] === "=" || regexAllowed || sawNewline;
        blockBraceNext = false;
        afterDot = false;
        afterLt = false;
        sawNewline = false;
        i++;
      } else if (c === ".") {
        regexAllowed = false;
        blockBraceNext = false;
        afterDot = true;
        afterLt = false;
        sawNewline = false;
        i++;
      } else {
        regexAllowed = c !== ")" && c !== "]";
        blockBraceNext = c === ";" || c === ")";
        afterDot = false;
        afterLt = c === "<";
        sawNewline = false;
        i++;
      }
    }
  }
  if (!kept) return src;
  out.push(src.slice(kept));
  return out.join("");
}

function matching(code, open) {
  const close = { "(": ")", "{": "}", "[": "]" }[code[open]];
  let depth = 0;
  for (let i = open; i < code.length; i++) {
    if (code[i] === code[open]) depth++;
    else if (code[i] === close && --depth === 0) return i;
  }
  return -1;
}

// ------------------------------------------------------------------ paths and globs

const CASE_INSENSITIVE = process.platform === "win32" || process.platform === "darwin";
const fold = (p) => (CASE_INSENSITIVE ? p.toLowerCase() : p);
const posix = (p) => p.replace(/\\/g, "/");

/** A glob (`**`, `*`, `?`, `{a,b}`, `[abc]`) as a regular expression over forward-slash paths. */
function globToRegExp(glob) {
  let re = "";
  let braces = 0;
  const g = posix(glob);
  for (let i = 0; i < g.length; i++) {
    const c = g[i];
    if (c === "*") {
      if (g[i + 1] === "*") {
        i++;
        if (g[i + 1] === "/") {
          re += "(?:.*/)?";
          i++;
        } else re += ".*";
      } else re += "[^/]*";
    } else if (c === "?") re += "[^/]";
    else if (c === "{") {
      braces++;
      re += "(?:";
    } else if (c === "}" && braces > 0) {
      braces--;
      re += ")";
    } else if (c === "," && braces > 0) re += "|";
    else if (c === "[") {
      const end = g.indexOf("]", i + 1);
      if (end < 0) re += "\\[";
      else {
        re += "[" + g.slice(i + 1, end).replace(/^!/, "^").replace(/\\/g, "\\\\") + "]";
        i = end;
      }
    } else re += c.replace(/[.+^$()|\\\]]/g, "\\$&");
  }
  return new RegExp("^" + re + "$", CASE_INSENSITIVE ? "i" : "");
}

/** The package a file of node_modules belongs to (`lodash`, `@scope/pkg`), or null. */
function packageOf(file) {
  const parts = posix(file).split("/");
  const at = parts.lastIndexOf("node_modules");
  if (at < 0 || at + 1 >= parts.length) return null;
  const first = parts[at + 1];
  return first.startsWith("@") && at + 2 < parts.length ? `${first}/${parts[at + 2]}` : first;
}

/** Decides what is project code: under the root, not a dependency, not excluded. */
class Project {
  constructor(root, exclude) {
    this.root = path.resolve(root || process.cwd());
    this.roots = [this.root];
    try {
      const real = realpathSync.native ? realpathSync.native(this.root) : realpathSync(this.root);
      if (fold(real) !== fold(this.root)) this.roots.push(real);
    } catch {
      // the root does not exist: nothing is project code
    }
    this.excludes = (exclude || []).map((g) => {
      const clean = posix(g).replace(/^\.\//, "");
      return [globToRegExp(clean), globToRegExp(clean.replace(/\/+$/, "") + "/**"), clean.includes("/") ? null : globToRegExp("**/" + clean)];
    });
    this.cache = new Map();
  }

  /** Forward-slash path of `file` relative to the root, or null when it is outside. */
  rel(file) {
    const f = fold(file);
    for (const r of this.roots) {
      const prefix = fold(r) + path.sep;
      if (f.startsWith(prefix) || f.startsWith(fold(posix(r)) + "/")) return posix(file.slice(r.length + 1));
    }
    return null;
  }

  /** Everything the reports say about a file: shown name, whether it is project code, its package. */
  describe(file) {
    let known = this.cache.get(file);
    if (known) return known;
    known = this.compute(file);
    this.cache.set(file, known);
    return known;
  }

  compute(file) {
    const rel = this.rel(file);
    const pkg = packageOf(file);
    if (rel !== null && pkg === null) {
      const segments = rel.split("/");
      const hidden = segments[0] === ".fast" || segments[0] === ".git";
      const excluded = this.excludes.some((set) => set.some((re) => re && re.test(rel)));
      if (!hidden && !excluded) return { file: rel, project: true, package: null };
      return { file: rel, project: false, package: null };
    }
    return { file: posix(file), project: false, package: pkg };
  }
}

/** A file path from what V8 and Node call a script: a path, a `file:` URL, or something else. */
function scriptPath(name) {
  if (!name) return null;
  if (name.startsWith("file:")) {
    try {
      return fileURLToPath(name);
    } catch {
      return null;
    }
  }
  if (path.isAbsolute(name)) return name;
  return null;
}

// ------------------------------------------------------------------ names of class methods, by line

const classIndexCache = new Map();

const IDENT_RE = "[A-Za-z_$][\\w$]*";

/**
 * For a source file: a Map from `name@line` to `Class.name`, for every method of every class
 * (both the line of the method's name and the line of its opening parenthesis are keys). The name
 * is the one V8 gives the frame, which for a constructor is the name of its class.
 */
function classMethodIndex(file) {
  if (classIndexCache.has(file)) return classIndexCache.get(file);
  let index = new Map();
  try {
    const stat = fs.statSync(file);
    if (stat.size < 4 * 1024 * 1024) index = indexClasses(readFileSync(file, "utf8").replace(/^\uFEFF/, ""), /\.[cm]?[jt]sx$/i.test(file));
  } catch {
    // unreadable file: no class names
  }
  classIndexCache.set(file, index);
  return index;
}

function indexClasses(src, jsx) {
  const code = codeOnly(src, { jsx });
  const out = new Map();
  if (!/\bclass\b/.test(code)) return out;
  const lineStarts = [0];
  for (let i = 0; i < code.length; i++) if (code[i] === "\n") lineStarts.push(i + 1);
  const lineOf = (at) => {
    let lo = 0;
    let hi = lineStarts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (lineStarts[mid] <= at) lo = mid;
      else hi = mid - 1;
    }
    return lo + 1;
  };
  const depth = new Int32Array(code.length + 1);
  let d = 0;
  for (let i = 0; i < code.length; i++) {
    depth[i] = d;
    if (code[i] === "{") d++;
    else if (code[i] === "}") d--;
  }
  const member = new RegExp(
    "(?<=^|[;{}\\n])[ \\t]*(?:(?:public|private|protected|static|async|override|readonly|abstract|declare|accessor|get|set)\\s+)*\\*?\\s*(#?" +
      IDENT_RE +
      ")\\s*(?:<[^()>]*>\\s*)?(\\(|=\\s*(?:async\\s*)?(?:\\(|" +
      IDENT_RE +
      "\\s*=>|function\\b))",
    "g",
  );
  for (const m of code.matchAll(new RegExp("(?<![.\\w$])class\\b\\s*(" + IDENT_RE + ")?", "g"))) {
    let name = m[1];
    const after = m.index + m[0].length;
    if (name === "extends" || name === "implements") name = undefined;
    // the class body: the first `{` outside parentheses after the header
    let paren = 0;
    let open = -1;
    for (let i = name ? after : m.index + 5; i < code.length; i++) {
      const c = code[i];
      if (c === "(") paren++;
      else if (c === ")") paren--;
      else if (c === "{" && paren === 0) {
        open = i;
        break;
      } else if ((c === ";" || c === "=") && paren === 0 && code[i + 1] !== ">") break;
    }
    if (open < 0) continue;
    if (!name) {
      const before = code.slice(Math.max(0, m.index - 120), m.index).match(new RegExp("(" + IDENT_RE + ")\\s*=\\s*$"));
      if (!before) continue;
      name = before[1];
    }
    const close = matching(code, open);
    if (close < 0) continue;
    const bodyDepth = depth[open] + 1;
    const region = code.slice(open + 1, close);
    member.lastIndex = 0;
    for (const mm of region.matchAll(member)) {
      const at = open + 1 + mm.index + (mm[0].length - mm[0].trimStart().length);
      if (depth[at] !== bodyDepth) continue;
      const method = mm[1];
      if (/^(?:if|for|while|switch|catch|function|return|constructor)$/.test(method) && method !== "constructor") continue;
      const nameLine = lineOf(open + 1 + mm.index + mm[0].indexOf(method));
      const full = `${name}.${method}`;
      // V8 calls the frame of a constructor after its class.
      const called = method === "constructor" ? name : method;
      out.set(`${called}@${nameLine}`, full);
      if (mm[2].startsWith("(")) out.set(`${called}@${lineOf(open + 1 + mm.index + mm[0].length - 1)}`, full);
    }
  }
  return out;
}

/** `Class.method` when the function defined at `line` of `file` is a class method, else `name`. */
function qualify(file, name, line) {
  if (!name) return "(anonymous)";
  const bare = name.replace(/^(?:get|set|static|async) /, "");
  const hit = classMethodIndex(file).get(`${bare}@${line}`);
  return hit || name;
}

// ------------------------------------------------------------------ the source rewriter

const BINDING_NAME = new RegExp("^" + IDENT_RE + "$");

/** Top-level `const NAME` declarations (outside any block) turned into `let` so they can be reassigned. */
function constToLet(text, names, jsx) {
  const code = codeOnly(text, { jsx });
  const depth = [];
  let d = 0;
  let edits = [];
  for (let i = 0; i < code.length; i++) {
    if (code[i] === "{") d++;
    else if (code[i] === "}") d--;
    depth[i] = d;
  }
  for (const name of names) {
    const re = new RegExp("(?<=^|[;{}\\n])[ \\t]*(?:export[ \\t]+)?(const)[ \\t]+" + name.replace(/\$/g, "\\$") + "(?![\\w$])", "g");
    for (const m of code.matchAll(re)) {
      const at = m.index + m[0].indexOf("const");
      if (depth[at] === 0) edits.push(at);
    }
  }
  edits = [...new Set(edits)].sort((a, b) => b - a);
  let out = text;
  for (const at of edits) out = out.slice(0, at) + "let  " + out.slice(at + 5); // same width: columns stay
  return out;
}

/** Names of the functions, classes and variables declared at the top level of a module. */
function topLevelNames(text, jsx) {
  const code = codeOnly(text, { jsx });
  const depth = [];
  let d = 0;
  for (let i = 0; i < code.length; i++) {
    if (code[i] === "{") d++;
    else if (code[i] === "}") d--;
    depth[i] = d;
  }
  const names = new Set();
  const re = new RegExp(
    "(?<=^|[;{}\\n])[ \\t]*(?:export[ \\t]+)?(?:default[ \\t]+)?(?:declare[ \\t]+)?(?:abstract[ \\t]+)?(?:(?:async[ \\t]+)?function\\b[ \\t]*\\*?[ \\t]*|class[ \\t]+|(?:const|let|var)[ \\t]+)(" +
      IDENT_RE +
      ")",
    "g",
  );
  for (const m of code.matchAll(re)) if (depth[m.index + m[0].length - 1] === 0) names.add(m[1]);
  return [...names];
}

const q = (s) => JSON.stringify(s);

/** Brace depth of every character of blanked code (depth 0 is the top level of the module). */
function depthMap(code) {
  const depth = new Int32Array(code.length + 1);
  let d = 0;
  for (let i = 0; i < code.length; i++) {
    if (code[i] === "{") d++;
    else if (code[i] === "}") d--;
    depth[i] = d;
  }
  return depth;
}

/**
 * The end of the statement that starts before `from` (offset just past its last code character), or -1 when it
 * cannot be told for sure. `code` is blanked, so comments and string contents are spaces. A newline ends the
 * statement unless the line clearly goes on (an operator before it, or an operator, bracket or `.` after it).
 */
function statementEnd(code, from) {
  const CONTINUES_AFTER = new Set([",", "=", "+", "-", "*", "/", "%", "&", "|", "^", "<", ">", "?", ":", "!", "~", ".", "(", "[", "{"]);
  const CONTINUES_BEFORE = new Set([".", ",", "?", ":", "+", "-", "*", "/", "%", "&", "|", "^", "<", ">", "=", "(", "[", "`"]);
  let depth = 0;
  let lastCode = -1;
  for (let i = from; i < code.length; i++) {
    const c = code[i];
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") {
      if (depth === 0) return -1;
      depth--;
    } else if (c === ";" && depth === 0) return i + 1;
    else if (c === "\n" && depth === 0 && lastCode >= from) {
      let next = i + 1;
      while (next < code.length && /\s/.test(code[next])) next++;
      if (next >= code.length) return lastCode + 1;
      if (CONTINUES_AFTER.has(code[lastCode])) continue;
      const nc = code[next];
      // `function (x)` with its body on the next line goes on; any other `{` or a decorator is not worth guessing
      if (nc === "{" && code[lastCode] === ")" && /\bfunction\b/.test(code.slice(from, i))) continue;
      if (nc === "{" || nc === "@") return -1;
      if (CONTINUES_BEFORE.has(nc)) continue;
      if (/^(?:in|instanceof|as|satisfies)(?![\w$])/.test(code.slice(next, next + 12))) continue;
      return lastCode + 1;
    }
    if (c !== " " && c !== "\t" && c !== "\r" && c !== "\n") lastCode = i;
  }
  return lastCode >= from ? lastCode + 1 : -1;
}

/** The offset just past the `}` of the class body that starts at `at` (the `class` keyword), or -1. */
function classEnd(code, at) {
  let paren = 0;
  for (let i = at + 5; i < code.length; i++) {
    const c = code[i];
    if (c === "(") paren++;
    else if (c === ")") paren--;
    else if (c === "{" && paren === 0) {
      const close = matching(code, i);
      return close < 0 ? -1 : close + 1;
    } else if (c === ";" && paren === 0) return -1;
  }
  return -1;
}

/**
 * Where the top-level declaration of `name` is: { kind: "function" | "class" | "var", end } where `end` is the
 * offset just past the declaration (function: not needed, -1 when it cannot be told), or null when the module
 * has no such declaration.
 */
function findDeclaration(code, depth, name) {
  const re = new RegExp(
    "(?<=^|[;{}\\n])[ \\t]*(?:export[ \\t]+)?(?:default[ \\t]+)?(?:declare[ \\t]+)?(?:abstract[ \\t]+)?(?:((?:async[ \\t]+)?function\\b[ \\t]*\\*?[ \\t]*)|(class)[ \\t]+|(const|let|var)[ \\t]+)" +
      name.replace(/\$/g, "\\$") +
      "(?![\\w$])",
    "g",
  );
  for (const m of code.matchAll(re)) {
    const at = m.index + m[0].length - 1;
    if (depth[at] !== 0) continue;
    if (m[1] !== undefined) return { kind: "function", end: -1 };
    if (m[2] !== undefined) return { kind: "class", end: classEnd(code, m.index + m[0].indexOf("class")) };
    return { kind: "var", end: statementEnd(code, m.index + m[0].length) };
  }
  return null;
}

/** The offset where code may be inserted before everything else: after a shebang and the "use ..." directives. */
function preambleEnd(text) {
  let i = 0;
  if (text.startsWith("#!")) {
    const nl = text.indexOf("\n");
    i = nl < 0 ? text.length : nl + 1; // the code goes on the line after the shebang, which would comment it out
  }
  let end = i;
  const directive = /^[ \t\r\n]*(?:(?:\/\/[^\n]*|\/\*[\s\S]*?\*\/)[ \t\r\n]*)*(["'])use [\w ]+\1[ \t]*;?/;
  for (;;) {
    const m = directive.exec(text.slice(end));
    if (!m) break;
    end += m[0].length;
  }
  return end;
}

const guarded = (id, body) => `try{${body}}catch(__e){try{globalThis.__faBind.miss(${q(id)},__e)}catch{}}`;
const MODULE = 'typeof module==="object"?module:null';

/** Binder code for a plain function or variable target. */
function fnBinder(t, late) {
  const n = t.name;
  return guarded(t.id, `globalThis.__faBind.fn(${q(t.id)},()=>${n},(__v)=>{${n}=__v},${MODULE},${late ? "true" : "false"})`);
}

/** Binder code for `Base.member`: the base is a top-level binding. `quiet`: say nothing when it is not there yet. */
function memberBinder(t, quiet, late) {
  const segs = t.name.split(".");
  return guarded(
    t.id,
    `globalThis.__faBind.member(${q(t.id)},()=>${segs[0]},${q(segs.slice(1))},${MODULE},${quiet ? "true" : "false"},${late ? "true" : "false"})`,
  );
}

/** Binder code for a target that is not a top-level binding: it is looked for on `module.exports`. */
function exportBinder(t) {
  return guarded(t.id, `globalThis.__faBind.expo(${q(t.id)},${MODULE},${q(t.name.split("."))})`);
}

/**
 * Appends or inserts the binders of `targets` in the text of one module. Calls made while the module itself
 * is still running are seen: a function declaration is bound at the very top (declarations are hoisted), a
 * class, `const`, `let` or `var` right after its own statement (nothing can call it earlier). When the end of
 * a statement cannot be told for sure, or the target is not a top-level binding, the binder goes at the end
 * of the module (`late`: calls made while the module was loading are then not seen, and a note says so).
 * Binders hold no newline, so line numbers do not move.
 */
function insertBinders(text, targets, jsx, esm) {
  const singles = targets.filter((t) => !t.name.includes(".")).map((t) => t.name);
  if (singles.length) text = constToLet(text, singles, jsx);
  const code = codeOnly(text, { jsx });
  const depth = depthMap(code);
  const inserts = [];
  let tail = "";
  const at = (offset, snippet) => inserts.push({ offset, snippet });
  for (const t of targets) {
    const segs = t.name.split(".");
    const decl = findDeclaration(code, depth, segs[0]);
    if (!decl) {
      // `exports.f = function () {}`, `module.exports = { f() {} }`: reachable through module.exports, once it is built
      tail += exportBinder(t) + "\n";
      continue;
    }
    const place = decl.kind === "function" ? preambleEnd(text) : decl.end;
    if (segs.length === 1) {
      if (place >= 0) at(place, `;${fnBinder(t, false)};`);
      else tail += fnBinder(t, true) + "\n";
    } else {
      if (place >= 0) at(place, `;${memberBinder(t, true, false)};`);
      tail += memberBinder(t, false, place < 0) + "\n"; // members assigned later (`Base.x = function`) are found here
    }
  }
  inserts.sort((a, b) => b.offset - a.offset);
  for (const { offset, snippet } of inserts) text = text.slice(0, offset) + snippet + text.slice(offset);
  return tail ? text + "\n;" + tail : text;
}

/**
 * Whether `name` names a member of `holder` itself. Every class has a `length` and a `name` of its own, which
 * say nothing about a method `length()` of its objects.
 */
function ownsMember(holder, name) {
  if (holder === undefined || holder === null) return false;
  const own = Object.getOwnPropertyDescriptor(holder, name);
  if (!own) return false;
  if (typeof holder !== "function" || typeof own.value === "function" || typeof own.get === "function") return true;
  return !(holder.prototype && Object.prototype.hasOwnProperty.call(holder.prototype, name));
}

/** Why a target cannot be reached by rewriting, or null. */
function unusableReason(name) {
  if (/<locals>|<anonymous>|\(anonymous\)/.test(name)) return "a function inside another function cannot be reached from outside";
  const segs = name.split(".");
  if (!segs.every((s) => BINDING_NAME.test(s) || /^#/.test(s))) return `the name ${name} is not a plain dotted name`;
  if (segs.some((s) => s.startsWith("#"))) return "private members cannot be reached from outside";
  return null;
}

/**
 * Builds the rewriter. `cfg`: { root, exclude, mode: "wrap" | "expose" | "none", targets: [{id, file, name}],
 * timing: boolean }. `wrap` appends binders for the targets of their files; `expose` appends a registry of every
 * top-level name of every project file; `timing` brackets ES modules with enter/exit calls for load timing;
 * `layout(file, text, lead)` may answer with the text of a project module laid out again (see layout.cjs).
 */
function makeRewriter(cfg) {
  const project = new Project(cfg.root, cfg.exclude);
  const byFile = new Map();
  const add = (t) => {
    const abs = path.resolve(project.root, t.file);
    const keys = new Set([fold(abs)]);
    try {
      keys.add(fold(realpathSync.native ? realpathSync.native(abs) : realpathSync(abs)));
    } catch {
      // the file may not exist yet
    }
    for (const k of keys) {
      if (!byFile.has(k)) byFile.set(k, []);
      byFile.get(k).push(t);
    }
  };
  for (const t of cfg.targets || []) if (!unusableReason(t.name)) add(t);

  return {
    project,
    mode: cfg.mode,
    add,
    /** Targets that are in the plan for this file. */
    targetsOf(file) {
      return byFile.get(fold(path.normalize(file))) || [];
    },
    /** The text of a project module laid out again, with `lead` in front, or null. */
    layout(file, source, lead) {
      if (!cfg.layout || source == null || !project.describe(file).project) return null;
      return cfg.layout(path.normalize(file), typeof source === "string" ? source : Buffer.from(source).toString("utf8"), lead);
    },
    /** The new text of a module, or null when it stays as it is. */
    transform(file, source, esm) {
      if (typeof file !== "string") return null;
      const wantsTiming = esm && cfg.timing && !file.includes(`${path.sep}.fast${path.sep}`);
      file = path.normalize(file);
      const targets = cfg.mode === "wrap" ? byFile.get(fold(file)) : null;
      const exposes = cfg.mode === "expose" && project.describe(file).project;
      const enter = wantsTiming ? `try{globalThis.__faImp.enter(${q(file)})}catch{}` : "";
      const exit = wantsTiming ? `\n;try{globalThis.__faImp.exit(${q(file)})}catch{}\n` : "";
      const laid = this.layout(file, source, enter && enter + ";");
      if (laid !== null) return laid + exit;
      if (!wantsTiming && !(targets && targets.length) && !exposes) return null;
      let text = typeof source === "string" ? source : Buffer.from(source).toString("utf8");
      const jsx = /\.[cm]?[jt]sx$/i.test(file);
      // tsx compiles some CommonJS sources into an immediately invoked arrow.
      // Instrument its lexical body. The exported getters can be read-only and
      // replacing an export would still miss calls between local functions.
      let prefix = "", suffix = "";
      if (!esm && /\.[cm]?tsx?$/i.test(file) && text.startsWith("__filename=")) {
        const start = text.indexOf(";(()=>{");
        const end = text.lastIndexOf("\n})()");
        if (start > 0 && end > start && /^\n\}\)\(\);?\s*(?:\/\/[#@] sourceMappingURL=[^\r\n]*\s*)?$/.test(text.slice(end))) {
          try {
            const declared = JSON.parse(text.slice("__filename=".length, start));
            if (typeof declared === "string" && fold(path.normalize(declared)) === fold(file)) {
              prefix = text.slice(0, start + ";(()=>{".length);
              suffix = text.slice(end);
              text = text.slice(prefix.length, end);
            }
          } catch { /* ordinary user code stays in the outer scope */ }
        }
      }
      if (targets && targets.length) text = insertBinders(text, targets, jsx, esm);
      if (exposes) {
        const names = topLevelNames(text, jsx);
        if (names.length) {
          const entries = names.map((n) => `${q(n)}:()=>${n}`).join(",");
          text += `\n;try{globalThis.__faBind.expose(${q(file)},{${entries}})}catch{}\n`;
        }
      }
      if (wantsTiming) {
        const bang = text.startsWith("#!") ? text.indexOf("\n") + 1 || text.length : 0;
        text = text.slice(0, bang) + enter + ";" + text.slice(bang) + exit;
      }
      return prefix + text + suffix;
    },
  };
}

const ESM_FORMATS = new Set(["module", "module-typescript"]);

/**
 * Hooks the rewriter into Node: Module.prototype._compile for CommonJS (and TypeScript compiled as
 * CommonJS), module.registerHooks for ES modules, or a loader on older versions. Returns how ES
 * modules are covered: "registerHooks", "register" or null.
 */
function installRewriter(rewriter, cfg, extra) {
  const Module = nodeModule.Module || nodeModule;
  const original = Module.prototype._compile;
  Module.prototype._compile = function compileWithFastAnything(content, filename, ...rest) {
    try {
      const out = rewriter.transform(filename, content, false);
      if (out !== null) content = out;
    } catch {
      // never break the program because of the probe
    }
    return original.call(this, content, filename, ...rest); /*fa:real*/
  };
  const forced = process.env.FAST_ANYTHING_NODE_LOADER;
  if (typeof nodeModule.registerHooks === "function" && forced !== "register") {
    const rewritten = (url, result) => {
      try {
        if (ESM_FORMATS.has(result.format) && result.source != null && url.startsWith("file:")) {
          const out = rewriter.transform(fileURLToPath(url), result.source, true);
          if (out !== null) return { ...result, source: out };
        }
      } catch {
        // keep the original source
      }
      return result;
    };
    // our hook saw the source before the program's loader compiled it: only the lines are left to do
    const laidOut = (url, result) => {
      try {
        const text = ESM_FORMATS.has(result.format) && url.startsWith("file:") ? rewriter.layout(fileURLToPath(url), result.source, "") : null;
        return text === null ? result : { ...result, source: text };
      } catch {
        return result;
      }
    };
    const reached = new Set();
    const register = nodeModule.registerHooks.bind(nodeModule);
    register({
      resolve(specifier, context, nextResolve) {
        const result = nextResolve(specifier, context);
        try {
          if (extra && extra.onResolve) extra.onResolve(specifier, context.parentURL, result.url);
        } catch {
          // observers must not break resolution
        }
        return result;
      },
      load(url, context, nextLoad) {
        reached.add(url);
        if (extra && extra.loading) extra.loading(1);
        let result;
        try {
          result = nextLoad(url, context);
        } finally {
          if (extra && extra.loading) extra.loading(-1);
        }
        try {
          if (extra && extra.onLoaded && !url.startsWith("file:")) extra.onLoaded(url);
        } catch {
          // observers must not break loading
        }
        return rewritten(url, result);
      },
    });
    // A loader of the program's own runs before ours and may answer without asking the next one.
    // What it produced is then rewritten on the way out, by a hook kept in front of it.
    let outer;
    nodeModule.registerHooks = function registerHooksWithFastAnything(theirs) {
      const handle = register(theirs);
      if (outer) outer.deregister();
      outer = register({
        load(url, context, nextLoad) {
          reached.delete(url);
          const result = nextLoad(url, context);
          return reached.has(url) ? laidOut(url, result) : rewritten(url, result);
        },
      });
      return handle;
    };
    if (nodeModule.syncBuiltinESMExports) nodeModule.syncBuiltinESMExports();
    return "registerHooks";
  }
  if (typeof nodeModule.register === "function") {
    try {
      nodeModule.register(pathToFileURL(path.join(__dirname, "loader.mjs")).href, {
        data: { root: rewriter.project.root, exclude: cfg.exclude || [], mode: cfg.mode, targets: cfg.targets || [], timing: !!cfg.timing },
      });
      return "register";
    } catch {
      return null;
    }
  }
  return null;
}

// A small allow-list of conventional build booleans. Never copy a project's
// entire global object or invoke accessors to populate a replay.
const buildFlags = Object.freeze(["__DEV__", "__PROD__", "__TEST__", "__DEBUG__", "__SSR__", "__CLIENT__", "__SERVER__", "__BROWSER__"]);

module.exports = {
  buildFlags,
  Project,
  codeOnly,
  matching,
  globToRegExp,
  packageOf,
  scriptPath,
  classMethodIndex,
  qualify,
  makeRewriter,
  installRewriter,
  ownsMember,
  unusableReason,
  topLevelNames,
  fold,
  posix,
};
