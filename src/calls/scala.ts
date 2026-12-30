import type { Adapter, Binding, ProbeMode, Shape } from './types.js';

// Synchronous methods of Scala 2.13 / 3 objects. The original body is not moved:
// it becomes the `else` branch of a claim check, so its end never has to be
// found (indentation syntax) and self tail calls stay tail calls. A private
// sibling method, outside the target, makes the recorded or replayed calls.

type Token = {
  word: string;
  start: number;
  end: number;
  line: number;
  column: number;
  first: boolean; // first token on its line
  parent: number; // enclosing bracket token, or -1
  pair: number;
};
type Parameter = { name: string; type: string };
type Classes = Map<string, Parameter[]>;
type Declaration = {
  binding: Binding;
  params: Parameter[];
  result: string;
  at: number;
  body: number;
  receiver?: string;
  classes: Classes;
};

const shapes: Record<string, Shape> = {
  Int: 'int',
  Long: 'int',
  Boolean: 'bool',
  String: 'string',
  Double: 'float',
};
for (const type of ['Array[Int]', 'Array[Long]', 'List[Int]', 'List[Long]']) shapes[type] = 'ints';
const builtins = new Set(['Int', 'Long', 'Boolean', 'String', 'Double', 'Array', 'List', 'Unit']);
const shapeOf = (type: string, classes: Classes): Shape | undefined => {
  if (Object.hasOwn(shapes, type)) return shapes[type];
  const item = /^(?:List|Array)\[(\w+)\]$/.exec(type)?.[1];
  return classes.has(item ?? type) ? 'json' : undefined;
};
const identifier = /^[A-Za-z_]\w*$/;
const prefixes = new Set(['private', 'protected', 'final', 'case']);
// None of these can appear between `object Name` and the brace of its body.
const notAHeader = new Set('( [ { } = ; => def class trait new val var package enum given'.split(' '));

