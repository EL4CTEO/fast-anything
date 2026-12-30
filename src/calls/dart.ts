import type { Adapter, Binding, ProbeMode, Shape } from './types.js';

// A deliberately small reading of Dart: synchronous, non-generic functions and
// methods over int, double, bool, String, lists of int or String, and the file's
// own plain classes. Anything doubtful is left alone.

type Parameter = { name: string; type: string; named: boolean };
type Found = Binding & {
  params: Parameter[];
  result: string;
  owner?: string;
  method: string;
  nameAt: number;
  paren: number;
  end: number;
  after: number;
  classes: Plain[];
};
/** A class that can be written as JSON and built again through its own constructor. */
type Plain = { name: string; fields: Parameter[] };

/** Accepted parameter types, with their shape and their replay reader. */
const TYPES: Record<string, [Shape, string]> = {
  int: ['int', '__faInt'],
  double: ['float', '__faDouble'],
  bool: ['bool', '__faBool'],
  String: ['string', '__faString'],
  'List<int>': ['ints', '__faInts'],
  'List<String>': ['strings', '__faStrings'],
};
const IDENT = String.raw`[A-Za-z_$][\w$]*`;
const SCALARS = String.raw`int|double|bool|String|List\s*<\s*(?:int|String)\s*>`;
/** The types a value may have, given the plain classes known so far. */
function typePattern(classes: Plain[]): string {
  const own = classes.map((c) => c.name).join('|');
  return own ? String.raw`(?:${SCALARS}|List\s*<\s*(?:${own})\s*>|(?:${own})(?![\w$]))` : `(?:${SCALARS})`;
}
const ANNOTATION = /@[A-Za-z_$][\w$.]*(?:\s*\((?:[^()]|\([^()]*\))*\))?$/;
const BODY = /\s*(\{|=>)/y;
const QUOTE = /(r?)('''|"""|'|")/y;
const RESERVED = new Set(['main', 'Function', 'operator', 'get', 'set']);

// Part files cannot import, and web or isolate libraries do not suit the probe.
const PART_OF = /(?<![\w$.])part\s+of(?![\w$])/;
const UNSUITABLE =
  /(?<![\w$.])(?:import|export)\s+['"](?:dart:(?:html|isolate|js\w*|web_\w+|indexed_db|svg)|package:(?:web|js)\/)/;
const VERSION_OVERRIDE = /^\s*\/\/\s*@dart\s*=/m;
const SHADOWED = /(?<![\w$.])(?:class|mixin|enum|type)\s+(?:int|double|bool|String|List|Object)(?![\w$])/;
const DEFERRED =
  /(?<![\w$.])(?:Completer|Future|Isolate|Stream|Timer|scheduleMicrotask|unawaited)(?![\w$])/;
const LIBRARY = /^\s*(?:@[\w$.]+(?:\s*\([^()]*\))?\s*)*library(?![\w$])[^;]*;/;

/** End of the comment at `at`, -1 when unterminated, undefined when there is none. */
function comment(text: string, at: number): number | undefined {
  if (text.startsWith('//', at) || (at === 0 && text.startsWith('#!'))) {
    const end = text.indexOf('\n', at);
    return end < 0 ? text.length : end;
  }
  if (!text.startsWith('/*', at)) return;
  let depth = 0;
  for (let i = at; i < text.length; i++) {
    if (text.startsWith('/*', i)) {
      depth++;
      i++;
    } else if (text.startsWith('*/', i)) {
      i++;
      if (!--depth) return i + 1;
    }
  }
  return -1;
}

/** Same convention, for plain, multiline and raw string literals. */
function literal(text: string, at: number): number | undefined {
  QUOTE.lastIndex = at;
  const match = QUOTE.exec(text);
  if (!match || (match[1] && /[\w$]/.test(text[at - 1] ?? ''))) return;
  const raw = match[1] === 'r';
  const quote = match[2]!;
  for (let i = at + match[0].length; i < text.length;) {
    if (text.startsWith(quote, i)) return i + quote.length;
    if (!raw && text[i] === '\\') i += 2;
    else if (!raw && text.startsWith('${', i)) {
      i = interpolation(text, i + 1);
      if (i < 0) return -1;
    } else if (quote.length === 1 && text[i] === '\n') return -1;
    else i++;
  }
  return -1;
}

function interpolation(text: string, at: number): number {
  let depth = 0;
  for (let i = at; i < text.length;) {
    const end = comment(text, i) ?? literal(text, i);
    if (end !== undefined) {
      if (end < 0) return -1;
      i = end;
      continue;
    }
    if (text[i] === '{') depth++;
    else if (text[i] === '}' && !--depth) return i + 1;
    i++;
  }
  return -1;
}

/** Blank comments (both views) and literals (`code` only), keeping every offset. */
function mask(text: string): { code: string; plain: string } | undefined {
  const code = text.split('');
  const plain = text.split('');
  const blank = (view: string[], from: number, to: number) => {
    for (let i = from; i < to; i++) if (view[i] !== '\n' && view[i] !== '\r') view[i] = ' ';
  };
  for (let i = 0; i < text.length;) {
    const noted = comment(text, i);
    const end = noted ?? literal(text, i);
    if (end === undefined) {
      i++;
      continue;
    }
    if (end < 0) return;
    blank(code, i, end);
    if (noted !== undefined) blank(plain, i, end);
    i = end;
  }
  return { code: code.join(''), plain: plain.join('') };
}

/** Index of the bracket closing the one at `from`, or of the `;` ending an expression. */
function closing(code: string, from: number, semicolon = false): number {
  let depth = 0;
  for (let i = from; i < code.length; i++) {
    const c = code[i]!;
    if ('([{'.includes(c)) depth++;
    else if (')]}'.includes(c)) {
      if (!--depth && !semicolon) return i;
    } else if (semicolon && c === ';' && !depth) return i;
  }
  return -1;
}

function commaList(list: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let last = 0;
  for (let i = 0; i < list.length; i++) {
    if ('([{'.includes(list[i]!)) depth++;
    else if (')]}'.includes(list[i]!)) depth--;
    else if (list[i] === ',' && !depth) {
      parts.push(list.slice(last, i));
      last = i + 1;
    }
  }
  parts.push(list.slice(last));
  // Covers both `()` and a trailing comma.
  if (!parts.at(-1)!.trim()) parts.pop();
  return parts;
}

/** A declaration starts the file or follows `;`, `}` or its own annotations. */
function startsDeclaration(code: string, at: number): boolean {
  let head = code.slice(0, at).trimEnd();
  let match: RegExpExecArray | null;
  while ((match = ANNOTATION.exec(head.slice(-500))))
    head = head.slice(0, head.length - match[0].length).trimEnd();
  return !head || head.endsWith(';') || head.endsWith('}') || head.endsWith('{');
}

function parameters(list: string, type: string): Parameter[] | undefined {
  const pattern = new RegExp(
    String.raw`^\s*(?:required\s+)?(?:final\s+)?(${type})\s+(${IDENT})\s*(?:=[^]*)?$`,
  );
  const params: Parameter[] = [];
  for (const part of commaList(list)) {
    const group = /^\s*([[{])([^]*)[\]}]\s*$/.exec(part);
    for (const item of group ? commaList(group[2]!) : [part]) {
      const match = pattern.exec(item);
      if (!match || /^_+$/.test(match[2]!)) return;
      params.push({ name: match[2]!, type: match[1]!.replace(/\s+/g, ''), named: group?.[1] === '{' });
    }
  }
  return params;
}

/** The members of a class body: each ends at its own `;` or closing brace. */
function members(code: string, from: number, to: number): string[] {
  const found: string[] = [];
  let depth = 0;
  let last = from;
  let assigned = false;
  for (let i = from; i < to; i++) {
    const c = code[i]!;
    if ('([{'.includes(c)) depth++;
    else if (')]}'.includes(c)) depth--;
    else if (c === '=' && !depth) assigned = true;
    if (!depth && (c === ';' || (c === '}' && !assigned))) {
      found.push(code.slice(last, i + 1).trim());
      last = i + 1;
      assigned = false;
    }
  }
  return found;
}

/** The class as data: its fields, in the order and form its constructor takes them. */
function plain(name: string, body: string[], classes: Plain[]): Plain | undefined {
  const type = typePattern(classes);
  const field = new RegExp(String.raw`^(?:final\s+)?(${type})\s+(${IDENT}(?:\s*,\s*${IDENT})*)\s*;$`);
  const fields = new Map<string, string>();
  let constructor: string | undefined;
  for (const member of body) {
    const text = member.replace(/^(?:@[\w$.]+(?:\([^()]*\))?\s*)+/, '');
    const made = new RegExp(String.raw`^(?:const\s+)?${name}\s*\(([^]*)\)\s*;$`).exec(text);
    if (made) constructor = made[1];
    else if (/^static\s+const\s/.test(text)) continue;
    else if (/^static\s/.test(text) && !/^[^(]*\(/.test(text)) return;
    else if (/^[^(=;{]*(?:\(|\sget\s)/.test(text)) continue;
    else {
      const match = field.exec(text);
      if (!match) return;
      for (const each of match[2]!.split(',')) fields.set(each.trim(), match[1]!.replace(/\s+/g, ''));
    }
  }
  if (constructor === undefined) return;
  const params: Parameter[] = [];
  for (const part of commaList(constructor)) {
    const group = /^\s*([[{])([^]*)[\]}]\s*$/.exec(part);
    for (const item of group ? commaList(group[2]!) : [part]) {
      const match = /^\s*(?:required\s+)?this\.([A-Za-z$_][\w$]*)\s*(?:=[^]*)?$/.exec(item);
      const held = match && fields.get(match[1]!);
      if (!match || !held) return;
      params.push({ name: match[1]!, type: held, named: group?.[1] === '{' });
    }
  }
  return params.length && params.length === fields.size ? { name, fields: params } : undefined;
}

type Body = { name: string; open: number; close: number; extended: boolean };

/** The file's plain classes, those holding only scalars first. */
function plainClasses(code: string): { classes: Plain[]; bodies: Body[] } {
  const bodies: Body[] = [];
  for (const match of code.matchAll(
    /(?<![\w$.])((?:abstract|sealed|base|final|interface|mixin)\s+)?class\s+([A-Za-z_$][\w$]*)([^{;]*)\{/g,
  )) {
    const open = match.index + match[0].length - 1;
    const close = closing(code, open);
    if (close < 0) continue;
    bodies.push({ name: match[2]!, open, close, extended: !!match[1] || !!match[3]!.trim() });
  }
  const classes: Plain[] = [];
  for (let grew = true; grew;) {
    grew = false;
    for (const body of bodies) {
      if (body.extended || classes.some((c) => c.name === body.name)) continue;
      const found = plain(body.name, members(code, body.open + 1, body.close), classes);
      if (found) {
        classes.push(found);
        grew = true;
      }
    }
  }
  return { classes, bodies };
}

const mutable = (type: string, classes: Plain[]) =>
  type.startsWith('List') || classes.some((c) => c.name === type);

function declaration(
  code: string,
  text: string,
  match: RegExpExecArray,
  classes: Plain[],
  owner?: string,
): Found | undefined {
  const [head, returned, method] = match as unknown as [string, string, string];
  const at = match.index;
  if (RESERVED.has(method) || !startsDeclaration(code, at)) return;
  const paren = at + head.length - 1;
  const end = closing(code, paren);
  if (end < 0) return;
  // Only a plain body may follow: this rejects async, sync* and external.
  BODY.lastIndex = end + 1;
  const body = BODY.exec(code);
  if (!body) return;
  const bodyAt = BODY.lastIndex;
  const start = bodyAt - body[1]!.length;
  const arrow = body[1] === '=>';
  const close = closing(code, arrow ? bodyAt : bodyAt - 1, arrow);
  if (close < 0 || DEFERRED.test(code.slice(start, close))) return;
  const params = parameters(code.slice(paren + 1, end), typePattern(classes));
  const result = returned.replace(/\s+/g, '');
  if (!params || (!owner && !params.length)) return;
  // Without a result or something to mutate there is nothing to compare.
  if (result === 'void' && !owner && !params.some((p) => mutable(p.type, classes))) return;
  const shapes = params.map((p) => shape(p.type));
  return {
    name: owner ? `${owner}.${method}` : method,
    method,
    owner,
    line: code.slice(0, at).split('\n').length,
    parameters: owner ? ['json', ...shapes] : shapes,
    // Formatters add and remove trailing commas; they are not part of the signature.
    signature: text
      .slice(at, start)
      .replace(/\s+/g, '')
      .replace(/,(?=[)\]}])/g, ''),
    params,
    result,
    nameAt: at + head.lastIndexOf(method),
    paren,
    end,
    after: close + 1,
    classes,
  };
}

const shape = (type: string): Shape => TYPES[type]?.[0] ?? 'json';

function scan(text: string, file: string): Found[] {
  if (!file.endsWith('.dart') || text.includes('__fa') || VERSION_OVERRIDE.test(text)) return [];
  const masked = mask(text);
  if (!masked) return [];
  const { code } = masked;
  if (PART_OF.test(code) || SHADOWED.test(code) || UNSUITABLE.test(masked.plain)) return [];
  const { classes, bodies } = plainClasses(code);
  const head = new RegExp(
    String.raw`(?<![\w$.])(void|${typePattern(classes)}(?:\s*\?)?)\s+(${IDENT})\s*\(`,
    'g',
  );
  let depth = 0;
  let last = 0;
  const advance = (to: number) => {
    for (; last < to; last++) {
      if ('([{'.includes(code[last]!)) depth++;
      else if (')]}'.includes(code[last]!)) depth--;
    }
    return depth;
  };
  const names: string[] = [];
  const found: Found[] = [];
  for (const match of code.matchAll(head)) {
    const level = advance(match.index);
    const inside =
      level === 1 ? bodies.find((b) => b.open < match.index && match.index < b.close) : undefined;
    if (level && !inside) continue;
    // A method needs an object that can be rebuilt as its receiver.
    if (inside && !classes.some((c) => c.name === inside.name)) continue;
    names.push(inside ? `${inside.name}.${match[2]!}` : match[2]!);
    const fn = declaration(code, masked.plain, match, classes, inside?.name);
    if (fn) found.push(fn);
  }
  if (advance(code.length)) return [];
  // Dart has no overloads: a repeated name means this reading cannot be trusted.
  return found.filter((f) => names.indexOf(f.name) === names.lastIndexOf(f.name));
}

const call = (fn: Found, values: string[], receiver?: string) =>
  `${receiver ? `${receiver}.` : ''}__fa_original_${fn.method}(${fn.params
    .map((p, i) => (p.named ? `${p.name}: ` : '') + values[i])
    .join(', ')})`;

/** Run the original with the wrapper's own arguments and leave. */
const leave = (fn: Found) => {
  const own = call(
    fn,
    fn.params.map((p) => p.name),
  );
  return fn.result === 'void' ? `{ ${own}; return; }` : `return ${own};`;
};

function recording(fn: Found): string[] {
  const names = fn.params.map((p) => p.name);
  const given = fn.owner ? ['this', ...names] : names;
  const isVoid = fn.result === 'void';
  return [
    `  if (!__faClaim()) ${leave(fn)}`,
    '  try {',
    `    final __fa_args = <Object>[${given.join(', ')}];`,
    '    final __fa_before = __faBefore(__fa_args);',
    `    if (__fa_before == null) ${leave(fn)}`,
    '    final __fa_watch = __faStart();',
    `    ${isVoid ? '' : 'final __fa_value = '}${call(fn, names)};`,
    `    __faSave(__fa_before, ${isVoid ? 'null' : '__fa_value'}, __fa_args, __fa_watch);`,
    ...(isVoid ? [] : ['    return __fa_value;']),
    '  } finally {',
    '    __faBusy = false;',
    '  }',
  ];
}

function replaying(fn: Found): string[] {
  const first = fn.owner ? 1 : 0;
  const names = fn.params.map((_, i) => `__fa_${i}`);
  const given = fn.owner ? ['__fa_self', ...names] : names;
  const isVoid = fn.result === 'void';
  return [
    `  if (!__faFirst()) ${leave(fn)}`,
    '  try {',
    `    for (final __fa_row in __faCases(${given.length})) {`,
    ...(fn.owner ? [`      final __fa_self = ${read(fn.owner, '__fa_row[0]')};`] : []),
    ...fn.params.map((p, i) => `      final __fa_${i} = ${read(p.type, `__fa_row[${i + first}]`)};`),
    `      ${isVoid ? '' : 'final __fa_value = '}${call(fn, names, fn.owner ? '__fa_self' : undefined)};`,
    `      __faRespond(${isVoid ? 'null' : '__fa_value'}, <Object>[${given.join(', ')}]);`,
    '    }',
    '  } catch (__fa_error) {',
    '    __faFail();',
    '  }',
    '  __fa_io.exit(0);',
  ];
}

/** The expression that turns one decoded JSON value back into `type`. */
function read(type: string, value: string): string {
  if (TYPES[type]) return `${TYPES[type]![1]}(${value})`;
  const item = /^List<(.+)>$/.exec(type)?.[1];
  return item ? `__faList<${item}>(${value}, __faRead_${item})` : `__faRead_${type}(${value})`;
}

/** Writing and reading each plain class: an object of its fields, by name. */
function converters(classes: Plain[], readers: boolean): string {
  return [
    'Object? __faObject(Object? value) {',
    ...classes.flatMap((c) => [
      `  if (value is ${c.name}) {`,
      // A subclass carries data this class does not know about.
      `    if (value.runtimeType != ${c.name}) throw const FormatException();`,
      `    return <String, Object?>{${c.fields.map((f) => `'${f.name.replace(/\$/g, '\\$')}': value.${f.name}`).join(', ')}};`,
      '  }',
    ]),
    '  return null;',
    '}',
    ...(readers ? classes : []).flatMap((c) => [
      '',
      `${c.name} __faRead_${c.name}(Object? value) {`,
      `  if (value is! Map || value.length != ${c.fields.length}) __faFail();`,
      `  return ${c.name}(${c.fields
        .map(
          (f) => (f.named ? `${f.name}: ` : '') + read(f.type, `value['${f.name.replace(/\$/g, '\\$')}']`),
        )
        .join(', ')});`,
      '}',
    ]),
  ].join('\n');
}

// The Dart below uses only `$name` interpolation, which TypeScript leaves alone.
const SHARED = String.raw`const __faSafe = 9007199254740991;

Never __faFail() => __fa_io.exit(70);

String __faPath(String key) => __fa_io.Platform.environment[key] ?? __faFail();

void __faAppend(String line) {
  __fa_io.File(__faPath('FAST_ANYTHING_OUTPUT'))
      .writeAsStringSync('$line\n', mode: __fa_io.FileMode.append, flush: true);
}

// Numbers JSON cannot carry exactly become strings in results and are refused in inputs.
Object? __faPlain(Object? value, bool wide) {
  final own = __faObject(value);
  if (own != null) return __faPlain(own, wide);
  if (value is Map) {
    return {for (final entry in value.entries) entry.key as String: __faPlain(entry.value, wide)};
  }
  if (value is List) {
    if (value.length > 300000) throw const FormatException();
    return [for (final item in value) __faPlain(item, wide)];
  }
  if ((value is int && (value > __faSafe || value < -__faSafe)) ||
      (value is double && !(value.abs() <= __faSafe))) {
    if (!wide) throw const FormatException();
    return '$value';
  }
  return value;
}

String? __faJson(Object? value, bool wide) {
  try {
    return __fa_convert.jsonEncode(__faPlain(value, wide));
  } on FormatException {
    return null;
  }
}`;

// The output file is the record count, so repeated processes share the limits.
const RECORD = String.raw`const __faLimit = 2 * 1024 * 1024;
var __faBusy = false;
var __faAttempts = 0;

bool __faClaim() {
  if (__faBusy || __faAttempts >= 64) return false;
  __faAttempts++;
  return __faBusy = true;
}

// Aliased and typed lists cannot be rebuilt faithfully from JSON.
// One object reached twice cannot be rebuilt as one from JSON.
bool __faShared(Object? value, Set<Object> seen) {
  if (value == null || value is num || value is bool || value is String) return false;
  if (value is __fa_typed.TypedData || !seen.add(value)) return true;
  final own = __faObject(value);
  final parts = own is Map ? own.values : (value is List ? value : const <Object>[]);
  return parts.any((part) => __faShared(part, seen));
}

String? __faBefore(List<Object> args) {
  final seen = Set<Object>.identity();
  for (final arg in args) {
    if (arg is String && arg.length > __faLimit) return null;
    if (__faShared(arg, seen)) return null;
  }
  final json = __faJson(args, false);
  if (json == null || __fa_convert.utf8.encode(json).length > __faLimit) return null;
  return json;
}

Stopwatch __faStart() => Stopwatch()..start();

void __faSave(String before, Object? value, List<Object> args, Stopwatch watch) {
  final nanos = (watch.elapsedTicks * 1e9 / watch.frequency).round();
  final result = __faJson(value, true);
  final after = __faJson(args, true);
  if (result == null || after == null) return;
  final line = '{"args":$before,"value":$result,"after":$after,"ns":$nanos}';
  try {
    final file = __fa_io.File(__faPath('FAST_ANYTHING_OUTPUT'));
    final old = file.existsSync() ? file.readAsBytesSync() : const <int>[];
    if (old.where((byte) => byte == 10).length >= 16) {
      __faAttempts = 64;
    } else if (old.length + __fa_convert.utf8.encode(line).length < 8 * 1024 * 1024) {
      __faAppend(line);
    }
  } on __fa_io.IOException {
    __faFail();
  }
}`;

// Recursive calls made while replaying see __faFirst() == false and run normally.
const REPLAY = String.raw`var __faReplayed = false;

bool __faFirst() {
  if (__faReplayed) return false;
  return __faReplayed = true;
}

List<Object?> __faRow(String line, int arity) {
  // Spell -0 as a double, or its sign is lost. Strings are matched to skip them.
  final zeros = RegExp(r'"[^"\\]*(?:\\.[^"\\]*)*"|-0(?![0-9.eE])');
  final text = line.contains('-0')
      ? line.replaceAllMapped(zeros, (found) => found[0] == '-0' ? '-0.0' : found[0]!)
      : line;
  final row = __fa_convert.jsonDecode(text);
  if (row is! List || row.length != arity) __faFail();
  return row;
}

List<List<Object?>> __faCases(int arity) {
  final text = __fa_io.File(__faPath('FAST_ANYTHING_INPUT')).readAsStringSync();
  return [for (final line in __fa_convert.LineSplitter.split(text)) __faRow(line, arity)];
}

int __faInt(Object? value) => (value is int) ? value : (value == 0 ? 0 : __faFail());
double __faDouble(Object? value) => (value is num) ? value.toDouble() : __faFail();
bool __faBool(Object? value) => (value is bool) ? value : __faFail();
String __faString(Object? value) => (value is String) ? value : __faFail();
List<int> __faInts(Object? value) =>
    (value is List) ? [for (final item in value) __faInt(item)] : __faFail();
List<String> __faStrings(Object? value) =>
    (value is List) ? [for (final item in value) __faString(item)] : __faFail();

List<T> __faList<T>(Object? value, T Function(Object?) item) =>
    (value is List) ? [for (final each in value) item(each)] : __faFail();

void __faRespond(Object? value, List<Object> args) {
  final result = __faJson(value, true);
  final after = __faJson(args, true);
  if (result == null || after == null) __faFail();
  __faAppend('{"value":$result,"after":$after}');
}`;

function instrument(text: string, file: string, target: Binding, mode: ProbeMode) {
  const fn = scan(text, file).find((f) => f.name === target.name && f.signature === target.signature);
  if (!fn) return;
  const newline = text.includes('\r\n') ? '\r\n' : '\n';
  const lines = (source: string) => source.replace(/\r?\n/g, newline);

  // Directives come first in Dart: go after `library`, else before the first token.
  const { code } = mask(text)!;
  const library = LIBRARY.exec(code);
  const importAt = library ? library[0].length : code.search(/\S/);
  const imports = ['convert', 'io', ...(mode === 'record' ? ['typed_data'] : [])]
    .map((name) => `import 'dart:${name}' as __fa_${name.replace('_data', '')};`)
    .join(newline);

  // The original keeps its body under a private name; the wrapper takes over its own.
  const wrapper = [
    '',
    '',
    `${fn.result} ${fn.method}(${text.slice(fn.paren + 1, fn.end)}) {`,
    ...(mode === 'record' ? recording(fn) : replaying(fn)),
    '}',
  ].join('\n');
  const support = [
    '',
    '',
    converters(fn.classes, mode === 'replay'),
    '',
    SHARED,
    '',
    mode === 'record' ? RECORD : REPLAY,
    '',
  ].join('\n');
  // A method's wrapper belongs inside its class; a function's can follow the file.
  const at = fn.owner ? fn.after : text.length;

  return (
    text.slice(0, importAt) +
    (library ? newline + imports : imports + newline) +
    text.slice(importAt, fn.nameAt) +
    '__fa_original_' +
    text.slice(fn.nameAt, at) +
    lines(wrapper) +
    text.slice(at) +
    lines(support)
  );
}

export const dart: Adapter = {
  languages: ['dart'],
  discover: (text, file) =>
    scan(text, file).map(({ name, line, parameters, signature }) => ({
      name,
      line,
      parameters,
      signature,
    })),
  instrument,
};
