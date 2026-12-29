// Parsed by the same isolated standard-library analyzer as the other Python
// rules. Groups rows by a key once instead of rescanning for every parent.
export const groupAnalyzer = String.raw`
def group_join(src, fn, used):
    # Only exact lists or tuples of exact dicts with exact str or int keys
    # take the index. Bool, float, None, missing keys and custom values keep
    # the original nested loop, so its equality and errors are unchanged.
    if (src.dynamic_builtins or fn.decorator_list or getattr(fn, 'type_params', ()) or
            used.intersection({'_fa_index', '_fa_row'}) or
            any(name in src.bound for name in ('*', 'type', 'list', 'tuple', 'all'))):
        return
    body = fn.body[1:] if ast.get_docstring(fn) is not None else fn.body
    if len(body) != 3:
        return
    first, loop, last = body
    if not (isinstance(first, ast.Assign) and len(first.targets) == 1 and
            isinstance(first.targets[0], ast.Name) and isinstance(first.value, ast.List) and
            not first.value.elts and isinstance(loop, ast.For) and
            isinstance(loop.target, ast.Name) and isinstance(loop.iter, ast.Name) and
            len(loop.body) == 3 and not loop.orelse and
            isinstance(last, ast.Return) and named(last.value, first.targets[0].id)):
        return
    result, parent, parents = first.targets[0].id, loop.target.id, loop.iter.id
    made, inner, append = loop.body
    if not (isinstance(made, ast.Assign) and len(made.targets) == 1 and
            isinstance(made.targets[0], ast.Name) and isinstance(made.value, ast.List) and
            not made.value.elts and isinstance(inner, ast.For) and
            isinstance(inner.target, ast.Name) and isinstance(inner.iter, ast.Name) and
            len(inner.body) == 1 and not inner.orelse):
        return
    matches, row, rows = made.targets[0].id, inner.target.id, inner.iter.id
    params = {a.arg for a in ast.walk(fn.args) if isinstance(a, ast.arg)}
    if (parents not in params or rows not in params or
            len({result, parent, parents, matches, row, rows}) != 6 or
            {result, parent, matches, row}.intersection(params) or
            any(name.startswith('__') for name in (result, parent, parents, matches, row, rows))):
        return
    if not (isinstance(append, ast.Expr) and isinstance(append.value, ast.Call) and
            isinstance(append.value.func, ast.Attribute) and
            named(append.value.func.value, result) and append.value.func.attr == 'append' and
            len(append.value.args) == 1 and named(append.value.args[0], matches) and
            not append.value.keywords):
        return
    cond = inner.body[0]
    if not (isinstance(cond, ast.If) and not cond.orelse and len(cond.body) == 1 and
            isinstance(cond.test, ast.Compare) and len(cond.test.ops) == 1 and
            isinstance(cond.test.ops[0], ast.Eq) and isinstance(cond.body[0], ast.Expr)):
        return
    call = cond.body[0].value
    if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
            named(call.func.value, matches) and call.func.attr == 'append' and
            len(call.args) == 1 and named(call.args[0], row) and not call.keywords):
        return

    def key(node, name):
        if not (isinstance(node, ast.Subscript) and named(node.value, name)):
            return
        part = node.slice
        if type(part).__name__ == 'Index':  # Python 3.8
            part = part.value
        if isinstance(part, ast.Constant) and type(part.value) in (str, int):
            return src.segment(part)

    parent_key = key(cond.test.left, parent) or key(cond.test.comparators[0], parent)
    row_key = key(cond.test.left, row) or key(cond.test.comparators[0], row)
    if not parent_key or not row_key or key(cond.test.left, parent) == key(cond.test.left, row):
        return
    step = src.step(fn, first)

    def guard(values, column):
        scalar = ('(type(_fa_row.get(' + column + ')) is str or '
                  'type(_fa_row.get(' + column + ')) is int)')
        return ('(type(' + values + ') is list or type(' + values + ') is tuple) and all('
                'type(_fa_row) is dict and ' + scalar + ' for _fa_row in ' + values + ')')

    lines = [
        'if ' + guard(parents, parent_key) + ' and ' + guard(rows, row_key) + ':',
        step + '_fa_index = {}',
        step + 'for _fa_row in ' + rows + ':',
        step + step + '_fa_index.setdefault(_fa_row[' + row_key + '], []).append(_fa_row)',
        step + 'return [list(_fa_index.get(_fa_row[' + parent_key + '], []))'
        ' for _fa_row in ' + parents + ']',
    ]
    yield 'python-group-join', inner.lineno, [src.before(first, lines)]
`;
