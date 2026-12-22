#!/usr/bin/env python3
"""Determinism gate (task 2042): the dotfiles projection is a pure function of the SSOT.

Runs `mios-dotfiles-render render` once per [[determinism.matrix]] row (TZ, LANG, hash
seed) in fresh scratch roots and byte-compares every rendered tree. The renderer is
compiled into miosd, so ambient environment and date reads are looked for in what it
renders; a static rule forbids clock, locale and ambient-env reads in the Python derive
sources except the backup stamp. The matrix and rule parameters come from mios.toml
[determinism]."""
import ast
import datetime
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as _fh:
    SSOT = tomllib.load(_fh)
CFG = SSOT.get("determinism")
MIOSD = os.path.join(ROOT, "tools/lib/miosd.sh")
TOOL = os.path.basename(CFG["render_tool"]) if CFG else ""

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


def _surfaces():
    """(templates, committed artifacts) rel paths of every registered surface: a merge surface
    commits its expected fixture, any other its target."""
    rows = [cfg for cfg in SSOT["dotfiles"]["registry"].values() if isinstance(cfg, dict)]
    arts = {cfg["target"] if cfg.get("kind", "template") in ("template", "mode-select")
            else cfg["fixture"]["expected"] for cfg in rows}
    return sorted({cfg["template"] for cfg in rows}), sorted(arts)


def make_scratch(base, name, templates, artifacts):
    """A private copy of just what the renderer reads, without the committed artifacts except one that
    is its own template, so render never touches the worktree."""
    dst = os.path.join(base, name)
    for d in ("usr/lib/mios/mios.d", "usr/share/mios/theme"):  # SSOT fragments + fixtures
        if os.path.isdir(os.path.join(ROOT, d)):
            shutil.copytree(os.path.join(ROOT, d), os.path.join(dst, d), dirs_exist_ok=True)
    for rel in ["usr/share/mios/mios.toml"] + templates:
        src = os.path.join(ROOT, rel)
        if os.path.isfile(src):
            os.makedirs(os.path.dirname(os.path.join(dst, rel)), exist_ok=True)
            shutil.copy2(src, os.path.join(dst, rel))
    for rel in set(artifacts) - set(templates):
        if os.path.isfile(os.path.join(dst, rel)):
            os.unlink(os.path.join(dst, rel))
    return dst


def run_render(scratch, row, leak=None, ambient=None):
    """Render into `scratch`; `leak` is Python run after it in the same environment, standing in
    for a renderer with that defect."""
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": scratch, "TZ": row["tz"],
           "LANG": row["lang"], "LC_ALL": row["lang"], "PYTHONHASHSEED": row["hash_seed"],
           "MIOS_THEME_ROOT": scratch, "MIOS_TOML_ROOT": scratch,
           "MIOS_HOST_TOML": "/nonexistent.toml", "MIOS_USER_TOML": "/nonexistent.toml"}
    env.update({k: os.environ[k] for k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if k in os.environ})
    env.update(ambient or {})
    r = subprocess.run([MIOSD, TOOL, "render"], env=env, capture_output=True, text=True,
                       encoding="utf-8", cwd=scratch, timeout=600)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())
    if r.returncode == 0 and leak is not None:
        subprocess.run([sys.executable, "-c", leak], env=env, cwd=scratch, check=True, timeout=60)
    return r


def render_matrix(base, surfaces, leak=None, rows=None, ambient=None):
    """Render once per matrix row; return {row-label: {rel: bytes}}."""
    templates, artifacts = surfaces
    out = {}
    for i, row in enumerate(rows or CFG["matrix"]):
        sc = make_scratch(base, f"r{i}", templates, artifacts)
        r = run_render(sc, row, leak, ambient)
        if r.returncode != 0:
            raise AssertionError(f"render failed under {row}: {r.stderr[-400:]}")
        tree = _tree(sc, artifacts + [LEAK])
        said = set(re.findall(r"^\[.*?\] rendered \S+ -> (.+)$", r.stdout, re.M))
        for what, got in (("rendered", said), ("compared", set(tree) - {LEAK})):
            if got != set(artifacts):
                raise AssertionError(f"{what} files are not the registered ones: {sorted(got ^ set(artifacts))}")
        out[f"{row['tz']}|{row['lang']}|{row['hash_seed']}"] = tree
    return out


def date_stamps(tree, sources, days):
    """Artifacts naming one of `days` in a form that no source file has: a render date."""
    forms = {d.strftime(f).encode() for d in days
             for f in ("%Y-%m-%d", "%Y%m%d", "%Y/%m/%d", "%d %b %Y", "%b %d %Y")}
    forms = {f for f in forms if not any(f in src for src in sources)}
    return sorted(rel for rel, data in tree.items() if any(f in data for f in forms))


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
SET_LEAK = f"open('{LEAK}', 'w').write(','.join({{'alpha', 'bravo', 'charlie', 'delta', 'echo', 'foxtrot'}}))\n"
CLOCK_LEAK = ("import datetime, os\n"
              f"open('{LEAK}', 'w').write(datetime.datetime.now().strftime('%H:%M:%S.%f %Z') + os.environ.get('TZ', ''))\n")
DATE_LEAK = ("import datetime\n"
             f"open('{LEAK}', 'w').write(datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%d'))\n")
