// An alternation identifies only the first matching rule. Keep the actual
// call, Match object, callback, state transitions and generator in the loop.
export const dispatchAnalyzer = String.raw`
dispatch_code = r"""from operator import is_ as _fa_same
_fa_plans = []

def _fa_prepare(rules):
    match_type = type(re.compile('').match)
    allowed = int(re.I | re.M | re.S | re.U)
    parts = []
    size = 0
    for row in rules:
        if type(row) is not tuple or len(row) != 3:
            return
        bound = row[0]
        if (type(bound) is not match_type or bound.__name__ != 'match' or
                type(bound.__self__) is not re.Pattern):
            return
        regex = bound.__self__
        pattern = regex.pattern
        if type(pattern) is not str or regex.flags & ~allowed:
            return
        size += len(pattern)
        if size > 16000 or pattern.count('(') > 96:
            return
        if pattern.startswith('(?i)'):
            pattern = pattern[4:]
        # Group numbers shift. Skip references, conditionals and unusual flags.
        if re.search(r'\\[1-9gN]|\(\?[^:=!<>]|\[\[|&&|--|~~|\|\|', pattern):
            return
        flags = ('i' if regex.flags & re.I else '') + ('m' if regex.flags & re.M else '')
        flags += 's' if regex.flags & re.S else ''
        # A marker after the branch avoids carrying earlier capture slots
        # through backtracking. Leave escapes and character classes intact.
        if regex.groups:
            length = len(pattern)
            pattern = re.sub(r'\\[\s\S]|\[\^?\]?(?:\\[\s\S]|[^\]\\])*\]|\((?!\?)',
                lambda m: '(?:' if m[0] == '(' else m[0], pattern)
            if len(pattern) != length + 2 * regex.groups:
                return
        parts.append('(?' + flags + ':' + pattern + ')()')
    combined = re.compile('|'.join(parts))
    if combined.groups == len(parts):
        return rules, combined.match

def _fa_candidates(rules, text, pos):
    if (type(text) is not str or type(pos) is not int or
            not 1024 <= len(text) <= 65536 or not 0 <= pos <= len(text) or
            type(rules) is not list and type(rules) is not tuple or not 16 <= len(rules) <= 96):
        return rules
    for original, plan in _fa_plans:
        if original is rules:
            break
    else:
        if len(_fa_plans) >= 4:
            return rules
        try:
            plan = _fa_prepare(tuple(rules))
        except (re.error, ValueError, RecursionError, OverflowError):
            plan = None
        _fa_plans.append((rules, plan))
    if plan is None:
        return rules
    snapshot, match = plan
    # A callback or consumer can replace rules while the generator is suspended.
    if type(rules) is list and (len(rules) != len(snapshot) or
            not all(map(_fa_same, rules, snapshot))):
        return rules
    selected = match(text, pos)
    # Retry the last failure too, keeping the loop's final bindings on a miss.
    return (snapshot[selected.lastindex - 1 if selected else -1],)

"""


def dispatch(src, fn, nodes, used):
    loop = fn.body[-1]
    if not (isinstance(loop, ast.While) and isinstance(loop.test, ast.Constant) and
            loop.test.value == 1 and len(loop.body) == 1 and not loop.orelse):
        return
    rules = loop.body[0]
    if not (isinstance(rules, ast.For) and isinstance(rules.iter, ast.Name) and
            isinstance(rules.target, ast.Tuple) and len(rules.target.elts) == 3 and
            all(isinstance(n, ast.Name) for n in rules.target.elts) and len(rules.body) == 2):
        return
    if (not src.standard_re or src.dynamic_builtins or fn.decorator_list or getattr(fn, 'type_params', ()) or
            not any(isinstance(n, ast.Import) and n.lineno < fn.lineno and
                    any(a.name == 're' for a in n.names) for n in src.tree.body) or
            src.bound.keys() & {'*', 'all', 'map', 'type', 'int', 'str', 'len', 'list',
                                'tuple', 'ValueError', 'RecursionError', 'OverflowError'} or
            used & {'_fa_same', '_fa_plans', '_fa_prepare', '_fa_candidates', 'locals', 'vars'}):
        return
    unsupported = (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.Nonlocal,
                   ast.Global, ast.NamedExpr)
    if any(isinstance(n, ast.Name) and isinstance(n.ctx, ast.Del) or
           isinstance(n, unsupported) or isinstance(n, ast.Attribute) and
           n.attr in ('f_locals', '_getframe', 'currentframe', 'gi_frame') for n in nodes[1:]):
        return

    def assignment(n):
        return isinstance(n, ast.Assign) and len(n.targets) == 1 and isinstance(n.targets[0], ast.Name)

    test, hit = rules.body
    if not (assignment(test) and isinstance(test.value, ast.Call) and
            named(test.value.func, rules.target.elts[0].id) and not test.value.keywords and
            len(test.value.args) == 2 and all(isinstance(a, ast.Name) for a in test.value.args) and
            isinstance(hit, ast.If) and named(hit.test, test.targets[0].id) and
            not hit.orelse and isinstance(hit.body[-1], ast.Break) and
            not any(isinstance(n, ast.Continue) for n in ast.walk(hit))):
        return
    text, pos = (a.id for a in test.value.args)
    match = test.targets[0].id
    names = {match, *(n.id for n in rules.target.elts)}
    prefix = fn.body[1:-1] if ast.get_docstring(fn) is not None else fn.body[:-1]
    args = {a.arg for a in fn.args.posonlyargs + fn.args.args + fn.args.kwonlyargs}
    bound = collections.Counter(bindings(nodes))
    if (len(names | {text, pos, rules.iter.id}) != 7 or
            any(bound[name] != 1 for name in names | {text}) or text not in args or
            any(isinstance(n, ast.ExceptHandler) and n.name == pos for n in nodes) or
            not all(assignment(s) for s in prefix) or
            rules.iter.id not in args | {s.targets[0].id for s in prefix} or
            not any(named(s.targets[0], pos) and isinstance(s.value, ast.Constant) and
                    s.value.value == 0 for s in prefix)):
        return
    if not any(assignment(s) and named(s.targets[0], pos) and isinstance(s.value, ast.Call) and
               isinstance(s.value.func, ast.Attribute) and named(s.value.func.value, match) and
               s.value.func.attr == 'end' and not s.value.args and not s.value.keywords for s in hit.body):
        return
    step = src.step(loop, rules)
    lines = [step * ((len(s) - len(s.lstrip())) // 4) + s.lstrip() for s in dispatch_code.splitlines()]
    call = '_fa_candidates(' + ', '.join(src.segment(n) for n in (rules.iter, *test.value.args)) + ')'
    yield 'python-regex-dispatch', test.value.lineno, [src.before(loop, lines), src.replace(rules.iter, call)]
`;
