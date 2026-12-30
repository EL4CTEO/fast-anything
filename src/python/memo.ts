// A module function whose answer depends only on its text and number arguments can keep the answers it
// gave. The analyzer works out the type of every value, starting from arguments of one exact built-in
// type each, and refuses whatever it cannot follow. The generated guard checks those exact types, and
// other inputs run the original body.
export const memoAnalyzer = String.raw`
SCALARS = frozenset(('str', 'int', 'bool', 'none', 'float', 'bytes', 'mix'))
NUMBERS = frozenset(('int', 'bool'))
TEXT = {
    **dict.fromkeys(('strip', 'lstrip', 'rstrip', 'lower', 'upper', 'title', 'casefold', 'capitalize', 'swapcase',
                     'replace', 'removeprefix', 'removesuffix', 'zfill', 'center', 'ljust', 'rjust', 'expandtabs'),
                    'str'),
    **dict.fromkeys(('split', 'rsplit', 'splitlines'), ('list', 'str')),
    **dict.fromkeys(('partition', 'rpartition'), ('tuple', 'str')),
    **dict.fromkeys(('find', 'rfind', 'index', 'rindex', 'count'), 'int'),
    **dict.fromkeys(('startswith', 'endswith', 'isalnum', 'isalpha', 'isascii', 'isdecimal', 'isdigit',
                     'isidentifier', 'islower', 'isnumeric', 'isprintable', 'isspace', 'istitle', 'isupper'), 'bool'),
}
MATCHERS = {'match': 'match', 'search': 'match', 'fullmatch': 'match', 'sub': 'str',
            'split': ('list', 'mix'), 'findall': ('list', 'any')}
MATCH = {'group': 'mix', 'start': 'int', 'end': 'int'}
CALLS = {'len': 'int', 'ord': 'int', 'abs': 'int', 'int': 'int', 'chr': 'str', 'str': 'str', 'bool': 'bool',
         'min': 'int', 'max': 'int', 'repr': 'str', 'hex': 'str', 'bin': 'str', 'oct': 'str'}
ERRORS = frozenset(('ValueError', 'TypeError', 'IndexError', 'KeyError', 'OverflowError', 'ZeroDivisionError',
                    'UnicodeError', 'LookupError', 'ArithmeticError'))


class Unknown(Exception):
    pass


def joined(a, b):
    if a == b:
        return a
    if a in SCALARS and b in SCALARS:
        return 'mix'
    if isinstance(a, tuple) and isinstance(b, tuple) and a[0] == b[0]:
        return a[0], b[1] if a[1] is None else a[1] if b[1] is None else joined(a[1], b[1])
    raise Unknown


def text_flags(node):
    # Flags written with the module's own constants: re.I | re.M
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        return text_flags(node.left) and text_flags(node.right)
    return (isinstance(node, ast.Attribute) and named(node.value, 're') and node.attr in (
        'A', 'ASCII', 'I', 'IGNORECASE', 'M', 'MULTILINE', 'S', 'DOTALL', 'U', 'UNICODE', 'X', 'VERBOSE'))


class Typing:
    def __init__(self, src, params):
        self.src = src
        self.env = dict(params)
        self.answers = []

    def need(self, node, *kinds):
        kind = self.of(node)
        if kind not in kinds:
            raise Unknown
        return kind

    def scalar(self, node):
        kind = self.of(node)
        if kind not in SCALARS:
            raise Unknown
        return kind

    def of(self, node):
        method = getattr(self, type(node).__name__, None)
        if method is None:
            raise Unknown
        return method(node)

    def Constant(self, node):
        kind = {str: 'str', int: 'int', bool: 'bool', type(None): 'none', float: 'float', bytes: 'bytes'}.get(
            type(node.value))
        if kind is None:
            raise Unknown
        return kind

    def Name(self, node):
        kind = self.env.get(node.id) or self.src.patterns.get(node.id)
        if kind is None:
            raise Unknown
        return kind

    def Tuple(self, node):
        kinds = [self.scalar(n) for n in node.elts]
        kind = kinds[0] if kinds else None
        for other in kinds[1:]:
            kind = joined(kind, other)
        return 'tuple', kind

    def List(self, node):
        return ('list', self.Tuple(node)[1])

    def BinOp(self, node):
        a, b = self.of(node.left), self.of(node.right)
        op = type(node.op)
        if op is ast.Add and a == b == 'str':
            return 'str'
        if op is ast.Mod and a == 'str' and (b in SCALARS or isinstance(b, tuple) and b[0] == 'tuple' and
                                             b[1] in SCALARS):
            return 'str'
        if op is ast.Mult and (a, b) in (('str', 'int'), ('int', 'str')):
            return 'str'
        if a in NUMBERS and b in NUMBERS:
            if op in (ast.Add, ast.Sub, ast.Mult, ast.FloorDiv, ast.Mod):
                return 'int'
            if op in (ast.BitAnd, ast.BitOr, ast.BitXor, ast.LShift, ast.RShift):
                return joined(joined(a, b), 'int') if a != b else a
            if op is ast.Div:
                return 'float'
        raise Unknown

    def truth(self, node):
        # Only whether the value is true matters here, so a list or a match is fine too.
        if isinstance(node, ast.BoolOp):
            for value in node.values:
                self.truth(value)
        else:
            self.of(node)

    def BoolOp(self, node):
        kind = self.scalar(node.values[0])
        for value in node.values[1:]:
            kind = joined(kind, self.scalar(value))
        return kind

    def UnaryOp(self, node):
        if isinstance(node.op, ast.Not):
            self.truth(node.operand)
            return 'bool'
        self.need(node.operand, 'int', 'bool')
        return 'int'

    def Compare(self, node):
        for n in [node.left] + node.comparators:
            kind = self.of(n)
            if kind == 'match' and isinstance(node.ops[0], (ast.Is, ast.IsNot)):
                continue
            # 'is' between two equal texts could change its answer: only None, True and False are single.
            if kind not in SCALARS and not (isinstance(kind, tuple) and kind[1] != 'any'):
                raise Unknown
        for op, n in zip(node.ops, node.comparators):
            if isinstance(op, (ast.Is, ast.IsNot)) and not (
                    isinstance(n, ast.Constant) and (n.value is None or type(n.value) is bool)):
                raise Unknown
        return 'bool'

    def IfExp(self, node):
        self.truth(node.test)
        return joined(self.of(node.body), self.of(node.orelse))

    def JoinedStr(self, node):
        for value in node.values:
            if isinstance(value, ast.FormattedValue):
                self.scalar(value.value)
                spec = value.format_spec
                # The type 'n' formats a number the way the current locale does.
                if spec is not None and not all(isinstance(v, ast.Constant) and 'n' not in v.value
                                                for v in spec.values):
                    raise Unknown
        return 'str'

    def Subscript(self, node):
        kind = self.of(node.value)
        index = node.slice
        if type(index).__name__ == 'Index':
            index = index.value
        if isinstance(index, ast.Slice):
            for part in (index.lower, index.upper, index.step):
                if part is not None:
                    self.need(part, 'int', 'bool', 'none')
            if kind == 'str' or isinstance(kind, tuple):
                return kind
        elif kind == 'match':
            self.need(index, 'int', 'str')
            return 'mix'
        else:
            self.need(index, 'int', 'bool')
            if kind == 'str':
                return 'str'
            if isinstance(kind, tuple) and kind[1] is not None and kind[1] != 'any':
                return kind[1]
        raise Unknown

    def comprehension(self, node):
        if len(node.generators) != 1:
            raise Unknown
        loop = node.generators[0]
        if loop.is_async:
            raise Unknown
        before = dict(self.env)
        self.bind(loop.target, self.each(loop.iter))
        for test in loop.ifs:
            self.truth(test)
        kind = self.of(node.elt)
        self.env = before
        if kind not in SCALARS:
            raise Unknown
        return 'list', kind

    ListComp = GeneratorExp = comprehension

    def each(self, node):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and self.free(node.func.id):
            if node.func.id == 'range' and node.args and not node.keywords:
                for arg in node.args:
                    self.need(arg, 'int', 'bool')
                return 'int'
            if node.func.id == 'enumerate' and len(node.args) == 1 and not node.keywords:
                return 'int', self.each(node.args[0])
            if node.func.id == 'reversed' and len(node.args) == 1 and not node.keywords:
                return self.each(node.args[0])
        kind = self.of(node)
        if kind == 'str':
            return 'str'
        if isinstance(kind, tuple) and kind[1] is not None and kind[1] != 'any':
            return kind[1]
        raise Unknown

    def free(self, name):
        return not self.src.bound[name] and not self.src.bound['*'] and name not in self.env

    def bind(self, target, kind):
        if isinstance(target, ast.Name):
            if target.id.startswith('__'):
                raise Unknown
            if isinstance(kind, tuple) and kind[0] == 'int':
                raise Unknown
            self.env[target.id] = joined(self.env[target.id], kind) if target.id in self.env else kind
        elif isinstance(target, ast.Tuple) and isinstance(kind, tuple):
            if kind[0] == 'int':
                if len(target.elts) != 2:
                    raise Unknown
                kinds = ['int', kind[1]]
            else:
                kinds = [kind[1]] * len(target.elts)
            for part, each in zip(target.elts, kinds):
                if each is None or each == 'any':
                    raise Unknown
                self.bind(part, each)
        else:
            raise Unknown

    def Call(self, node):
        func = node.func
        if any(isinstance(a, ast.Starred) for a in node.args):
            raise Unknown
        if isinstance(func, ast.Name):
            if node.keywords or not self.free(func.id):
                raise Unknown
            if func.id == 'isinstance' and len(node.args) == 2:
                self.scalar(node.args[0])
                kinds = node.args[1].elts if isinstance(node.args[1], ast.Tuple) else [node.args[1]]
                if all(isinstance(k, ast.Name) and self.free(k.id) and
                       k.id in ('str', 'bytes', 'int', 'float', 'bool', 'list', 'tuple', 'dict') for k in kinds):
                    return 'bool'
                raise Unknown
            if func.id in ('sorted', 'list', 'tuple') and len(node.args) == 1:
                return 'tuple' if func.id == 'tuple' else 'list', self.each(node.args[0])
            if func.id in ('any', 'all') and len(node.args) == 1:
                self.each(node.args[0])
                return 'bool'
            if func.id == 'sum' and len(node.args) == 1:
                if self.each(node.args[0]) not in NUMBERS:
                    raise Unknown
                return 'int'
            if func.id not in CALLS or not node.args:
                raise Unknown
            # str(data, encoding, ...) can run a registered codec or error handler.
            if func.id == 'str' and len(node.args) != 1:
                raise Unknown
            if func.id == 'len':
                kind = self.of(node.args[0])
                if len(node.args) != 1 or kind not in ('str', 'bytes') and not isinstance(kind, tuple):
                    raise Unknown
                return 'int'
            for arg in node.args:
                if func.id in ('abs', 'min', 'max'):
                    self.need(arg, 'int', 'bool')
                else:
                    self.scalar(arg)
            return CALLS[func.id]
        if not isinstance(func, ast.Attribute):
            raise Unknown
        name, args = func.attr, node.args
        if named(func.value, 're') and 're' not in self.env and self.src.standard_re:
            # The compiled pattern stays in the module's own cache either way.
            if name not in MATCHERS or not args or not constant(args[0]) or type(args[0].value) is not str:
                raise Unknown
            for k in node.keywords:
                if k.arg != 'flags' or not text_flags(k.value):
                    raise Unknown
            rest = args[1:]
            if name not in ('sub', 'split') and len(rest) == 2 and text_flags(rest[1]):
                rest = rest[:1]
            return self.matcher(name, rest)
        kind = self.of(func.value)
        if node.keywords:
            raise Unknown
        if kind == 'pattern':
            return self.matcher(name, args)
        if kind == 'str':
            if name == 'join' and len(args) == 1:
                if self.each(args[0]) != 'str':
                    raise Unknown
                return 'str'
            if name in TEXT:
                for arg in args:
                    got = self.of(arg)
                    if got not in SCALARS and got != ('tuple', 'str'):
                        raise Unknown
                return TEXT[name]
        if kind == 'match' and name in MATCH and len(args) <= 1:
            for arg in args:
                self.scalar(arg)
            return MATCH[name]
        raise Unknown

    def matcher(self, name, args):
        # A callable replacement could do anything: only text is followed.
        if name not in MATCHERS or len(args) != (2 if name == 'sub' else 1):
            raise Unknown
        for arg in args:
            self.need(arg, 'str')
        return MATCHERS[name]

    def block(self, body):
        for stmt in body:
            self.run(stmt)

    def run(self, stmt):
        kind = type(stmt)
        if kind in (ast.Pass, ast.Break, ast.Continue):
            return
        if kind is ast.Return:
            kind = 'none' if stmt.value is None else self.of(stmt.value)
            # A tuple of plain values cannot be changed by whoever gets it. A list can.
            if kind not in SCALARS and not (isinstance(kind, tuple) and kind[0] == 'tuple' and kind[1] != 'any'):
                raise Unknown
            self.answers.append(kind)
        elif kind is ast.Assign and len(stmt.targets) == 1:
            value = self.of(stmt.value)
            # A second name for one list would hide what is appended to it.
            if isinstance(stmt.value, ast.Name) and isinstance(value, tuple):
                raise Unknown
            self.bind(stmt.targets[0], value)
        elif kind is ast.AugAssign and isinstance(stmt.target, ast.Name):
            as_load = ast.BinOp(ast.Name(stmt.target.id, ast.Load()), stmt.op, stmt.value)
            self.bind(stmt.target, self.of(as_load))
        elif kind is ast.If:
            self.truth(stmt.test)
            self.block(stmt.body)
            self.block(stmt.orelse)
        elif kind is ast.For:
            self.bind(stmt.target, self.each(stmt.iter))
            self.block(stmt.body)
            self.block(stmt.orelse)
        elif kind is ast.While:
            self.truth(stmt.test)
            self.block(stmt.body)
            self.block(stmt.orelse)
        elif kind is ast.Try:
            self.block(stmt.body)
            for handler in stmt.handlers:
                kinds = handler.type.elts if isinstance(handler.type, ast.Tuple) else [handler.type]
                if handler.name or not all(isinstance(k, ast.Name) and k.id in ERRORS and self.free(k.id)
                                           for k in kinds):
                    raise Unknown
                self.block(handler.body)
            self.block(stmt.orelse)
            self.block(stmt.finalbody)
        elif (kind is ast.Expr and isinstance(stmt.value, ast.Call) and isinstance(stmt.value.func, ast.Attribute) and
              isinstance(stmt.value.func.value, ast.Name) and stmt.value.func.attr == 'append' and
              len(stmt.value.args) == 1 and not stmt.value.keywords):
            name = stmt.value.func.value.id
            made = self.env.get(name)
            if not isinstance(made, tuple) or made[0] != 'list':
                raise Unknown
            self.env[name] = joined(made, ('list', self.scalar(stmt.value.args[0])))
        else:
            raise Unknown


def module_patterns(tree, bound, standard_re):
    # Names given one compiled pattern, once, at the top of the module. A plain value is left out: other
    # modules may set it, as a setting, and the answers kept so far would go on using the old one.
    found = {}
    if bound['*'] or bound['type']:
        return found
    for stmt in tree.body:
        if not (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1 and isinstance(stmt.targets[0], ast.Name)):
            continue
        name, value = stmt.targets[0].id, stmt.value
        if bound[name] != 1:
            continue
        if (standard_re and isinstance(value, ast.Call) and isinstance(value.func, ast.Attribute) and
              named(value.func.value, 're') and value.func.attr == 'compile' and value.args and
              constant(value.args[0]) and type(value.args[0].value) is str and
              all(text_flags(a) for a in value.args[1:]) and
              all(k.arg == 'flags' and text_flags(k.value) for k in value.keywords)):
            found[name] = 'pattern'
    return found


def memo_answer(helper, args, original, aliases, elements, always_tuple, private, step):
    # Keep a reference to the old argument when a cached result can be
    # that very object. Two keys may compare equal but be different objects.
    result = private('_fa_result')
    names = [name for name, kind in aliases]
    previous = [private('_fa_arg' + str(i)) for i in range(len(names))]
    unpack = ', '.join([result] + previous) + ' = ' + helper + args
    same = ' and '.join(a + ' is ' + b for a, b in zip(names, previous))
    if not elements:
        # Also check the reverse case: a caller may pass our last result
        # back as the new argument, e.g. lower(lower(text)).
        independent = ' and '.join(result + ' is not ' + a for a in names + previous)
        cached = ['return ' + original + args + ', ' + ', '.join(names)]
        hit = [unpack, 'if (' + same + ') or (' + independent + '):', step + 'return ' + result]
        return cached, hit

    # Check every tuple item once on a miss. Only compare exact builtins.
    # Equality here is conservative: later the item itself could be an input.
    fresh = '(*' + result + ',)'
    items = result
    if not always_tuple:
        is_tuple = 'type(' + result + ') is type(())'
        items += ' if ' + is_tuple + ' else (' + result + ',)'
        fresh += ' if ' + is_tuple + ' else ' + result
    if not aliases:
        return None, [unpack, 'return ' + fresh]
    item = private('_fa_item')
    possible = ' or '.join('(type(' + item + ') is ' + k + ' and ' + item + ' == ' + name + ')'
                           for name, k in aliases)
    cached = [result + ' = ' + original + args,
              'for ' + item + ' in ' + items + ':',
              step + 'if ' + possible + ':',
              step * 2 + 'return ' + result + ', ' + ', '.join(names),
              'return ' + result + ', ' + ', '.join(['None'] * len(names))]
    hit = [unpack, 'if ' + previous[0] + ' is None or (' + same + '):', step + 'return ' + fresh]
    return cached, hit


def memo(src, fn, target, refs, used):
    name = fn.name
    helper = '_fa_' + name
    if ('.' in target or src.dynamic_builtins or fn.decorator_list or getattr(fn, 'type_params', ()) or
            src.bound[name] != 1 or name in refs or helper in used or name.startswith('__') or
            helper == '_fa_functools' or '_fa_functools' in src.reserved or
            any(src.bound[k] for k in ('*', 'type', 'str', 'int', 'bool', '_fa_functools')) or src.bound['re'] > 1):
        return
    args = fn.args
    params = args.posonlyargs + args.args
    if not 1 <= len(params) <= 3 or args.vararg or args.kwarg or args.kwonlyargs:
        return
    if any(p.arg.startswith('__') or p.arg == 'type' or p.arg == helper for p in params):
        return
    documented = ast.get_docstring(fn, clean=False) is not None
    body = fn.body[1:] if documented else fn.body
    # Without a loop or a call there is nothing to save.
    if not body or not any(isinstance(n, (ast.Call, ast.For, ast.While, ast.ListComp, ast.GeneratorExp))
                           for stmt in body for n in ast.walk(stmt)):
        return
    defaults = [None] * (len(params) - len(args.defaults)) + list(args.defaults)
    choices = []
    for param, default in zip(params, defaults):
        kinds = ['str', 'int']
        if named(param.annotation, 'int') or named(param.annotation, 'bool'):
            kinds = [param.annotation.id]
        if default is not None:
            if not (isinstance(default, ast.Constant) and type(default.value) in (str, int, bool, type(None))):
                return
            kinds = ['none'] + kinds if default.value is None else [type(default.value).__name__]
        choices.append(kinds)
    for kinds in itertools.product(*choices):
        # A name can change its type in a loop: go over the body until nothing moves.
        typing = Typing(src, zip((p.arg for p in params), kinds))
        try:
            while True:
                before = dict(typing.env)
                typing.block(body)
                if typing.env == before:
                    break
        except Unknown:
            continue
        break
    else:
        return
    if not typing.answers:
        return
    # A cached result may refer to a particular argument, e.g. text.strip()
    # on clean text, or (url, None) when there is no query. Keep the actual
    # arguments alongside such answers. Nested tuples need a deeper check.
    elements = [k[1] for k in typing.answers if isinstance(k, tuple)]
    if any(isinstance(k, tuple) for k in elements):
        return
    returns = set(typing.answers + elements)
    aliases = [(p.arg, k) for p, k in zip(params, kinds)
               if k in ('str', 'int') and (k in returns or 'mix' in returns)]
    # A constant tuple can be shared across calls, even when assigned to a
    # local first. Rebuilding the outer tuple would lose that identity.
    if elements and any(isinstance(value, ast.Tuple) and not any(isinstance(c, ast.Name) for c in ast.walk(value))
                        for stmt in ast.walk(fn) if isinstance(stmt, (ast.Assign, ast.Return)) and stmt.value
                        for value in ast.walk(stmt.value)):
        return
    patterns = sorted(refs.intersection(src.patterns))
    if patterns and (src.bound['NameError'] or any(
            isinstance(s, ast.Assign) and s.lineno > fn.lineno and isinstance(s.targets[0], ast.Name)
            and s.targets[0].id in patterns for s in src.tree.body)):
        return
    first = body[0]
    step = src.step(fn, first)
    if src.start(first) <= src.start(fn) or src.lines[first.lineno - 1][:first.col_offset].strip():
        return
    names = ', '.join(p.arg for p in params)
    module = 'functools'
    lines = []
    if not any(isinstance(s, ast.Import) and s.lineno < fn.lineno and
               any(a.name == 'functools' and not a.asname for a in s.names) for s in src.tree.body) or (
                   src.bound['functools'] != 1):
        module = '_fa_functools'
        if not src.memo_imported:
            lines += ['import functools as _fa_functools', '', '']
    text = src.data[src.start(first):src.end(fn)].decode('utf-8')
    guard = ' and '.join(p.arg + ' is None' if k == 'none' else 'type(' + p.arg + ') is ' + k
                         for p, k in zip(params, kinds))
    newline = '\r\n' if src.lines[fn.lineno - 1].endswith(b'\r') else '\n'

    def private(label):
        # Reserve the helper of every other function, even if a later
        # selection in this batch is the one that will introduce it.
        while label in used or label[4:] in src.functions:
            label += '_'
        return label

    args = '(' + names + ')'
    original = helper + '.__wrapped__'
    cached = None
    hit = ['return ' + helper + args]
    if aliases:
        original = private('_fa_body_' + name)
        lines += ['def ' + original + args + ':', step + text, '', '']
    if aliases or elements:
        always_tuple = isinstance(body[-1], ast.Return) and len(elements) == len(typing.answers)
        cached, hit = memo_answer(helper, args, original, aliases, elements, always_tuple, private, step)
    lines += ['@' + module + '.lru_cache(maxsize=1024)', 'def ' + helper + args + ':']
    lines.extend(step + line for line in (cached or [text]))
    public = []
    if patterns:
        # Never hash or compare a replacement supplied by the caller. A
        # missing name may be unreachable in the original function.
        checks = []
        for i, pattern in enumerate(patterns):
            saved = helper + '._pattern' + str(i)
            lines.append(saved + ' = ' + pattern)
            checks.append(pattern + ' is ' + saved)
        same = private('_fa_unchanged')
        public += ['try:', step + same + ' = ' + ' and '.join(checks),
                   'except NameError:', step + same + ' = False']
        guard = same + ' and ' + guard
    lines += ['', '']
    public += ['if ' + guard + ':', *(step + line for line in hit), 'return ' + original + args]
    public = [public[0]] + [step + line for line in public[1:]]
    start = src.start(fn)
    if src.selecting == ('python-memo', fn.lineno):
        src.reserved.add(helper)
        if aliases:
            src.reserved.add(original)
        if module == '_fa_functools':
            src.memo_imported = True
    yield 'python-memo', fn.lineno, [
        (start, start, newline.join(lines).encode('utf-8') + newline.encode()),
        (src.start(first), src.end(fn), newline.join(public).encode('utf-8'))]
`;
