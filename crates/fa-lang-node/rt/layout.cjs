// fast-anything: gives the lines back to a module that a loader compiled onto one line.
//
// tsx and other esbuild loaders print a whole TypeScript module without line breaks. V8 counts its
// samples by line, so every sample of such a module lands on line 1. For the profiled run only, a line
// break is put before each piece of code that comes from another line of the source, and the source map in
// the text is moved with it, so stack traces and other readers of the map still point at the same places.
//
// A break goes only where the language gives it no meaning: between two tokens, right after punctuation.
// It is never put after a word such as `return`, where it would end the statement.
"use strict";

const path = require("node:path");
const { fileURLToPath } = require("node:url");

const DIGITS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const VALUE = new Int8Array(128).fill(-1);
for (let i = 0; i < 64; i++) VALUE[DIGITS.charCodeAt(i)] = i;
const BREAK_AFTER = new Set(";{},([=?:&|!+-*<>");
const MAP_COMMENT = /\/\/[#@] sourceMappingURL=data:application\/json[^,]*;base64,([A-Za-z0-9+/=]+)\s*$/;
/** A bigger module keeps its one line: reading its map would cost more than the lines are worth. */
const LARGEST = 4 * 1024 * 1024;

// esbuild often maps the name in `rows.filter(...)` separately from the dot. Without a
// break there, V8 charges the call to the line that produced rows. Keep numeric tokens
// (.5, 1.e3), spread and optional chaining operators intact.
function breakAt(code, at) {
  const prev = code[at - 1];
  if (prev === ".") return /[A-Za-z_$#]/.test(code[at]) && !/[0-9.]/.test(code[at - 2]);
  return BREAK_AFTER.has(prev) && !(prev === "?" && code[at] === ".");
}

/** The segments of a `mappings` text, by generated line: [column, source, line, column, name], all absolute. */
function decode(mappings) {
  const lines = [];
  let line = [];
  let [column, source, from, fromColumn, name] = [0, 0, 0, 0, 0];
  const fields = [];
  let value = 0;
  let shift = 0;
  const end = () => {
    if (!fields.length) return;
    column += fields[0];
    if (fields.length >= 4) {
      source += fields[1];
      from += fields[2];
      fromColumn += fields[3];
      if (fields.length >= 5) name += fields[4];
      line.push(fields.length >= 5 ? [column, source, from, fromColumn, name] : [column, source, from, fromColumn]);
    } else line.push([column]);
    fields.length = 0;
  };
  for (let i = 0; i < mappings.length; i++) {
    const c = mappings.charCodeAt(i);
    if (c === 44) end();
    else if (c === 59) {
      end();
      lines.push(line);
      line = [];
      column = 0;
    } else {
      const digit = c < 128 ? VALUE[c] : -1;
      if (digit < 0 || shift > 30) throw new Error("not a mapping");
      value |= (digit & 31) << shift;
      if (digit & 32) shift += 5;
      else {
        fields.push(value & 1 ? -(value >>> 1) : value >>> 1);
        value = 0;
        shift = 0;
      }
    }
  }
  end();
  lines.push(line);
  return lines;
}

function number(value) {
  let rest = value < 0 ? (-value << 1) | 1 : value << 1;
  let out = "";
  do {
    const digit = rest & 31;
    rest >>>= 5;
    out += DIGITS[rest ? digit | 32 : digit];
  } while (rest);
  return out;
}

function encode(lines) {
  const last = [0, 0, 0, 0, 0];
  return lines
    .map((line) => {
      last[0] = 0;
      return line
        .map((segment) =>
          segment
            .map((value, i) => {
              const text = number(value - last[i]);
              last[i] = value;
              return text;
            })
            .join(""),
        )
        .join(",");
    })
    .join(";");
}

/** Whether the only source of the map is the file itself. */
function ownMap(map, file, fold) {
  if (map.version !== 3 || map.sections || typeof map.mappings !== "string") return false;
  if (!Array.isArray(map.sources) || map.sources.length !== 1 || typeof map.sources[0] !== "string") return false;
  const named = `${map.sourceRoot || ""}${map.sources[0]}`;
  const source = named.startsWith("file:") ? fileURLToPath(named) : path.resolve(path.dirname(file), named);
  return fold(path.normalize(source)) === fold(path.normalize(file));
}

/**
 * The module with its lines back, or null when it has no map of its own or already has its lines.
 * `lead` is code to run first; it gets a line of its own. Returns { text, code, lines, find }: the new text,
 * the same without comments and string contents, the source line of each line (0: none), and the source line
 * of a place in the new text (all counted from 1, columns from 0).
 */
function relayout(file, text, lead, { codeOnly, fold }) {
  if (text.length > LARGEST || text.startsWith("#!")) return null;
  const comment = MAP_COMMENT.exec(text);
  if (!comment) return null;
  const map = JSON.parse(Buffer.from(comment[1], "base64").toString("utf8"));
  if (!ownMap(map, file, fold)) return null;
  const mapped = decode(map.mappings);
  const body = text.slice(0, comment.index);
  // Lines that already come from one line each: nothing to do.
  if (!mapped.some((line) => line.some((segment) => segment.length > 1 && segment[2] !== line.find((s) => s.length > 1)[2]))) return null;
  const code = codeOnly(body);
  // An unbraced condition can end just before its body, e.g. if(x)return y.
  // Require the original map to confirm a new statement. A ')' followed by
  // a word can also appear inside a regular expression or nested template.
  let original;
  const startsStatement = (at, segment) => {
    if (code[at - 1] !== ")" || typeof map.sourcesContent?.[0] !== "string") return false;
    const word = /^(?:return|throw|if|for|while|break|continue)\b/.exec(code.slice(at, at + 9))?.[0];
    if (!word) return false;
    original ??= map.sourcesContent[0].split(/\r\n?|\n/);
    const row = original[segment[2]];
    const column = segment[3];
    return row !== undefined && row.startsWith(word, column) && !row.slice(0, column).trim();
  };
  const segments = [];
  const lines = [];
  const out = [];
  if (lead) {
    out.push(lead);
    segments.push([]);
    lines.push(0);
  }
  let start = 0;
  for (let row = 0; start <= body.length; row++) {
    const nl = body.indexOf("\n", start);
    const end = nl < 0 ? body.length : nl;
    let from = start;
    let here = [];
    let line = 0;
    let mixedAt = -1;
    const close = (to) => {
      out.push(body.slice(from, to));
      segments.push(here);
      // V8 position ticks have no column. If a break would change the program
      // (e.g. after return), preserve the column map but withhold the line.
      // A trailing closing brace from the next line has no call of its own.
      lines.push(mixedAt < 0 || /^[}\s]*$/.test(body.slice(mixedAt, to)) ? line : 0);
      from = to;
      here = [];
      line = 0;
      mixedAt = -1;
    };
    for (const segment of mapped[row] || []) {
      const at = start + segment[0];
      if (at < from || at > end) throw new Error("the map does not fit the text");
      if (segment.length > 1) {
        const source = segment[2] + 1;
        if (line && source !== line && at > from && code[at] === body[at] && code[at - 1] === body[at - 1] &&
            (breakAt(code, at) || startsStatement(at, segment))) close(at);
        if (!line) line = source;
        else if (line !== source && mixedAt < 0) mixedAt = at;
      }
      here.push([at - from, ...segment.slice(1)]);
    }
    close(end);
    if (nl < 0) break;
    start = nl + 1;
  }
  const joined = out.join("\n");
  const moved = Buffer.from(JSON.stringify({ ...map, mappings: encode(segments) })).toString("base64");
  const find = (row, column) => {
    let line = 0;
    for (const segment of segments[row - 1] || []) {
      if (segment[0] > column) break;
      line = segment.length > 1 ? segment[2] + 1 : 0;
    }
    return line;
  };
  return {
    text: `${joined}//# sourceMappingURL=data:application/json;base64,${moved}\n`,
    get code() {
      return codeOnly(joined);
    },
    lines,
    find,
  };
}

module.exports = { relayout, decode, encode };
