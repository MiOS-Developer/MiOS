#!/usr/bin/env python3
# AI-hint: Boundary test for task_2494: an AST pass over every agent-pipe module asserts each module-level name is defined before import-time code uses it, so a relocated function cannot reintroduce a name error.
# AI-related: usr/lib/mios/agent-pipe/, usr/share/mios/mios.toml [drift.name_order]
"""Use-before-definition check for the agent-pipe (stdlib only).

Import alone misses conditional paths, so the AST pass walks module-level
statements in source order, tracking bound names, and flags any name that
import-time code (top-level statements, decorators, defaults, annotations
that are evaluated, class bodies, comprehensions) loads before it is bound.
"""
import ast
import builtins
import os
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
BUILTINS = set(dir(builtins)) | {"__file__", "__name__", "__doc__", "__spec__", "__path__", "__package__", "__builtins__", "__loader__"}


def _targets(node, out):
    for n in ast.walk(node):
        if isinstance(n, ast.Name) and isinstance(n.ctx, (ast.Store, ast.Del)):
            out.add(n.id)


class _Eager(ast.NodeVisitor):
    """Collect Name loads executed at import time, with the order-sensitive bindings."""

    def __init__(self, defined, bad):
        self.defined, self.bad = defined, bad
        self.local = [set()]

    def load(self, name, line):
        if name in BUILTINS or name in self.defined or any(name in l for l in self.local):
            return
        self.bad.append((name, line))

    def visit_Name(self, n):
        if isinstance(n.ctx, ast.Load):
            self.load(n.id, n.lineno)

    def visit_Lambda(self, n):
        for d in n.args.defaults + [d for d in n.args.kw_defaults if d]:
            self.visit(d)

    def visit_FunctionDef(self, n):
        for d in n.decorator_list + n.args.defaults + [d for d in n.args.kw_defaults if d]:
            self.visit(d)

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_ClassDef(self, n):
        for x in n.decorator_list + n.bases + [k.value for k in n.keywords]:
            self.visit(x)
        self.local.append(set())
        for st in n.body:
            self.visit(st)
            bound(st, self.local[-1])
        self.local.pop()

    def _comp(self, n):
        inner = set()
        for g in n.generators:
            self.visit(g.iter) if not inner else None
            _targets(g.target, inner)
        self.local.append(inner)
        for g in n.generators[1:]:
            self.visit(g.iter)
        for g in n.generators:
            for c in g.ifs:
                self.visit(c)
        for e in ([n.key, n.value] if isinstance(n, ast.DictComp) else [n.elt]):
            self.visit(e)
        self.local.pop()

    visit_ListComp = visit_SetComp = visit_DictComp = visit_GeneratorExp = _comp


def bound(st, out):
    """Names a module/class-level statement binds (nested branches included)."""
    for n in ast.walk(st):
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            out.add(n.name)
        elif isinstance(n, ast.Name) and isinstance(n.ctx, (ast.Store, ast.Del)):
            out.add(n.id)
        elif isinstance(n, (ast.Import, ast.ImportFrom)):
            for a in n.names:
                out.add((a.asname or a.name).split(".")[0])
        elif isinstance(n, ast.ExceptHandler) and n.name:
            out.add(n.name)
        elif isinstance(n, (ast.MatchAs, ast.MatchStar)) and n.name:
            out.add(n.name)
        elif isinstance(n, ast.Global):
            out.update(n.names)


def find_use_before_def(source):
    """Return [(name, line)] loaded at import time before any binding."""
    tree = ast.parse(source)
    if any(isinstance(n, ast.ImportFrom) and any(a.name == "*" for a in n.names) for n in ast.walk(tree)):
        return []
    defined, bad = set(), []
    _run(tree.body, _Eager(defined, bad), defined)
    return bad


def _run(stmts, eager, defined):
    """Execute statements in source order; branches are walked in order too."""
    for st in stmts:
        if isinstance(st, (ast.If, ast.While)):
            eager.visit(st.test)
        elif isinstance(st, (ast.For, ast.AsyncFor)):
            eager.visit(st.iter)
            _targets(st.target, defined)
        elif isinstance(st, (ast.With, ast.AsyncWith)):
            for it in st.items:
                eager.visit(it.context_expr)
                if it.optional_vars:
                    _targets(it.optional_vars, defined)
        elif not isinstance(st, ast.Try):
            eager.visit(st)
            bound(st, defined)
            continue
        _run(getattr(st, "body", []), eager, defined)
        for h in getattr(st, "handlers", []):
            if h.type:
                eager.visit(h.type)
            if h.name:
                defined.add(h.name)
            _run(h.body, eager, defined)
        _run(getattr(st, "orelse", []), eager, defined)
        _run(getattr(st, "finalbody", []), eager, defined)


def _cfg():
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
        return tomllib.load(f)["drift"]["name_order"]


def _modules():
    cfg = _cfg()
    for r in cfg["roots"]:
        for d, dirs, files in os.walk(os.path.join(ROOT, r)):
            dirs[:] = [x for x in dirs if x not in cfg["exclude_dirs"]]
            for fn in files:
                if fn.endswith(".py"):
                    yield os.path.join(d, fn)


class UseBeforeDefinition(unittest.TestCase):
    def test_agent_pipe_has_none(self):
        mods = list(_modules())
        self.assertGreater(len(mods), 50)
        found = {}
        for p in mods:
            with open(p, encoding="utf-8") as f:
                bad = find_use_before_def(f.read())
            if bad:
                found[os.path.relpath(p, ROOT)] = bad
        self.assertEqual(found, {})

    def test_relocated_function_is_flagged(self):
        src = "X = helper()\n\ndef helper():\n    return 1\n"
        self.assertEqual(find_use_before_def(src), [("helper", 1)])

    def test_conditional_path_is_flagged(self):
        src = "import os\nif os.name:\n    Y = later\nlater = 1\n"
        self.assertEqual(find_use_before_def(src), [("later", 3)])

    def test_decorator_default_and_class_base_flagged(self):
        src = "@deco\ndef f(a=D): pass\nclass C(Base): pass\ndeco = D = Base = 1\n"
        self.assertEqual({n for n, _ in find_use_before_def(src)}, {"deco", "D", "Base"})

    def test_correct_order_and_late_binding_pass(self):
        src = ("def helper():\n    return later\n\nlater = 1\nX = helper()\n"
               "class C:\n    a = 1\n    b = a + 1\nZ = [i for i in range(3) if i]\n"
               "try:\n    import json\nexcept ImportError:\n    json = None\n")
        self.assertEqual(find_use_before_def(src), [])


if __name__ == "__main__":
    unittest.main()
