// A lazy dot checks the following delimiter after every character. A negated
// class can scan straight to it, but only if an initial delimiter character
// always suffices for a match. Keep the original pattern object available.
export const delimiterAnalyzer = String.raw`
def delimited_pattern(pattern):
    if type(pattern) is not str or len(pattern) > 160:
        return
    # Allow a capture around the payload or around the whole token.
    offset = 1 if pattern.startswith('(') else 0
    if not pattern.startswith('.*?', offset):
        return
    suffix = pattern[offset + 3:]
    if offset:
        if suffix.startswith(')'):
            suffix = suffix[1:]
        elif suffix.endswith(')'):
            suffix = suffix[:-1]
        else:
            return
    if suffix.startswith('(?:') and suffix.endswith(')'):
        stops = suffix[3:-1].split('|')
    else:
        stops = [suffix]
    escapes = {r'\r': '\r', r'\n': '\n', r'\t': '\t', r'\r\n': '\r\n'}
    stops = {escapes.get(c, c) for c in stops}
    if '\r\n' in stops:
        # Without a bare CR alternative a CR inside the payload could be skipped.
        if '\r' not in stops:
            return
        stops.remove('\r\n')
    stops.discard('$')
    if not stops or any(len(c) != 1 or c in r'\.*+?()[]{}^$|' or ord(c) > 127 for c in stops):
        return
    # A default dot never matches LF, even for delimiters other than LF.
    excluded = ''.join({'\n': r'\n', '\r': r'\r', '\t': r'\t'}.get(c, r'\x%02x' % ord(c))
                       for c in sorted(stops | {'\n'}))
    return pattern[:offset] + '[^' + excluded + ']*' + pattern[offset + 3:]


def scanner_literal(src, fn, loop, name):
    def assigned(n):
        return isinstance(n, ast.Assign) and len(n.targets) == 1 and named(n.targets[0], name)
    if src.standard_re and src.bound[name] == 1 and not src.bound['*']:
        # A regular module-level or local compiled pattern.
        values = [s.value for s in src.tree.body + fn.body if assigned(s) and s.lineno < loop.lineno]
    else:
        # A module may lazily initialise a global on first use. The import
        # here is local, so a preceding wildcard import cannot supply re.
        if (src.bound[name] != 2 or src.bound['re'] != 1 or
                not any(assigned(s) and isinstance(s.value, ast.Constant) and s.value.value is None
                        for s in src.tree.body) or
                not any(isinstance(s, ast.Global) and name in s.names for s in fn.body)):
            return
        values = []
        for s in fn.body:
            if not (isinstance(s, ast.If) and s.lineno < loop.lineno and not s.orelse and len(s.body) == 2 and
                    isinstance(s.test, ast.Compare) and named(s.test.left, name) and len(s.test.ops) == 1 and
                    isinstance(s.test.ops[0], ast.Is) and isinstance(s.test.comparators[0], ast.Constant) and
                    s.test.comparators[0].value is None and isinstance(s.body[0], ast.Import) and
                    len(s.body[0].names) == 1 and s.body[0].names[0].name == 're' and
                    not s.body[0].names[0].asname and assigned(s.body[1])):
                continue
            values.append(s.body[1].value)
    if len(values) != 1:
        return
    call = values[0]
    if (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
            named(call.func.value, 're') and call.func.attr == 'compile' and
            len(call.args) == 1 and not call.keywords and isinstance(call.args[0], ast.Constant)):
        return call.args[0].value


def delimited_scans(src, fn, nodes, used):
    if not any(isinstance(n, ast.Attribute) and n.attr == 'finditer' for n in nodes):
        return
    helpers = {'_fa_builtins', '_fa_re', '_fa_scanner'}
    if (src.dynamic_builtins or fn.decorator_list or getattr(fn, 'type_params', ()) or helpers & used or
            any(isinstance(n, (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.Nonlocal))
                or isinstance(n, ast.Name) and n.id in ('locals', 'vars', 'exec', 'eval', 'globals')
                or isinstance(n, ast.Attribute) and n.attr in ('f_locals', '_getframe', 'currentframe', 'gi_frame')
                for n in nodes[1:])):
        return
    declared = {name for n in nodes if isinstance(n, ast.Global) for name in n.names}
    if helpers & declared:
        return
    for loop in fn.body:
        if not isinstance(loop, ast.For):
            continue
        target, call = loop.target, loop.iter
        numbered = isinstance(call, ast.Call) and named(call.func, 'enumerate')
        if numbered:
            if (src.bound['enumerate'] or call.keywords or len(call.args) not in (1, 2) or
                    len(call.args) == 2 and not isinstance(call.args[1], ast.Constant) or
                    not isinstance(target, ast.Tuple) or len(target.elts) != 2):
                continue
            target, call = target.elts[1], call.args[0]
        if not (isinstance(target, ast.Name) and target.id not in declared and
                isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
                call.func.attr == 'finditer' and isinstance(call.func.value, ast.Name) and
                len(call.args) == 1 and isinstance(call.args[0], ast.Name) and not call.keywords):
            continue
        matcher = call.func.value
        pattern = scanner_literal(src, fn, loop, matcher.id)
        fast = delimited_pattern(pattern)
        if not fast:
            continue
        # The Match itself must not escape: its .re is observable. Only
        # group text and offsets may be read, through ordinary local names.
        reads = {n for n in nodes if named(n, target.id) and n is not target}
        safe = {n.value for n in nodes if isinstance(n, ast.Subscript) and isinstance(n.ctx, ast.Load)
                and named(n.value, target.id) and isinstance(n.slice, ast.Constant) and type(n.slice.value) is int}
        safe.update(n.func.value for n in nodes if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute)
                    and named(n.func.value, target.id) and n.func.attr in ('group', 'start', 'end', 'span')
                    and not n.keywords and all(isinstance(a, ast.Constant) and type(a.value) is int for a in n.args))
        if not reads or reads != safe:
            continue
        step = src.step(loop, loop.body[0])
        guard = [
            'import builtins as _fa_builtins',
            'import re as _fa_re',
            '_fa_scanner = ' + src.segment(matcher),
            'if (_fa_builtins.type(_fa_scanner) is _fa_re.Pattern',
            '    and _fa_builtins.type(_fa_scanner.pattern) is _fa_builtins.str',
            '    and _fa_scanner.pattern == ' + repr(pattern),
            *(['    and enumerate is _fa_builtins.enumerate'] if numbered else []),
            '    and _fa_scanner.flags == _fa_re.UNICODE):',
            step + '_fa_scanner = _fa_re.compile(' + repr(fast) + ')',
        ]
        yield 'python-delimited-scan', call.lineno, [src.before(loop, guard), src.replace(matcher, '_fa_scanner')]
`;
