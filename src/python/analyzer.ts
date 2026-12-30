import { delimiterAnalyzer } from './delimiter.js';
import { dispatchAnalyzer } from './dispatch.js';
import { filterAnalyzer } from './filter.js';
import { histogramAnalyzer } from './histogram.js';
import { memoAnalyzer } from './memo.js';
import { matrixAnalyzer } from './matrix.js';
import { patternAnalyzer } from './pattern.js';
import { streamAnalyzer } from './stream.js';
import { splitAnalyzer } from './split.js';
// Kept in the TypeScript package so installed and source builds run the same
// stdlib-only analyzer. The target module is parsed, never imported or run.
export const analyzer = String.raw`
import ast
import collections
import io
import itertools
import json
import sys
import tokenize


def named(node, name):
    return isinstance(node, ast.Name) and node.id == name


def bindings(nodes):
    for node in nodes:
        if isinstance(node, ast.Name) and not isinstance(node.ctx, ast.Load):
            yield node.id
        elif isinstance(node, ast.arg):
            yield node.arg
        elif isinstance(node, ast.alias):
            yield node.asname or node.name.partition('.')[0]
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            yield node.name
        elif isinstance(node, ast.ExceptHandler) and node.name:
            yield node.name
        elif type(node).__name__ in ('MatchAs', 'MatchStar', 'MatchMapping'):
            yield getattr(node, 'name', None) or getattr(node, 'rest', None)
        elif type(node).__name__ in ('TypeVar', 'ParamSpec', 'TypeVarTuple'):
            yield node.name


def declarations(body, prefix=''):
    for node in body:
        if isinstance(node, ast.ClassDef):
            yield from declarations(node.body, prefix + node.name + '.')
        elif isinstance(node, ast.FunctionDef):
            yield prefix + node.name, node


def rebinds(tree, bound):
    # Whether the module could give 'str' or 'len' another meaning without a plain assignment.
    imported = {name for n in ast.walk(tree) if isinstance(n, ast.alias) for name in bindings([n])}
    modules = False
    calls, named_only, inner = {}, set(), set()
    for n in ast.walk(tree):
        if isinstance(n, ast.Name) and n.id in ('__builtins__', '__import__', 'globals', 'exec', 'eval'):
            return True
        if isinstance(n, ast.Attribute):
            if n.attr in ('__builtins__', '__globals__', 'f_builtins', 'f_globals'):
                return True
            modules |= n.attr == 'modules'
        if isinstance(n, ast.alias) and (n.name == 'builtins' or n.name == 'modules'):
            return True
        if isinstance(n, ast.Name) and n.id in ('locals', 'vars', 'setattr', 'delattr'):
            named_only.add(n)
        if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id in (
                'locals', 'vars', 'setattr', 'delattr'):
            calls[n.func] = n
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
            inner.update(x for stmt in n.body for x in ast.walk(stmt))
    for name in named_only:
        call = calls.get(name)
        if call is None:
            # A variable of that name, or the builtin itself on its way somewhere else.
            if not bound[name.id]:
                return True
        elif not call.args:
            # The names of a function. At the top of a module they are the module's.
            if call not in inner:
                return True
        else:
            # An object the program made or was given. A module is imported or comes from sys.modules, and
            # a name that nothing here defines could be anything.
            owner = call.args[0]
            while isinstance(owner, ast.Attribute):
                owner = owner.value
            if modules or not isinstance(owner, ast.Name) or owner.id in imported or not bound[owner.id]:
                return True
    return False


class Source:
    def __init__(self, text):
        self.bom = '\ufeff' if text.startswith('\ufeff') else ''
        text = text[len(self.bom):]
        self.data = text.encode('utf-8')
        encoding, _ = tokenize.detect_encoding(io.BytesIO(self.data).readline)
        if encoding != 'utf-8' or '\r' in text.replace('\r\n', ''):
            raise ValueError('unsupported source encoding')
        self.lines = self.data.split(b'\n')
        self.offset = [0]
        for line in self.lines:
            self.offset.append(self.offset[-1] + len(line) + 1)
        tree = ast.parse(text)
        self.functions = collections.defaultdict(list)
        for name, fn in declarations(tree.body):
            self.functions[name].append(fn)
        self.bound = collections.Counter(bindings(ast.walk(tree)))
        # Module helpers must not capture an existing read, even an unbound
        # one in a different function. A batch also reserves its new names.
        self.reserved = {n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and n.id.startswith('_fa_')}
        self.selecting = None
        self.memo_imported = False
        self.numpy = numpy_import(tree, self.bound)
        self.dynamic_builtins = rebinds(tree, self.bound)
        self.standard_re = self.bound['re'] == 1 and any(
            isinstance(stmt, ast.Import) and any(a.name == 're' and not a.asname for a in stmt.names)
            for stmt in tree.body)
        direct = set()
        for n in ast.walk(tree):
            if isinstance(n, ast.Attribute) and named(n.value, 're'):
                direct.add(n.value)
                if not isinstance(n.ctx, ast.Load) or n.attr in ('purge', '__dict__'):
                    self.standard_re = False
        if any(named(n, 're') and n not in direct for n in ast.walk(tree)):
            self.standard_re = False
        self.tree = tree
        self.patterns = module_patterns(tree, self.bound, self.standard_re)

    def start(self, n):
        return self.offset[n.lineno - 1] + n.col_offset

    def end(self, n):
        return self.offset[n.end_lineno - 1] + n.end_col_offset

    def segment(self, n):
        return self.data[self.start(n):self.end(n)].decode('utf-8')

    def replace(self, n, value):
        return self.start(n), self.end(n), value.encode('utf-8')

    def before(self, stmt, lines):
        line = self.lines[stmt.lineno - 1]
        indent = line[:stmt.col_offset]
        if indent.strip(b' \t'):
            raise ValueError('inline suite')
        newline = b'\r\n' if line.endswith(b'\r') else b'\n'
        pos = self.start(stmt)
        # Do not add indentation to blank lines between local helpers.
        return pos, pos, b''.join(s.encode('utf-8') + newline +
                                  (indent if i + 1 == len(lines) or lines[i + 1] else b'')
                                  for i, s in enumerate(lines))

    def step(self, outer, inner):
        a = self.lines[outer.lineno - 1][:outer.col_offset]
        b = self.lines[inner.lineno - 1][:inner.col_offset]
        if b.strip(b' \t') or not b.startswith(a) or len(b) <= len(a):
            raise ValueError('inline suite')
        return b[len(a):].decode('utf-8')

    def apply(self, edits):
        data = self.data
        for start, end, value in sorted(edits, reverse=True):
            data = data[:start] + value + data[end:]
        text = data.decode('utf-8')
        ast.parse(text)
        return self.bom + text


def fresh_list(source, expr):
    return (isinstance(expr, ast.List) or
            (isinstance(expr, ast.Call) and named(expr.func, 'list') and
             not source.bound['list'] and '*' not in source.bound))


def scalar(name):
    # Identity checks avoid invoking equality or hashing on a user's metaclass.
    return 'type(' + name + ') is str or type(' + name + ') is int'


def dedupe(src, fn, used):
    if used.intersection({'_fa_value', 'type', 'str', 'int', 'float', 'bool', 'list', 'tuple', 'all', 'dict', '*'}):
        return
    body = fn.body[1:] if ast.get_docstring(fn) is not None else fn.body
    if len(body) != 3:
        return
    first, loop, last = body
    if not (isinstance(first, ast.Assign) and len(first.targets) == 1 and
            isinstance(first.targets[0], ast.Name) and isinstance(first.value, ast.List) and
            not first.value.elts and isinstance(loop, ast.For) and isinstance(loop.target, ast.Name) and
            isinstance(loop.iter, ast.Name) and len(loop.body) == 1 and not loop.orelse):
        return
    result, item, values = first.targets[0].id, loop.target.id, loop.iter.id
    params = {a.arg for a in ast.walk(fn.args) if isinstance(a, ast.arg)}
    if (values not in params or item in params or result in params or item == result or
            any(name.startswith('__') for name in (result, item, values))):
        return
    cond = loop.body[0]
    if not (isinstance(cond, ast.If) and not cond.orelse and len(cond.body) == 1 and
            isinstance(cond.test, ast.Compare) and named(cond.test.left, item) and
            len(cond.test.ops) == 1 and isinstance(cond.test.ops[0], ast.NotIn) and
            named(cond.test.comparators[0], result) and isinstance(cond.body[0], ast.Expr)):
        return
    call = cond.body[0].value
    if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
            named(call.func.value, result) and call.func.attr == 'append' and
            len(call.args) == 1 and named(call.args[0], item) and not call.keywords and
            isinstance(last, ast.Return) and named(last.value, result)):
        return
    step = src.step(fn, first)
    lines = [
        'if (type(' + values + ') is list or type(' + values + ') is tuple) and all(',
        step + scalar('_fa_value') + ' or',
        step + 'type(_fa_value) is float or type(_fa_value) is bool or _fa_value is None',
        step + 'for _fa_value in ' + values,
        '):',
        step + 'return list(dict.fromkeys(' + values + '))',
    ]
    yield 'python-dedupe', cond.lineno, [src.before(first, lines)]


def membership(src, loop, init, refs, used):
    if not isinstance(loop.target, ast.Name) or used.intersection(
            {'_fa_index', '_fa_value', 'type', 'str', 'int', 'set', 'all', '*'}):
        return
    item = loop.target.id
    for node in ast.walk(loop):
        if not (isinstance(node, ast.Compare) and len(node.ops) == 1 and
                isinstance(node.ops[0], (ast.In, ast.NotIn)) and named(node.left, item) and
                isinstance(node.comparators[0], ast.Name)):
            continue
        target = node.comparators[0]
        name = target.id
        first = init.get(name)
        # Only the assignment and this membership test may touch the list.
        if not first or set(refs[name]) != {first[0], target}:
            continue
        if isinstance(first[1], ast.List) and not first[1].elts:
            continue
        index = ['_fa_index = (', '    set(' + name + ')',
                 '    if all(' + scalar('_fa_value') + ' for _fa_value in ' + name + ')',
                 '    else ' + name, ')']
        choice = '(_fa_index if ' + scalar(item) + ' else ' + name + ')'
        yield 'python-membership', node.lineno, [src.before(loop, index), src.replace(target, choice)]


def growth(src, loop, init, refs, last):
    if not isinstance(last, ast.Return) or not isinstance(last.value, ast.Name):
        return
    name = last.value.id
    first = init.get(name)
    if not first:
        return
    for stmt in ast.walk(loop):
        if not (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1 and
                named(stmt.targets[0], name) and stmt.lineno == stmt.end_lineno):
            continue
        value = stmt.value
        if not (isinstance(value, ast.BinOp) and isinstance(value.op, ast.Add) and
                named(value.left, name) and fresh_list(src, value.right)):
            continue
        if set(refs[name]) != {first[0], stmt.targets[0], value.left, last.value}:
            continue
        extra = value.right
        if (isinstance(extra, ast.List) and len(extra.elts) == 1 and
                not isinstance(extra.elts[0], (ast.Starred, ast.Tuple))):
            edit = name + '.append(' + src.segment(extra.elts[0]) + ')'
        else:
            edit = name + '.extend(' + src.segment(extra) + ')'
        yield 'python-append', stmt.lineno, [src.replace(stmt, edit)]


def range_loop(src, fn, loop, refs, other):
    # A direct for-loop iterable cannot expose the list. Skip explicit
    # callbacks, identity tests and nested iteration in the loop body.
    if (src.dynamic_builtins or getattr(fn, 'type_params', ()) or loop.orelse or
            not isinstance(loop.target, ast.Name) or
            any(name in src.bound for name in ('*', 'range', 'list', 'type', 'int'))):
        return
    outer = loop.iter
    if not (isinstance(outer, ast.Call) and named(outer.func, 'list') and
            len(outer.args) == 1 and not outer.keywords and outer.lineno == outer.end_lineno):
        return
    inner = outer.args[0]
    if not (isinstance(inner, ast.Call) and named(inner.func, 'range') and
            len(inner.args) == 1 and not inner.keywords):
        return
    if any(isinstance(n, (ast.Call, ast.Attribute, ast.Subscript, ast.Is, ast.IsNot, ast.With, ast.For))
           for stmt in loop.body for n in ast.walk(stmt)):
        return
    stop = inner.args[0]
    replacement = src.segment(inner)
    if isinstance(stop, ast.Constant) and type(stop.value) is int:
        if not 0 <= stop.value <= 4_000_000:
            return
    elif isinstance(stop, ast.Name):
        params = fn.args.posonlyargs + fn.args.args + fn.args.kwonlyargs
        if (stop.id not in {a.arg for a in params} or stop.id.startswith('__') or other[stop.id] != 1 or
                any(not isinstance(n.ctx, ast.Load) for n in refs[stop.id])):
            return
        # Preserve __index__, invalid arguments and overflow on the original
        # path. A bound expression with side effects is never evaluated twice.
        name = src.segment(stop)
        replacement = ('(' + replacement + ' if type(' + name + ') is int and 0 <= ' +
                       name + ' <= 4_000_000 else ' + src.segment(outer) + ')')
    else:
        return
    yield 'python-range', outer.lineno, [src.replace(outer, replacement)]


def constant(expr):
    return isinstance(expr, ast.Constant) and type(expr.value) in (str, bytes)


def compiled(src, loop, refs, other):
    # Keep compilation at its original statement, even after a continue.
    # A private matcher may only answer a boolean test or produce a list.
    for stmt in loop.body:
        if not (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1 and
                isinstance(stmt.targets[0], ast.Name) and stmt.lineno == stmt.end_lineno):
            continue
        call = stmt.value
        if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
                named(call.func.value, 're') and call.func.attr == 'compile' and
                not call.keywords and len(call.args) == 1 and constant(call.args[0])):
            continue
        target = stmt.targets[0]
        name = target.id
        if name in other or name.startswith('__') or len(refs[name]) < 2:
            continue
        tests = {n.test for n in ast.walk(loop) if isinstance(n, ast.If)}
        reads = {n.func.value for n in ast.walk(loop)
                 if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and
                 named(n.func.value, name) and stmt.lineno < n.lineno <= loop.body[-1].end_lineno and
                 (n.func.attr == 'findall' or (n in tests and n.func.attr in ('match', 'search', 'fullmatch')))}
        if set(refs[name]) != reads | {target}:
            continue
        step = src.step(loop, stmt)
        yield 'python-regex', stmt.lineno, [
            src.before(loop, [name + ' = None']),
            src.before(stmt, ['if ' + name + ' is None:']),
            src.replace(stmt, step + src.segment(stmt))]


def regex(src, loop, used, refs, other):
    if not src.standard_re or '*' in used:
        return
    yield from compiled(src, loop, refs, other)
    if '_fa_pattern' in used:
        return
    stmt = loop.body[0]
    if isinstance(stmt, ast.If):
        call = stmt.test
    elif isinstance(stmt, ast.Assign):
        call = stmt.value
    else:
        return
    if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
            named(call.func.value, 're') and call.func.attr in ('match', 'search', 'fullmatch', 'findall') and
            not call.keywords and len(call.args) == 2 and call.lineno == call.end_lineno):
        return
    pattern, subject = call.args
    if not (constant(pattern) and
            isinstance(subject, ast.Name) and any(named(n, subject.id) for n in ast.walk(loop.target))):
        return
    if isinstance(stmt, ast.Assign) and call.func.attr != 'findall':
        return
    # Keep compilation behind the first iteration, preserving empty inputs
    # and the point at which malformed patterns raise.
    indent = src.step(loop, stmt)
    guard = ['if _fa_pattern is None:', indent + '_fa_pattern = re.compile(' + src.segment(pattern) + ')']
    expr = '_fa_pattern.' + call.func.attr + '(' + src.segment(subject) + ')'
    yield 'python-regex', call.lineno, [
        src.before(loop, ['_fa_pattern = None']), src.before(stmt, guard), src.replace(call, expr)]


${matrixAnalyzer}
${histogramAnalyzer}
${filterAnalyzer}
${splitAnalyzer}
${memoAnalyzer}
${patternAnalyzer}
${delimiterAnalyzer}
${dispatchAnalyzer}
${streamAnalyzer}


def candidates(src, target):
    matches = src.functions.get(target['name'], [])
    if len(matches) != 1:
        return
    fn = matches[0]
    if target['line'] != fn.lineno and not any(d.lineno == target['line'] for d in fn.decorator_list):
        return
    nodes = list(ast.walk(fn))
    if len(nodes) > 5000:
        return
    # A pattern compiled once in the loop that uses it needs no name of the module.
    compiled_in_loop = False
    for found in loop_edits(src, fn, nodes):
        compiled_in_loop |= found[0] == 'python-regex'
        yield found
    names = {n.id for n in nodes if isinstance(n, ast.Name)}
    used = set(src.bound) | names | src.reserved
    yield from delimited_scans(src, fn, nodes, used)
    yield from dispatch(src, fn, nodes, used)
    yield from memo(src, fn, target['name'], names, used)
    if not compiled_in_loop:
        yield from pattern_calls(src, fn, used)
    yield from streams(src, fn, nodes)


def loop_edits(src, fn, nodes):
    unsupported = (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.Nonlocal,
                   ast.Global, ast.SetComp, ast.DictComp, ast.GeneratorExp,
                   ast.NamedExpr, ast.Yield, ast.YieldFrom)
    if any(isinstance(n, unsupported) for n in nodes[1:]):
        return
    refs = collections.defaultdict(list)
    has_split = False
    for n in nodes:
        if isinstance(n, ast.Name):
            refs[n.id].append(n)
        if isinstance(n, ast.Attribute):
            if n.attr in ('f_locals', 'f_globals', '_getframe', 'currentframe'):
                return
            if n.attr in ('split', 'rsplit'):
                has_split = True
    if set(refs).intersection({'exec', 'eval', 'globals', 'locals', 'vars', '__builtins__'}):
        return
    # Imports, exception aliases and pattern captures bind names without
    # necessarily creating a Store node. Never treat them as private lists.
    other = collections.Counter(bindings(n for n in nodes if not isinstance(n, ast.Name)))
    used = set(src.bound) | set(refs)
    yield from parameter_filter(src, fn, used)
    if any(isinstance(n, ast.ListComp) for n in nodes):
        return
    yield from dedupe(src, fn, used)
    yield from histogram(src, fn, used)
    if src.numpy:
        yield from matrix_chain(src, fn, nodes, other)
    if has_split:
        yield from split_results(src, fn, refs, other)
    init = {}
    for stmt in fn.body:
        if isinstance(stmt, ast.AnnAssign) or (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1):
            lhs = stmt.target if isinstance(stmt, ast.AnnAssign) else stmt.targets[0]
            if (isinstance(lhs, ast.Name) and lhs.id not in other and not lhs.id.startswith('__')
                    and fresh_list(src, stmt.value)):
                init[lhs.id] = (lhs, stmt.value)
        elif isinstance(stmt, ast.For):
            yield from range_loop(src, fn, stmt, refs, other)
            yield from growth(src, stmt, init, refs, fn.body[-1])
            yield from membership(src, stmt, init, refs, used)
            yield from regex(src, stmt, used, refs, other)


def rewrite(src, targets):
    # Resolve each edit against the same source coordinates. declarations()
    # visits distinct functions and class methods, never nested functions.
    edits, seen = [], set()
    for target in sorted(targets, key=lambda t: t['line']):
        if target['name'] in seen:
            return
        seen.add(target['name'])
        src.selecting = (target['select']['id'], target['select']['line'])
        for kind, line, change in candidates(src, target):
            if (kind, line) == src.selecting:
                edits.extend(change)
                break
        else:
            return
    return src.apply(edits)


def run(request):
    results = []
    for file in request['files']:
        if file.get('squares'):
            src = Source(file['text'])
            target = file['targets'][0]
            line = file['squares']
            if src.dynamic_builtins or src.bound.keys() & {'*', 'range', 'type', 'int', 'OSError', 'AttributeError', '__file__'}:
                return False
            functions = [fn for fn in src.tree.body if isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef))
                         and fn.name == target['name']]
            if not functions:
                return False
            nearest = min(functions, key=lambda fn: abs(fn.lineno - target['line']))
            return (isinstance(nearest, ast.FunctionDef) and not nearest.decorator_list and
                    nearest.lineno == line and nearest.end_lineno == line + 4)
        if request.get('apply'):
            try:
                result = rewrite(Source(file['text']), file['targets'])
            except (SyntaxError, ValueError, RecursionError, UnicodeError):
                return
            if result is None:
                return
            results.append(result)
            continue
        groups = []
        results.append(groups)
        try:
            src = Source(file['text'])
        except (SyntaxError, ValueError, RecursionError, UnicodeError):
            continue
        for target in file['targets']:
            group = []
            groups.append(group)
            try:
                for kind, line, edits in candidates(src, target):
                    rule = {'id': kind, 'line': line}
                    if kind == 'python-pattern':
                        # The lines it speeds up: whether they take any time is for the caller to say.
                        rule['lines'] = sorted({src.data.count(b'\n', 0, at) + 1 for at, _, _ in edits[1:]})
                    group.append(rule)
                    if len(group) >= 4:
                        break
            except (SyntaxError, ValueError, RecursionError, UnicodeError):
                continue
    return results


json.dump(run(json.load(sys.stdin)), sys.stdout, ensure_ascii=False)
`;
