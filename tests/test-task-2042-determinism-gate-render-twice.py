#!/usr/bin/env python3
"""Determinism gate (task 2042): the dotfiles projection is a pure function of the SSOT.

Runs `mios-dotfiles-render render` once per [[determinism.matrix]] row (TZ, LANG, hash
seed) in fresh scratch roots and byte-compares every rendered tree; a static rule forbids
clock, locale and ambient-env reads on the derive path except the apply-only backup
stamp. The matrix and rule parameters come from mios.toml [determinism]."""
import ast
import importlib.machinery
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as _fh:
    CFG = tomllib.load(_fh).get("determinism")

CLOCK_ATTRS = {"now", "utcnow", "today", "time", "time_ns", "monotonic", "perf_counter",
               "localtime", "gmtime", "strftime", "ctime", "asctime", "tzset"}


def _tree(root, rels):
    out = {}
    for rel in rels:
        p = os.path.join(root, rel)
        if os.path.isfile(p):
            with open(p, "rb") as fh:
                out[rel] = fh.read()
    return out


def _surface_paths():
    """(template, committed artifact) rel paths of every registered surface, read from the tool."""
    os.environ["MIOS_THEME_ROOT"] = ROOT
    sys.path.insert(0, os.path.join(ROOT, os.path.dirname(CFG["render_tool"])))
    ld = importlib.machinery.SourceFileLoader("_dfr", os.path.join(ROOT, CFG["render_tool"]))
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("_dfr", ld))
    ld.exec_module(mod)
    return sorted({p for su in mod.SURFACES.values() for p in (su.template, mod._committed_path(su))})


def make_scratch(base, name, surfaces, tool_src=None):
    """A private copy of just what the renderer reads, so render never touches the worktree."""
    dst = os.path.join(base, name)
    files = [CFG["render_tool"], "usr/share/mios/mios.toml", "usr/share/mios/reference/alias-derivation.tsv"] + surfaces
    if os.path.isfile(os.path.join(ROOT, "usr/libexec/mios/mios_cli.py")):
        files.append("usr/libexec/mios/mios_cli.py")  # shared CLI scaffold the renderer imports
    for fn in os.listdir(os.path.join(ROOT, "usr/lib/mios")):
        if fn.endswith(".py"):
            files.append("usr/lib/mios/" + fn)
    for rel in files:
        src = os.path.join(ROOT, rel)
        if os.path.isfile(src):
            os.makedirs(os.path.dirname(os.path.join(dst, rel)), exist_ok=True)
            shutil.copy2(src, os.path.join(dst, rel))
    for d in ("usr/lib/mios/mios.d", "usr/share/mios/theme"):  # SSOT fragments + fixtures
        if os.path.isdir(os.path.join(ROOT, d)):
            shutil.copytree(os.path.join(ROOT, d), os.path.join(dst, d), dirs_exist_ok=True)
    if tool_src is not None:
        with open(os.path.join(dst, CFG["render_tool"]), "w") as fh:
            fh.write(tool_src)
    return dst


def run_render(scratch, row):
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": scratch, "TZ": row["tz"],
           "LANG": row["lang"], "LC_ALL": row["lang"], "PYTHONHASHSEED": row["hash_seed"],
           "MIOS_THEME_ROOT": scratch, "MIOS_TOML_ROOT": scratch, "MIOS_RESOLVER_NATIVE": "0",
           "MIOS_HOST_TOML": "/nonexistent.toml", "MIOS_USER_TOML": "/nonexistent.toml"}
    return subprocess.run([sys.executable, os.path.join(scratch, CFG["render_tool"]), "render"],
                          env=env, capture_output=True, text=True, cwd=scratch, timeout=600)


def render_matrix(base, surfaces, tool_src=None, rows=None):
    """Render once per matrix row; return {row-label: {rel: bytes}}."""
    out = {}
    for i, row in enumerate(rows or CFG["matrix"]):
        sc = make_scratch(base, f"r{i}", surfaces, tool_src)
        r = run_render(sc, row)
        if r.returncode != 0:
            raise AssertionError(f"render failed under {row}: {r.stderr[-400:]}")
        out[f"{row['tz']}|{row['lang']}|{row['hash_seed']}"] = _tree(sc, surfaces)
    return out


def differing(trees):
    labels = list(trees)
    base = trees[labels[0]]
    return sorted({rel for lab in labels[1:] for rel in set(base) | set(trees[lab])
                   if base.get(rel) != trees[lab].get(rel)})