const tokenPattern =
  /[\p{ID_Start}_$][\p{ID_Continue}$]*|[0-9]\w*|`[^`\r\n]+`|(?:(?!\/[/*])[!#%&*+\-/:<=>?@\\^|~])+|./uy;
const charPattern = /'(?:\\(?:[btnfr"'\\]|u+[0-9a-fA-F]{4})|[^'\\\r\n])'/y;
const skipPattern = /\s+|\/\/[^\r\n]*/y; // whitespace and line comments

// Only declarations are parsed. XML literals, symbols, macro quotes and any
// unbalanced input reject the whole file.
function lex(text: string): Token[] | undefined {
  const tokens: Token[] = [];
  const stack: number[] = [];
  let i = 0,
    line = 1,
    lineStart = 0,
    newline = text.indexOf('\n');

  function quoted(depth: number): boolean {
    const interpolated = /[\p{ID_Continue}$]/u.test(text[i - 1] ?? '');
    const triple = text.startsWith('"""', i);
    const mark = triple ? '"""' : '"';
    i += mark.length;
    while (i < text.length) {
      if (text.startsWith(mark, i)) {
        i += mark.length;
        while (triple && text[i] === '"') i++;
        return true;
      }
      if (interpolated && (text.startsWith('$$', i) || (!triple && text.startsWith('$"', i)))) i += 2;
      else if (interpolated && text.startsWith('${', i)) {
        i += 2;
        if (!scan(depth + 1)) return false;
      } else if (!triple && text[i] === '\\') i += 2;
      else if (!triple && (text[i] === '\n' || text[i] === '\r')) return false;
      else i++;
    }
    return false;
  }

  // At depth > 0, consumes an interpolation block through its closing brace.
  function scan(depth: number): boolean {
    if (depth > 32) return false;
    let braces = 0;
    while (i < text.length) {
      const start = i;
      const ch = text[i]!;
      skipPattern.lastIndex = i;
      if (skipPattern.test(text)) {
        i = skipPattern.lastIndex;
        continue;
      }
      if (text.startsWith('/*', i)) {
        let open = 0; // Scala block comments nest.
        do {
          const mark = text.slice(i, i + 2);
          open += mark === '/*' ? 1 : mark === '*/' ? -1 : 0;
          i += mark === '/*' || mark === '*/' ? 2 : 1;
        } while (open && i < text.length);
        if (open) return false;
        continue;
      }
      let word = '<literal>';
      if (ch === '"') {
        if (!quoted(depth)) return false;
      } else if (ch === "'") {
        charPattern.lastIndex = i;
        if (!charPattern.test(text)) return false;
        i = charPattern.lastIndex;
      } else {
        const before = text[i - 1] ?? '';
        if (ch === '<' && /[A-Za-z_!?]/.test(text[i + 1] ?? '') && /^[\s({]?$/.test(before)) return false;
        tokenPattern.lastIndex = i;
        word = tokenPattern.exec(text)?.[0] ?? '';
        if (!word) return false;
        i += word.length;
      }
      if (depth) {
        if (word === '{') braces++;
        if (word === '}' && --braces < 0) return true;
        continue;
      }
      if (tokens.length >= 300_000) return false;
      while (newline >= 0 && newline < start) {
        line++;
        lineStart = newline + 1;
        newline = text.indexOf('\n', lineStart);
      }
      const index = tokens.length;
      const token: Token = {
        word,
        start,
        end: i,
        line,
        column: start - lineStart,
        first: !index || tokens[index - 1]!.end <= lineStart,
        parent: stack.at(-1) ?? -1,
        pair: -1,
      };
      tokens.push(token);
      if (word === '(' || word === '[' || word === '{') stack.push(index);
      else if (word === ')' || word === ']' || word === '}') {
        const open = stack.pop();
        if (open === undefined || '([{'.indexOf(tokens[open]!.word) !== ')]}'.indexOf(word)) return false;
        tokens[open]!.pair = index;
        token.pair = open;
      }
    }
    return !depth && !stack.length;
  }
  return scan(0) ? tokens : undefined;
}

// Object path ("A.B.") of the statement at token `s`, "" at top level, and
// undefined when anything other than objects encloses it.
function owners(t: Token[], s: number, classes: Classes): string | undefined {
  const { column, parent } = t[s]!;
  const path = (object: number, statement: number) => {
    const outer = owners(t, statement, classes);
    return outer === undefined ? undefined : outer + t[object + 1]!.word + '.';
  };
  // Indentation syntax: a line further left in the same brackets must be `object X:`.
  for (let k = s - 1; k > parent; k--) {
    const head = t[k]!;
    if (!head.first || head.parent !== parent || head.column >= column) continue;
    let object = k;
    while (prefixes.has(t[object]!.word)) object++;
    const data = t[object]!.word === 'class' && classes.has(t[object + 1]!.word);
    if (t[object]!.word !== 'object' && !data) return;
    for (let c = object + 2; c < s; c++) {
      if (t[c]!.word === ':' && t[c + 1]!.first) return path(object, k);
      if (['=', '{', 'def'].includes(t[c]!.word)) return;
    }
    return;
  }
  if (parent < 0) return '';
  if (t[parent]!.word !== '{') return;
  // Braces: walk the template header back to `object Name`.
  for (let k = parent - 1; k >= 0; k--) {
    const { word, pair } = t[k]!;
    if (word === ')' || word === ']') k = pair;
    else if (word === 'class' && t[k - 1]?.word === 'case' && classes.has(t[k + 1]!.word)) {
      let statement = k - 1;
      while (prefixes.has(t[statement - 1]?.word ?? '')) statement--;
      return t[statement]!.first ? path(k, statement) : undefined;
    } else if (word === 'object') {
      if (k + 2 !== parent && !['extends', 'derives'].includes(t[k + 2]!.word)) return;
      let statement = k;
      while (prefixes.has(t[statement - 1]?.word ?? '')) statement--;
      return t[statement]!.first ? path(k, statement) : undefined;
    } else if (notAHeader.has(word)) return;
  }
  return;
}

// First token of the modifiers and annotations in front of `def`.
function statementStart(t: Token[], def: number): number {
  const word = (i: number) => t[i]?.word ?? '';
  let start = def;
  for (;;) {
    let k = start - 1;
    if (['private', 'protected', 'final', 'override'].includes(word(k))) {
      start = k;
      continue;
    }
    if (word(k) === ']' && ['private', 'protected'].includes(word(t[k]!.pair - 1))) {
      start = t[k]!.pair - 1;
      continue;
    }
    if (word(k) === ')') k = t[k]!.pair - 1;
    while (word(k - 1) === '.') k -= 2;
    if (!identifier.test(word(k)) || word(k - 1) !== '@') return start;
    start = k - 1;
  }
}

function parameters(
  t: Token[],
  from: number,
  to: number,
  classes: Classes,
  fields = false,
): Parameter[] | undefined {
  const params: Parameter[] = [];
  for (let k = from; k < to; k++) {
    let end = k;
    while (end < to && t[end]!.word !== ',') {
      if (['(', '[', '{'].includes(t[end]!.word)) end = t[end]!.pair;
      end++;
    }
    const words = t.slice(k, end).map((token) => token.word);
    if (fields && words[0] === 'val') words.shift();
    const [name = '', colon] = words;
    const equals = words.indexOf('='); // defaults are already evaluated at entry
    const type = words.slice(2, equals < 0 ? undefined : equals).join('');
    // A field must rebuild exactly, so arrays, which can be shared and changed, stay out.
    if (
      colon !== ':' ||
      !identifier.test(name) ||
      !shapeOf(type, classes) ||
      (fields && type.startsWith('Array'))
    )
      return;
    if (params.some((p) => p.name === name)) return;
    params.push({ name, type });
    k = end;
  }
  return params;
}

/** `case class Name(a: Int, b: List[Other])`: data its constructor rebuilds. */
function caseClasses(t: Token[]): Classes {
  const classes: Classes = new Map();
  for (let grew = true; grew;) {
    grew = false;
    for (let i = 0; i + 3 < t.length; i++) {
      const name = t[i + 2]!.word;
      if (t[i]!.word !== 'case' || t[i + 1]!.word !== 'class' || t[i + 3]!.word !== '(') continue;
      if (classes.has(name) || !identifier.test(name) || builtins.has(name)) continue;
      const close = t[i + 3]!.pair;
      if (t[close + 1]?.word === '(') continue;
      const fields = parameters(t, i + 4, close, classes, true);
      if (!fields?.length) continue;
      classes.set(name, fields);
      grew = true;
    }
  }
  return classes;
}

function declarations(text: string, file: string): Declaration[] {
  if (!/\.scala$/i.test(file) || text.length > 2 * 1024 * 1024 || text.includes('__faCalls')) return [];
  const t = lex(text);
  if (!t) return [];
  const word = (i: number) => t[i]?.word ?? '';
  const words = (from: number, to: number) => t.slice(from, to).map((token) => token.word);
  const defined = new Map<string, number>();
  for (let i = 0; i < t.length; i++) {
    if (word(i) === 'def') {
      const name = word(i + 1).replaceAll('`', '');
      defined.set(name, (defined.get(name) ?? 0) + 1);
    }
    // The probe relies on the standard meaning of the supported type names.
    if (['class', 'object', 'trait', 'type', 'enum'].includes(word(i)) && builtins.has(word(i + 1)))
      return [];
    if (word(i) !== 'import') continue;
    let end = i + 1;
    while (t[end] && t[end]!.line === t[i]!.line && word(end) !== ';')
      end = word(end) === '{' ? t[end]!.pair + 1 : end + 1;
    const path = words(i + 1, end);
    if (path[0] === '_root_') path.splice(0, 2);
    if (path[0] !== 'scala' && path.some((part) => builtins.has(part))) return [];
    if (/^java\.util\.(?:[_*]|\{.*[_*])/.test(path.join(''))) return [];
  }

  const classes = caseClasses(t);
  const found: Declaration[] = [];
  for (let i = 0; i < t.length; i++) {
    const name = word(i + 1);
    if (word(i) !== 'def' || !identifier.test(name) || name === 'main' || word(i + 2) !== '(') continue;
    const start = statementStart(t, i);
    if (!t[start]!.first || ['implicit', 'inline', 'transparent', 'infix'].includes(word(start - 1)))
      continue;
    const close = t[i + 2]!.pair;
    if (word(close + 1) !== ':') continue;
    let equals = close + 2;
    while (equals < close + 6 && word(equals) !== '=') equals++;
    const result = words(close + 2, equals).join('');
    if (word(equals) !== '=' || ['', 'macro'].includes(word(equals + 1))) continue;
    if (result !== 'Unit' && !shapeOf(result, classes)) continue;
    const params = parameters(t, i + 3, close, classes);
    if (!params || params.some((p) => p.name === name) || defined.get(name) !== 1) continue;
    const owner = owners(t, start, classes);
    if (!owner) continue;
    const last = owner.split('.').at(-2)!;
    const receiver = classes.has(last) ? last : undefined;
    const signature = owner + words(start, equals).join(' ');
    const takes = params.map((p) => shapeOf(p.type, classes)!);
    const parameterShapes: Shape[] = receiver ? ['json', ...takes] : takes;
    const binding = { name, line: t[i]!.line, parameters: parameterShapes, signature };
    found.push({ binding, params, result, at: t[start]!.start, body: t[equals]!.end, receiver, classes });
  }
  return found;
}

