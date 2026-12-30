// re.match('...', text) looks its pattern up in the module's cache on every call. In a function that runs
// many times the compiled pattern can be a name of the module instead. Only the call changes: the text,
// the replacement and the count are passed on as they were written.
export const patternAnalyzer = String.raw`
# How many arguments come before the flags, the pattern included.
PATTERN_CALLS = {'match': 2, 'search': 2, 'fullmatch': 2, 'findall': 2, 'finditer': 2, 'sub': 3, 'subn': 3, 'split': 2}


def compiles(pattern, flags):
    # A wrong pattern fails, and an old spelling warns, at the call. It must not move to the import.
    import re, warnings
    def value(n):
        return getattr(re, n.attr) if isinstance(n, ast.Attribute) else value(n.left) | value(n.right)
    try:
        with warnings.catch_warnings():
            warnings.simplefilter('error')
            re.compile(pattern, 0 if flags is None else value(flags))
        return True
    except Exception:
        return False


def pattern_calls(src, fn, used):
    if not src.standard_re or '*' in used or src.dynamic_builtins:
        return
    # The names go right above the function, or above the class it is in, and need the module by then.
    home = next((s for s in src.tree.body if s.lineno <= fn.lineno <= s.end_lineno), None)
    if not isinstance(home, (ast.FunctionDef, ast.ClassDef)):
        return
    if not any(isinstance(s, ast.Import) and s.lineno < home.lineno and any(a.name == 're' and not a.asname for a in s.names)
               for s in src.tree.body):
        return
    calls, todo = [], list(fn.body)
    while todo:
        n = todo.pop()
        # Positions inside an f-string are not reliable in every version of Python.
        if isinstance(n, ast.JoinedStr) or type(n).__name__ == 'TemplateStr':
            continue
        todo.extend(ast.iter_child_nodes(n))
        if (isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and named(n.func.value, 're') and
                n.func.attr in PATTERN_CALLS and n.args and constant(n.args[0])):
            calls.append(n)
    calls.sort(key=src.start)
    names, lines, edits = {}, [], []
    for n in calls:
        flags = None
        rest = sorted(n.args[1:] + n.keywords, key=src.start)
        if not rest or any(isinstance(a, ast.Starred) or isinstance(a, ast.keyword) and a.arg in (None, 'pattern')
                           for a in rest):
            continue
        limit = PATTERN_CALLS[n.func.attr]
        if len(n.args) > limit:
            # A count given by position is on its way out of Python and warns: leave that call alone.
            if limit != 2 or n.func.attr == 'split' or len(n.args) != 3 or n.keywords:
                continue
            flags = n.args[2]
        for k in n.keywords:
            if k.arg == 'flags':
                flags = k
        written = flags.value if isinstance(flags, ast.keyword) else flags
        if written is not None and (rest[-1] is not flags or len(rest) < 2 or not text_flags(written)):
            continue
        pattern = n.args[0]
        if not compiles(pattern.value, written):
            continue
        gap = src.data[src.end(pattern):src.start(rest[0])]
        if src.data[src.start(n):src.start(pattern)].strip(b'( \t\r\n') != b're.' + n.func.attr.encode():
            continue
        if gap.strip(b' \t\r\n') != b',':
            continue
        if flags is not None:
            before = src.data[src.end(rest[-2]):src.start(flags)]
            if before.strip(b' \t\r\n') != b',':
                continue
        key = (type(pattern.value), pattern.value, None if written is None else src.segment(written))
        name = names.get(key)
        if name is None:
            count = 1
            while True:
                name = '_fa_pattern' + ('_' + str(count) if count > 1 else '')
                if name not in used and name not in names.values():
                    break
                count += 1
            names[key] = name
            made = src.segment(pattern) + ('' if written is None else ', ' + src.segment(written))
            lines.append(name + ' = re.compile(' + made + ')')
        edits.append((src.start(n), src.start(rest[0]), (name + '.' + n.func.attr + '(').encode('utf-8')))
        if flags is not None:
            edits.append((src.end(rest[-2]), src.end(flags), b''))
    if not edits:
        return
    first = min([home.lineno] + [d.lineno for d in home.decorator_list])
    newline = b'\r\n' if src.lines[first - 1].endswith(b'\r') else b'\n'
    at = src.offset[first - 1]
    above = b''.join(line.encode('utf-8') + newline for line in lines) + newline * 2
    if src.selecting == ('python-pattern', calls[0].lineno):
        src.reserved.update(names.values())
    yield 'python-pattern', calls[0].lineno, [(at, at, above)] + edits
`;
