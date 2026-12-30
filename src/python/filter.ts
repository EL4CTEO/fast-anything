// Preserve the original loop/comprehension. Only the membership operand
// changes, with a guarded index over exact scalar inputs.
export const filterAnalyzer = String.raw`
def parameter_filter(src, fn, used):
    if (src.dynamic_builtins or fn.decorator_list or getattr(fn, 'type_params', ()) or
            used.intersection({'_fa_index', '_fa_value'}) or
            any(name in src.bound for name in ('*', 'type', 'str', 'int', 'list', 'tuple', 'set', 'all'))):
        return
    body = fn.body[1:] if ast.get_docstring(fn) is not None else fn.body
    params = {a.arg for a in fn.args.posonlyargs + fn.args.args + fn.args.kwonlyargs}
    if len(body) == 1 and isinstance(body[0], ast.Return):
        before = body[0]
        comp = before.value
        if not (isinstance(comp, ast.ListComp) and len(comp.generators) == 1):
            return
        loop = comp.generators[0]
        if (loop.is_async or len(loop.ifs) != 1 or not isinstance(loop.target, ast.Name) or
                not named(comp.elt, loop.target.id)):
            return
        test = loop.ifs[0]
    elif len(body) == 3:
        first, loop, last = body
        if isinstance(first, ast.Assign) and len(first.targets) == 1:
            result = first.targets[0]
        elif isinstance(first, ast.AnnAssign):
            result = first.target
        else:
            return
        if not (isinstance(result, ast.Name) and result.id not in params and
                not result.id.startswith('__') and
                isinstance(first.value, ast.List) and not first.value.elts and
                isinstance(last, ast.Return) and named(last.value, result.id) and
                isinstance(loop, ast.For) and isinstance(loop.target, ast.Name) and
                loop.target.id != result.id and len(loop.body) == 1 and not loop.orelse):
            return
        cond = loop.body[0]
        if not (isinstance(cond, ast.If) and not cond.orelse and len(cond.body) == 1 and
                isinstance(cond.body[0], ast.Expr)):
            return
        call = cond.body[0].value
        if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute) and
                named(call.func.value, result.id) and call.func.attr == 'append' and
                len(call.args) == 1 and named(call.args[0], loop.target.id) and not call.keywords):
            return
        before, test = loop, cond.test
    else:
        return
    if not (isinstance(test, ast.Compare) and named(test.left, loop.target.id) and
            len(test.ops) == 1 and isinstance(test.ops[0], (ast.In, ast.NotIn))):
        return
    queries, table = loop.iter, test.comparators[0]
    if (not isinstance(queries, ast.Name) or not isinstance(table, ast.Name) or
            queries.id not in params or table.id not in params or queries.id == table.id or
            loop.target.id in params or any(n.id.startswith('__') for n in (queries, table, loop.target))):
        return
    # Checking the probes too prevents callbacks from mutating a borrowed
    # list after indexing. Preserve original comparison for every other case.
    left, right = src.segment(queries), src.segment(table)
    scalar_test = 'all(' + scalar('_fa_value') + ' for _fa_value in '
    guard = [
        '_fa_index = (',
        '    set(' + right + ')',
        '    if (type(' + left + ') is list or type(' + left + ') is tuple)',
        '    and (type(' + right + ') is list or type(' + right + ') is tuple)',
        '    and ' + scalar_test + left + ')',
        '    and ' + scalar_test + right + ')',
        '    else ' + right,
        ')',
    ]
    yield 'python-filter', test.lineno, [src.before(before, guard), src.replace(table, '_fa_index')]
`;