def static_violations(src, name="<src>"):
    """Clock / locale / ambient-env reads outside the allowed functions."""
    bad = []
    allowed_fn = set(CFG["clock_allowed_functions"])
    env_ok = tuple(CFG["env_allowed_prefixes"])
    env_names = set(CFG["env_allowed_names"])
    banned_mods = set(CFG["forbidden_modules"])

    class V(ast.NodeVisitor):
        def __init__(self):
            self.fn = ["<module>"]

        def visit_FunctionDef(self, n):
            self.fn.append(n.name)
            self.generic_visit(n)
            self.fn.pop()
        visit_AsyncFunctionDef = visit_FunctionDef

        def visit_Import(self, n):
            for a in n.names:
                if a.name.split(".")[0] in banned_mods:
                    bad.append(f"{name}:{n.lineno} imports {a.name}")

        def visit_ImportFrom(self, n):
            if (n.module or "").split(".")[0] in banned_mods:
                bad.append(f"{name}:{n.lineno} imports {n.module}")

        def visit_Attribute(self, n):
            if n.attr in CLOCK_ATTRS and self.fn[-1] not in allowed_fn:
                bad.append(f"{name}:{n.lineno} clock read .{n.attr} in {self.fn[-1]}")
            self.generic_visit(n)

        def _env_key(self, node):
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                k = node.value
                if not (k.startswith(env_ok) or k in env_names):
                    bad.append(f"{name}:{node.lineno} ambient env read {k!r} in {self.fn[-1]}")

        def visit_Subscript(self, n):
            if ast.unparse(n.value) == "os.environ":
                self._env_key(n.slice)
            self.generic_visit(n)

        def visit_Call(self, n):
            f = ast.unparse(n.func)
            if f in ("os.environ.get", "os.getenv", "os.environ.setdefault", "os.environ.pop") and n.args:
                self._env_key(n.args[0])
            self.generic_visit(n)

    V().visit(ast.parse(src))
    return bad


LEAK = "usr/share/mios/zz-leak.txt"
NEEDLE = "def cmd_render(names, out_path=None):\n"


class DeterminismGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        assert CFG is not None, "mios.toml has no [determinism] table"
        cls.tmp = tempfile.mkdtemp(prefix="mios-det-", dir=os.environ.get("MIOS_TEST_SCRATCH") or None)
        cls.surfaces = _surface_paths()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def sub(self, name):
        d = os.path.join(self.tmp, name)
        os.makedirs(d)
        return d

    def tool_src(self):
        with open(os.path.join(ROOT, CFG["render_tool"])) as fh:
            src = fh.read()
        self.assertIn(NEEDLE, src)
        return src

    def test_matrix_is_varied(self):
        rows = CFG["matrix"]
        self.assertGreaterEqual(len(rows), 3)
        for k in ("tz", "lang", "hash_seed"):
            self.assertGreater(len({r[k] for r in rows}), 1, f"{k} never varies")

    def test_render_is_byte_identical_across_env(self):
        trees = render_matrix(self.sub("real"), self.surfaces)
        self.assertEqual(differing(trees), [])
        self.assertTrue(any(trees[next(iter(trees))].values()), "render produced nothing to compare")

    def test_rendering_twice_in_one_env_is_identical(self):
        row = CFG["matrix"][0]
        a = render_matrix(self.sub("twice-a"), self.surfaces, rows=[row])
        b = render_matrix(self.sub("twice-b"), self.surfaces, rows=[row])
        self.assertEqual(list(a.values()), list(b.values()))

    def test_injected_set_iteration_is_caught(self):
        """Negative: a derive that emits set order must differ across hash seeds."""
        src = self.tool_src()
        bad = src.replace(NEEDLE, NEEDLE + "    _leak = ','.join({'alpha', 'bravo', 'charlie', 'delta', 'echo', 'foxtrot'})\n"
                          f"    _write_atomic(os.path.join(ROOT, '{LEAK}'), _leak)\n", 1)
        trees = render_matrix(self.sub("inj-set"), list(self.surfaces) + [LEAK], tool_src=bad)
        self.assertEqual(differing(trees), [LEAK])

    def test_injected_clock_and_tz_are_caught(self):
        """Negative: a clock/TZ read leaks into the artifact, and the static rule names it."""
        bad = self.tool_src().replace(
            NEEDLE, NEEDLE + f"    _write_atomic(os.path.join(ROOT, '{LEAK}'), "
            "datetime.datetime.now().strftime('%H:%M:%S.%f %Z') + os.environ.get('TZ', ''))\n", 1)
        trees = render_matrix(self.sub("inj-clock"), list(self.surfaces) + [LEAK], tool_src=bad)
        self.assertEqual(differing(trees), [LEAK])
        found = static_violations(bad, "tool")
        self.assertTrue(any("clock read" in v for v in found), found)
        self.assertTrue(any("'TZ'" in v for v in found), found)

    def test_static_rule_clean_on_real_derive_path(self):
        for rel in CFG["derive_sources"]:
            with open(os.path.join(ROOT, rel)) as fh:
                self.assertEqual(static_violations(fh.read(), rel), [], rel)

    def test_static_rule_allows_only_backup_stamp(self):
        ok = "import datetime\ndef _utc_stamp():\n    return datetime.datetime.now().strftime('%Y')\n"
        self.assertEqual(static_violations(ok), [])
        self.assertTrue(static_violations(ok.replace("_utc_stamp", "derive")))
        self.assertTrue(static_violations("import random\n"))
        self.assertTrue(static_violations("import os\nx = os.environ['LANG']\n"))
        self.assertTrue(static_violations("import os\nx = os.getenv('LC_ALL')\n"))
        self.assertEqual(static_violations("import os\nx = os.environ.get('MIOS_THEME_ROOT')\n"), [])


if __name__ == "__main__":
    unittest.main()
