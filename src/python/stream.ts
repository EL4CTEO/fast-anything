// sum([f(x) for x in rows]) builds a list only to read it once. A generator hands the values over one
// by one. The list was complete before the call began, so this is only the same where nothing in between
// can be noticed: every value has a known built-in type and the call itself cannot fail on it.
export const streamAnalyzer = String.raw`
CONSUMERS = frozenset(('sum', 'min', 'max', 'any', 'all'))
READERS = CONSUMERS | {'len', 'sorted', 'enumerate', 'reversed'}


class Pending(Exception):
    pass


class Flow(Typing):
    # The types of the local names of a whole function, whatever the order its statements run in.
    def __init__(self, src, fn):
        super().__init__(src, ())
        # Imports, exception aliases and match captures also bind names,
        # without an ast.Name store that settle() can follow.
        self.unknown = set(bindings(n for n in ast.walk(fn) if not isinstance(n, ast.Name)))
        self.local = {n.id for n in ast.walk(fn) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)}
        self.parent = {c: n for n in ast.walk(fn) for c in ast.iter_child_nodes(n)}
        self.eager = None
        self.settle(fn)

    def GeneratorExp(self, node):
        # Typing models comprehensions by element type. A generator is
        # single-use and pulling another element may execute arbitrary code.
        raise Unknown

    def Name(self, node):
        if node.id in self.unknown:
            raise Unknown
        if node.id in self.local and node.id not in self.env:
            raise Pending
        return super().Name(node)

    def free(self, name):
        return super().free(name) and name not in self.local and name not in self.unknown

    def each(self, node):
        # The outer iterable is evaluated eagerly. Inside a generator, a
        # range argument that raises StopIteration would become RuntimeError.
        if ((self.eager is None or node is self.eager) and isinstance(node, ast.Call) and
                named(node.func, 'range') and self.free('range')):
            return 'int'
        return super().each(node)

    def Call(self, node):
        if (isinstance(node.func, ast.Name) and node.func.id in ('min', 'max') and self.free(node.func.id) and
                len(node.args) == 1 and not node.keywords):
            kind = self.each(node.args[0])
            if kind not in ('int', 'str'):
                raise Unknown
            return kind
        return super().Call(node)

    def settle(self, fn):
        steps, seen = [], set()
        for n in ast.walk(fn):
            if isinstance(n, ast.Assign) and len(n.targets) == 1 and isinstance(n.targets[0], ast.Name):
                seen.add(n.targets[0])
                steps.append((n.targets[0].id, n.value, self.of))
            elif isinstance(n, ast.AugAssign) and isinstance(n.target, ast.Name):
                seen.add(n.target)
                steps.append((n.target.id, ast.BinOp(ast.Name(n.target.id, ast.Load()), n.op, n.value), self.of))
            elif isinstance(n, ast.For) and isinstance(n.target, ast.Name):
                seen.add(n.target)
                steps.append((n.target.id, n.iter, self.each))
            elif isinstance(n, ast.comprehension):
                seen.update(t for t in ast.walk(n.target) if isinstance(t, ast.Name))
            elif self.appends(n):
                steps.append((n.func.value.id, ast.List([n.args[0]], ast.Load()), self.of))
        # A name bound in any other way could be anything.
        self.unknown |= {n.id for n in ast.walk(fn)
                         if isinstance(n, ast.Name) and not isinstance(n.ctx, ast.Load) and n not in seen}
        moved = True
        while moved:
            moved, waiting = False, False
            for name, value, of in steps:
                if name in self.unknown:
                    continue
                before = self.env.get(name)
                try:
                    kind = of(value)
                    now = kind if before is None else joined(before, kind)
                except Pending:
                    waiting = True
                    continue
                except Unknown:
                    now = None
                if now is None:
                    self.unknown.add(name)
                    self.env.pop(name, None)
                    moved = True
                elif now != before:
                    self.env[name] = now
                    moved = True
        if waiting:
            raise Unknown
        shared = {n.id for n in ast.walk(fn) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load) and
                  isinstance(self.env.get(n.id), tuple) and self.env[n.id][0] == 'list' and not self.read(n)}
        # Something else holds this list and may put other things in it.
        if shared:
            raise Unknown

    def appends(self, n):
        return (isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == 'append' and
                isinstance(n.func.value, ast.Name) and len(n.args) == 1 and not n.keywords and
                isinstance(self.parent.get(n), ast.Expr))

    def read(self, name):
        up = self.parent[name]
        if isinstance(up, (ast.comprehension, ast.For)):
            return up.iter is name
        if isinstance(up, ast.Subscript):
            return isinstance(up.ctx, ast.Load)
        if isinstance(up, ast.Attribute):
            return self.appends(self.parent.get(up))
        return (isinstance(up, ast.Return) or isinstance(up, ast.Call) and isinstance(up.func, ast.Name) and
                up.func.id in READERS and self.free(up.func.id))

    def calm(self, node, initialized):
        # Whether an expression of known types can never fail.
        kind = type(node)
        if kind is ast.Name:
            return node.id in initialized
        if kind is ast.Constant:
            return True
        if kind is ast.BoolOp:
            return all(self.calm(v, initialized) for v in node.values)
        if kind is ast.UnaryOp:
            return self.calm(node.operand, initialized)
        if kind is ast.BinOp:
            both = {self.of(node.left), self.of(node.right)}
            fine = type(node.op) in (ast.Add, ast.Sub, ast.Mult) and both <= NUMBERS
            return fine and self.calm(node.left, initialized) and self.calm(node.right, initialized)
        if kind is ast.Compare:
            parts = [node.left] + node.comparators
            kinds = {self.of(p) for p in parts}
            same = kinds <= NUMBERS or kinds == {'str'}
            return (all(isinstance(op, (ast.Eq, ast.NotEq)) or same and isinstance(op, (ast.Lt, ast.LtE, ast.Gt, ast.GtE))
                        for op in node.ops) and all(self.calm(p, initialized) for p in parts))
        if kind is ast.Call:
            return named(node.func, 'len') and all(self.calm(a, initialized) for a in node.args)
        return False


def streams(src, fn, nodes):
    if src.dynamic_builtins or src.bound['*']:
        return
    found = [n for n in nodes if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and
             n.func.id in CONSUMERS and n.args and isinstance(n.args[0], ast.ListComp) and not n.keywords]
    scopes = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda, ast.Global, ast.Nonlocal, ast.Await)
    if not found or any(isinstance(n, scopes) for n in nodes if n is not fn):
        return
    try:
        flow = Flow(src, fn)
    except (Unknown, Pending):
        return
    for call in sorted(found, key=src.start):
        name, comp = call.func.id, call.args[0]
        if not flow.free(name):
            continue
        if len(call.args) > 1 and not (name == 'sum' and len(call.args) == 2 and
                                       isinstance(call.args[1], ast.Constant) and type(call.args[1].value) is int):
            continue
        flow.eager = comp.generators[0].iter
        outside = dict(flow.env)
        try:
            kind = flow.of(comp)[1]
            if name == 'sum' and kind not in NUMBERS or name in ('min', 'max') and kind not in ('int', 'str'):
                continue
            if name in ('any', 'all'):
                # These stop early: a value that would have failed later is then never worked out.
                loop = comp.generators[0]
                # Whole-function type inference cannot prove that a conditional
                # assignment ran. Skipping a later read could hide an unbound local.
                initialized = {s.targets[0].id for s in fn.body if isinstance(s, ast.Assign) and
                               len(s.targets) == 1 and isinstance(s.targets[0], ast.Name) and
                               s.end_lineno < call.lineno}
                initialized.update(bindings(ast.walk(loop.target)))
                flow.bind(loop.target, flow.each(loop.iter))
                if not all(flow.calm(n, initialized) for n in loop.ifs + [comp.elt]):
                    continue
        except (Unknown, Pending):
            continue
        finally:
            flow.env = outside
        start, end = src.start(comp), src.end(comp)
        alone = src.data[end:src.end(call)].strip() == b')'
        yield 'python-stream', call.lineno, [(start, start + 1, b'' if alone else b'('),
                                             (end - 1, end, b'' if alone else b')')]
`;
