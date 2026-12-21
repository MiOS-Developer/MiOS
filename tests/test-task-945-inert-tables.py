#!/usr/bin/env python3
# AI-hint: task_945 (GATE-05) regression: no-inert-ssot-tables must not credit a table from a comment/docstring, nor credit top-level [y] from a read of [x].y.
# AI-related: src/mios-rs/mios-gate/src/inert_tables.rs, usr/share/mios/mios.toml
"""Runs `mios-gate no-inert-ssot-tables` over small throwaway git repos.

Binary: built from this worktree (CARGO_TARGET_DIR, default /var/tmp/mios-inert-table-gate/target); missing binary fails.
Run: python3 tests/test-task-945-inert-tables.py
"""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = """[alpha]
k = 1

[beta]
j = 2

[ssot_tables]
max_unconsumed = 1
unconsumed = ["beta"]
"""


TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
_BUILT = []


def gate_bin():
    """Build mios-gate from THIS worktree; never fall back to an installed one."""
    if _BUILT:
        return _BUILT[0]
    target = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-inert-table-gate/target")
    env = dict(os.environ, CARGO_TARGET_DIR=target, CARGO_BUILD_JOBS="4",
               PATH=TOOLCHAIN + os.pathsep + os.environ.get("PATH", ""))
    p = subprocess.run(["cargo", "build", "-q", "-p", "mios-gate"],
                       cwd=ROOT / "src/mios-rs", env=env, capture_output=True, text=True)
    binary = os.path.join(target, "debug/mios-gate")
    if p.returncode != 0 or not os.access(binary, os.X_OK):
        raise AssertionError("worktree mios-gate build failed or binary missing: "
                             + binary + "\n" + p.stderr[-2000:])
    _BUILT.append(binary)
    return binary


def run_gate(root):
    p = subprocess.run([gate_bin(), "no-inert-ssot-tables", "--root", str(root)],
                       capture_output=True, text=True)
    return p.returncode, p.stdout + p.stderr


class Plant:
    def __init__(self, files):
        self.files = files

    def __enter__(self):
        self.d = Path(tempfile.mkdtemp(prefix="mios-t945-"))
        (self.d / "usr/share/mios").mkdir(parents=True)
        (self.d / "usr/share/mios/mios.toml").write_text(SSOT)
        (self.d / "usr/libexec").mkdir(parents=True)
        for rel, body in self.files.items():
            (self.d / rel).write_text(body)
        subprocess.run(["git", "init", "-q"], cwd=self.d, check=True)
        subprocess.run(["git", "add", "-A"], cwd=self.d, check=True)
        return self.d

    def __exit__(self, *a):
        shutil.rmtree(self.d, ignore_errors=True)


REAL = '#!/usr/bin/env python3\nimport tomllib\nd = tomllib.load(open("usr/share/mios/mios.toml","rb"))\nx = d["alpha"]\nr = d["ssot_tables"]\n'


class InertTables(unittest.TestCase):
    def test_comment_does_not_credit_registered_table(self):
        body = REAL + '# example: d.get("beta") and "beta.j" and _toml_section("beta")\n"""d["beta"]"""\n'
        with Plant({"usr/libexec/r.py": body}) as d:
            rc, out = run_gate(d)
        self.assertEqual(rc, 0, "register entry beta must survive a comment naming it: " + out)
        self.assertNotIn("has a consumer now", out)

    def test_real_read_still_credits(self):  # negative control: gate can fail
        body = REAL + 'y = d["beta"]\n'
        with Plant({"usr/libexec/r.py": body}) as d:
            rc, out = run_gate(d)
        self.assertNotEqual(rc, 0)
        self.assertIn("beta", out)

    def test_subtable_read_does_not_credit_toplevel(self):
        body = REAL + 'y = d["alpha"]["beta"]\nz = tomllib.load(open("usr/share/mios/mios.toml","rb"))["alpha"].get("beta")\n'
        with Plant({"usr/libexec/r.py": body}) as d:
            rc, out = run_gate(d)
        self.assertEqual(rc, 0, "[alpha].beta must not credit top-level [beta]: " + out)

    def test_name_bound_from_subtable_does_not_credit_toplevel(self):
        body = REAL + 'a = d["alpha"]\ny = a.get("beta")\nb = d.get("alpha", {})\nz = b["beta"]\n'
        with Plant({"usr/libexec/r.py": body}) as d:
            rc, out = run_gate(d)
        self.assertEqual(rc, 0, "a name bound from [alpha] must not credit top-level [beta]: " + out)

    def test_parse_passed_as_argument_still_credits(self):  # negative control
        body = REAL + 'def use(cfg):\n    return cfg.get("beta")\n\nuse(d)\n'
        with Plant({"usr/libexec/r.py": body}) as d:
            rc, out = run_gate(d)
        self.assertNotEqual(rc, 0)
        self.assertIn("`beta` has a consumer now", out)

    def test_real_tree_clean(self):
        rc, out = run_gate(ROOT)
        self.assertEqual(rc, 0, out)


if __name__ == "__main__":
    unittest.main()