ENV_LEAK = f"import os\nopen('{LEAK}', 'w').write(os.environ.get('USER', ''))\n"
# What a session usually sets and a derive must not read.
AMBIENT = {name: f"/ambient-{name.lower()}" for name in (
    "USER", "LOGNAME", "USERNAME", "HOSTNAME", "SHELL", "EDITOR", "VISUAL", "PAGER", "BROWSER", "TERM",
    "COLORTERM", "NO_COLOR", "COLUMNS", "LINES", "LANGUAGE", "DISPLAY", "WAYLAND_DISPLAY", "USERPROFILE",
    "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_CURRENT_DESKTOP",
    "SOURCE_DATE_EPOCH")}


class DeterminismGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        assert CFG is not None, "mios.toml has no [determinism] table"
        cls.tmp = tempfile.mkdtemp(prefix="mios-det-", dir=os.environ.get("MIOS_TEST_SCRATCH") or None)
        cls.surfaces = _surfaces()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def sub(self, name):
        d = os.path.join(self.tmp, name)
        os.makedirs(d)
        return d

    def test_matrix_is_varied(self):
        rows = CFG["matrix"]
        self.assertGreaterEqual(len(rows), 3)
        for k in ("tz", "lang", "hash_seed"):
            self.assertGreater(len({r[k] for r in rows}), 1, f"{k} never varies")

    def test_render_is_byte_identical_across_env(self):
        trees = render_matrix(self.sub("real"), self.surfaces)
        self.assertEqual(differing(trees), [])
        tree = trees[next(iter(trees))]
        self.assertTrue(any(tree.values()), "render produced nothing to compare")
        self.assertNotIn(LEAK, tree)

    def test_unrendered_surface_is_caught(self):
        """Negative: a registered surface that the tool skips fails the run by name."""
        templates, artifacts = self.surfaces
        cfg = SSOT["dotfiles"]["registry"]["prepare-root"]
        self.assertEqual(cfg["template"], cfg["target"])  # the surface that is its own template
        kept = [t for t in templates if t != cfg["template"]]
        with self.assertRaisesRegex(AssertionError, "rendered files are not .*" + re.escape(cfg["target"])):
            render_matrix(self.sub("skipped"), (kept, artifacts), rows=CFG["matrix"][:1])

    def test_rendering_twice_in_one_env_is_identical(self):
        row = CFG["matrix"][0]
        a = render_matrix(self.sub("twice-a"), self.surfaces, rows=[row])
        b = render_matrix(self.sub("twice-b"), self.surfaces, rows=[row])
        self.assertEqual(list(a.values()), list(b.values()))

    def _ambient(self, name, leak=None):
        row = CFG["matrix"][0]
        (quiet,) = render_matrix(self.sub(name + "-quiet"), self.surfaces, leak, [row]).values()
        (noisy,) = render_matrix(self.sub(name + "-noisy"), self.surfaces, leak, [row], AMBIENT).values()
        return differing({"quiet": quiet, "noisy": noisy})

    def test_ambient_environment_does_not_reach_an_artifact(self):
        allowed = tuple(CFG["env_allowed_prefixes"]) + tuple(CFG["env_allowed_names"])
        self.assertEqual([k for k in AMBIENT if k.startswith(allowed)], [])
        self.assertEqual(self._ambient("env"), [])
        self.assertEqual(self._ambient("env-leak", ENV_LEAK), [LEAK])

    def _dated(self, name, leak=None):
        def days():
            now = datetime.datetime.now(datetime.timezone.utc)
            return {(now + datetime.timedelta(hours=h)).date() for h in (-12, 0, 14)}
        before = days()
        (tree,) = render_matrix(self.sub(name), self.surfaces, leak, CFG["matrix"][:1]).values()
        return tree, before | days()

    def test_no_artifact_carries_the_render_date(self):
        sources = [repr(SSOT).encode(), *_tree(ROOT, self.surfaces[0]).values()]
        tree, days = self._dated("date")
        self.assertEqual(date_stamps(tree, sources, days), [])
        tree, days = self._dated("date-leak", DATE_LEAK)
        self.assertIn(LEAK, date_stamps(tree, [], days))

    def test_injected_set_iteration_is_caught(self):
        """Negative: a derive that emits set order must differ across hash seeds."""
        trees = render_matrix(self.sub("inj-set"), self.surfaces, SET_LEAK)
        self.assertEqual(differing(trees), [LEAK])

    def test_injected_clock_and_tz_are_caught(self):
        """Negative: a clock/TZ read leaks into the artifact, and the static rule names it."""
        trees = render_matrix(self.sub("inj-clock"), self.surfaces, CLOCK_LEAK)
        self.assertEqual(differing(trees), [LEAK])
        found = static_violations(CLOCK_LEAK, "tool")
        self.assertTrue(any("clock read" in v for v in found), found)
        self.assertTrue(any("'TZ'" in v for v in found), found)

    def test_static_rule_clean_on_real_derive_path(self):
        for rel in CFG["derive_sources"]:
            if os.path.islink(os.path.join(ROOT, rel)):  # compiled into miosd: the render cases cover it
                self.assertEqual(rel, CFG["render_tool"])
                continue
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