const readers: Record<string, string> = {
  Int: 'int()',
  Long: 'long()',
  Boolean: 'bool()',
  String: 'string()',
  Double: 'double()',
};

function read(type: string, classes: Classes, depth = 0): string {
  if (Object.hasOwn(readers, type)) return `__faCallsReader.${readers[type]}`;
  const item = /\[(\w+)\]/.exec(type)?.[1];
  if (item) {
    const list = `__faCallsReader.list(() => ${read(item, classes, depth)})`;
    return type.startsWith('Array') ? list + '.toArray' : list;
  }
  // A case class travels as the array of its fields, in order.
  const fields = classes.get(type)!;
  const names = fields.map((_, i) => `__faCallsField${depth}_${i}`);
  const takes = fields
    .map(
      (f, i) =>
        `${i ? "__faCallsReader.take(','); " : ''}val ${names[i]} = ${read(f.type, classes, depth + 1)}; `,
    )
    .join('');
  return `{ __faCallsReader.take('['); ${takes}__faCallsReader.take(']'); ${type}(${names.join(', ')}) }`;
}

// One line, so that it is valid at any indentation in both syntaxes.
function sibling({ binding, params, result, receiver, classes }: Declaration, mode: ProbeMode) {
  const call = (args: string[]) => `${binding.name}(${args.join(', ')})`;
  const array = (args: string[]) => `_root_.scala.Array[_root_.scala.Any](${args.join(', ')})`;
  const names = params.map((p) => p.name);
  let probe = `__faCalls.record(${array(receiver ? ['this', ...names] : names)}, () => ${call(names)})`;
  if (mode === 'replay') {
    const given = [...(receiver ? [{ type: receiver }] : []), ...params];
    const args = given.map((_, i) => '__faCallsArg' + i);
    const takes = given
      .map(({ type }, i) => {
        const comma = i ? "__faCallsReader.take(','); " : '';
        return `${comma}val ${args[i]}: ${type} = ${read(type, classes)}; `;
      })
      .join('');
    const made = receiver ? `${args[0]}.${call(args.slice(1))}` : call(args);
    probe =
      `__faCalls.replay((__faCallsReader: __faCalls.Reader) => { __faCallsReader.take('['); ${takes}` +
      `__faCallsReader.finish(); val __faCallsValue = ${made}; ` +
      `__faCalls.replayed(__faCallsValue, ${array(args)}) })`;
  }
  const signature = params.map((p) => `${p.name}: ${p.type}`).join(', ');
  return `@_root_.scala.annotation.nowarn private def __faCallsProbe(${signature}): ${result} = ${probe}`;
}

// Data is only ever parsed by the typed Reader. Output is pure ASCII, so string
// length equals byte length.
const helper = String.raw`@_root_.scala.annotation.nowarn
object __faCalls {
  val busy = new _root_.java.util.concurrent.atomic.AtomicBoolean()
  @_root_.scala.volatile private var records = 0
  @_root_.scala.volatile private var attempts = 0
  private val Safe = 9007199254740991L

  def claim(): _root_.scala.Boolean = records < 16 && attempts < 64 && busy.compareAndSet(false, true)

  private def json(value: _root_.scala.Any, input: _root_.scala.Boolean): _root_.java.lang.String = {
    val limit = if (input) 2097152 else 8388608
    val out = new _root_.java.lang.StringBuilder()
    def encode(x: _root_.scala.Any, depth: _root_.scala.Int): _root_.scala.Unit = {
      _root_.scala.Predef.require(depth < 16 && out.length() <= limit)
      x match {
        case n: _root_.scala.Int => out.append(n)
        case b: _root_.scala.Boolean => out.append(b)
        case n: _root_.scala.Long =>
          val exact = n >= -Safe && n <= Safe
          _root_.scala.Predef.require(exact || !input)
          if (exact) out.append(n) else out.append('"').append(n).append('"')
        case _: _root_.scala.runtime.BoxedUnit => _root_.scala.Predef.require(!input); out.append("null")
        case xs: _root_.scala.collection.immutable.List[_] => items(xs.iterator, depth)
        case xs: _root_.scala.Array[_] => items(xs.iterator, depth)
        case d: _root_.scala.Double =>
          _root_.scala.Predef.require(!_root_.java.lang.Double.isNaN(d) && !_root_.java.lang.Double.isInfinite(d))
          out.append(d)
        case text: _root_.java.lang.String =>
          _root_.scala.Predef.require(text.length() <= limit)
          out.append('"')
          var i = 0
          while (i < text.length()) {
            val c = text.charAt(i)
            if (c == '"' || c == '\\') out.append('\\').append(c)
            else if (c >= ' ' && c < 127) out.append(c)
            else out.append('\\').append('u').append(_root_.java.lang.String.format("%04x", _root_.java.lang.Integer.valueOf(c.toInt)))
            i += 1
          }
          out.append('"')
        // Only the file's case classes reach here: their fields, in order.
        case data: _root_.scala.Product => items(data.productIterator, depth)
        case _ => throw new _root_.java.lang.IllegalArgumentException()
      }
    }
    def items(xs: _root_.scala.collection.Iterator[_root_.scala.Any], depth: _root_.scala.Int): _root_.scala.Unit = {
      out.append('[')
      var count = 0
      while (xs.hasNext) {
        _root_.scala.Predef.require(count < 300000)
        if (count > 0) out.append(',')
        encode(xs.next(), depth + 1)
        count += 1
      }
      out.append(']')
    }
    encode(value, 0)
    _root_.scala.Predef.require(out.length() <= limit)
    out.toString()
  }

  private def append(row: _root_.java.lang.String, cap: _root_.scala.Long): _root_.scala.Unit = {
    val file = new _root_.java.io.File(_root_.java.lang.System.getenv("FAST_ANYTHING_OUTPUT"))
    val bytes = (row + "\n").getBytes(_root_.java.nio.charset.StandardCharsets.UTF_8)
    _root_.scala.Predef.require(file.length() + bytes.length <= cap)
    val out = new _root_.java.io.FileOutputStream(file, true)
    try out.write(bytes) finally out.close()
  }

  def record[T](args: _root_.scala.Array[_root_.scala.Any], call: () => T): T = try {
    attempts += 1
    val before: _root_.java.lang.String = try {
      // Replay cannot reproduce two parameters sharing one array.
      val arrays = args.toList.filter(_.isInstanceOf[_root_.scala.Array[_]])
      _root_.scala.Predef.require(arrays.distinct.length == arrays.length)
      json(args, true)
    } catch { case _: _root_.java.lang.Exception => null }
    val start = _root_.java.lang.System.nanoTime()
    val value = call()
    val ns = _root_.java.lang.System.nanoTime() - start
    if (before != null) {
      try {
        append("{\"args\":" + before + ",\"value\":" + json(value, false) + ",\"after\":" + json(args, false) + ",\"ns\":" + ns + "}", 8388608L)
        records += 1
      } catch { case _: _root_.java.lang.Exception => () }
    }
    value
  } finally busy.set(false)

  def replayed(value: _root_.scala.Any, after: _root_.scala.Array[_root_.scala.Any]): _root_.scala.Unit =
    append("{\"value\":" + json(value, false) + ",\"after\":" + json(after, false) + "}", 33554432L)

  def replay(run: Reader => _root_.scala.Unit): _root_.scala.Nothing = {
    val status = try {
      val path = _root_.java.nio.file.Paths.get(_root_.java.lang.System.getenv("FAST_ANYTHING_INPUT"))
      val input = _root_.java.nio.file.Files.newBufferedReader(path)
      try {
        var line = input.readLine()
        while (line != null) {
          run(new Reader(line))
          line = input.readLine()
        }
      } finally input.close()
      0
    } catch { case _: _root_.java.lang.Throwable => 2 }
    _root_.scala.sys.exit(status)
  }

  final class Reader(line: _root_.java.lang.String) {
    private var pos = 0
    _root_.scala.Predef.require(line.getBytes(_root_.java.nio.charset.StandardCharsets.UTF_8).length <= 2097152)
    def take(c: _root_.scala.Char): _root_.scala.Unit = { _root_.scala.Predef.require(line.charAt(pos) == c); pos += 1 }
    def finish(): _root_.scala.Unit = { take(']'); _root_.scala.Predef.require(pos == line.length()) }
    def bool(): _root_.scala.Boolean = {
      val value = line.startsWith("true", pos)
      _root_.scala.Predef.require(value || line.startsWith("false", pos))
      pos += (if (value) 4 else 5)
      value
    }
    def long(): _root_.scala.Long = {
      val start = pos
      if (line.charAt(pos) == '-') pos += 1
      if (line.charAt(pos) == '0') pos += 1
      else while (line.charAt(pos) >= '0' && line.charAt(pos) <= '9') pos += 1
      val n = _root_.java.lang.Long.parseLong(line.substring(start, pos))
      _root_.scala.Predef.require(n >= -Safe && n <= Safe)
      n
    }
    def int(): _root_.scala.Int = _root_.java.lang.Math.toIntExact(long())
    def double(): _root_.scala.Double = {
      val start = pos
      while ("+-.eE0123456789".indexOf(line.charAt(pos).toInt) >= 0) pos += 1
      val n = _root_.java.lang.Double.parseDouble(line.substring(start, pos))
      _root_.scala.Predef.require(!_root_.java.lang.Double.isNaN(n) && !_root_.java.lang.Double.isInfinite(n))
      n
    }
    def string(): _root_.java.lang.String = {
      val out = new _root_.java.lang.StringBuilder()
      take('"')
      while (line.charAt(pos) != '"') {
        var c = line.charAt(pos)
        pos += 1
        if (c == '\\') {
          c = line.charAt(pos)
          pos += 1
          if (c == 'u') {
            c = _root_.java.lang.Integer.parseInt(line.substring(pos, pos + 4), 16).toChar
            pos += 4
          } else if (c == 'n') c = '\n'
          else if (c == 't') c = '\t'
          else if (c == 'r') c = '\r'
          else if (c == 'b') c = '\b'
          else if (c == 'f') c = '\f'
          else _root_.scala.Predef.require(c == '"' || c == '\\' || c == '/')
        }
        out.append(c)
      }
      pos += 1
      out.toString()
    }
    def list[T](item: () => T): _root_.scala.collection.immutable.List[T] = {
      val items = _root_.scala.collection.mutable.ListBuffer.empty[T]
      take('[')
      while (line.charAt(pos) != ']') {
        _root_.scala.Predef.require(items.length < 300000)
        if (items.nonEmpty) take(',')
        items += item()
      }
      pos += 1
      items.toList
    }
  }
}
`;

export const scala: Adapter = {
  languages: ['scala'],
  discover: (text, file) => declarations(text, file).map((d) => d.binding),
  instrument(text, file, target, mode) {
    if (target.parameterLengths) return;
    const d = declarations(text, file).find(
      ({ binding: b }) =>
        b.name === target.name &&
        b.line === target.line &&
        b.signature === target.signature &&
        b.parameters.join() === target.parameters.join(),
    );
    if (!d) return;
    const indent = text.slice(text.lastIndexOf('\n', d.at) + 1, d.at).replace(/[^\t]/g, ' ');
    const names = d.params.map((p) => p.name).join(', ');
    const head = text.slice(0, d.at) + sibling(d, mode) + '\n' + indent + text.slice(d.at, d.body);
    const guard = ` if (__faCalls.claim()) __faCallsProbe(${names}) else `;
    return head + guard + text.slice(d.body) + '\n' + helper;
  },
};
