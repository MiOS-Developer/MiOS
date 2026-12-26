#!/usr/bin/env python3
"""Task 2013: native `miosd dotfiles check` byte-matches the Python engine's `check`.

Builds a scratch root (minimal mios.toml, one template surface, one orphan template)
and compares output + exit code of the Rust verb with usr/libexec/mios/mios-dotfiles-render
on a clean tree and a seeded-drift tree. The Rust binary comes is built from this tree (cargo build -p miosd).
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ENGINE = REPO / "usr/libexec/mios/mios-dotfiles-render"
DEMO = """
[dotfiles.registry.demo]
template = "usr/share/mios/theme/templates/demo.conf.tmpl"
target = "usr/share/mios/theme/demo.conf"
"""
HEADER = re.compile(r'^\[[A-Za-z0-9_.\-"]+\]\s*(#.*)?$')


def scratch_toml():
    """The vendor SSOT minus every [dotfiles.registry.*] table, plus one demo surface."""
    keep, skip, in_str = [], False, False
    for line in (REPO / "usr/share/mios/mios.toml").read_text().splitlines():
        if not in_str and HEADER.match(line):
            skip = line.startswith("[dotfiles.registry.")
        if line.count('"""') % 2 or line.count("'''") % 2:
            in_str = not in_str
        if not skip:
            keep.append(line)
    return "\n".join(keep) + "\n" + DEMO


TMPL = "background = @MIOS:bg@\nforeground = @MIOS:fg@\n"


_BUILT = []


def miosd_bin():
    """Always build miosd from THIS tree: a prebuilt binary would pass on an unchanged base."""
    if not _BUILT:
        env = dict(os.environ)
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-s-t2013/target")
        env.setdefault("CARGO_BUILD_JOBS", "2")
        tc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
        if os.path.isdir(tc):
            env["PATH"] = tc + os.pathsep + env["PATH"]
        subprocess.run(["cargo", "build", "-q", "-p", "miosd"], cwd=REPO / "src/mios-rs",
                       env=env, check=True)
        _BUILT.append(os.path.join(env["CARGO_TARGET_DIR"], "debug/miosd"))
    return _BUILT[0]


class CheckVerb(unittest.TestCase):
    def setUp(self):
        self.bin = miosd_bin()
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-check-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = self.tmp / "root"
        (self.root / "usr/share/mios/theme/templates").mkdir(parents=True)
        (self.root / "usr/lib").mkdir(parents=True)  # the Python engine imports its helpers from ROOT
        (self.root / "usr/lib/mios").symlink_to(REPO / "usr/lib/mios")
        (self.root / "usr/share/mios/mios.toml").write_text(scratch_toml())
        (self.root / "usr/share/mios/theme/templates/demo.conf.tmpl").write_text(TMPL)
        (self.root / "usr/share/mios/theme/demo.conf").write_text(
            "background = #363450\nforeground = #E7DFD3\n")

    def rust(self, *names):
        p = subprocess.run([self.bin, "dotfiles", "--root", str(self.root), "check", *names],
                           capture_output=True, text=True)
        return p.returncode, p.stdout, p.stderr

    def python(self, *names):
        env = dict(os.environ, MIOS_THEME_ROOT=str(self.root),
                   MIOS_VENDOR_TOML=str(self.root / "usr/share/mios/mios.toml"),
                   MIOS_HOST_TOML=str(self.tmp / "none"), MIOS_USER_TOML=str(self.tmp / "none"),
                   MIOS_VENDOR_TOML_D=str(self.tmp / "n.d"), MIOS_HOST_TOML_D=str(self.tmp / "n.d"),
                   MIOS_USER_TOML_D=str(self.tmp / "n.d"))
        p = subprocess.run([sys.executable, str(ENGINE), "check", *names],
                           capture_output=True, text=True, env=env)
        return p.returncode, p.stdout, p.stderr

    def test_clean_tree_matches_python(self):
        r = self.rust()
        self.assertEqual(r[0], 0, r)
        self.assertIn("PASS: 1 theme surface(s) match the SSOT projection", r[1])
        self.assertEqual(r, self.python())

    def test_seeded_drift_matches_python(self):
        (self.root / "usr/share/mios/theme/demo.conf").write_text(
            "background = #363450\nforeground = #FF0000\n")
        r = self.rust()
        self.assertEqual(r[0], 1)
        self.assertIn("demo: usr/share/mios/theme/demo.conf drifted from SSOT projection "
                      "(line 2: committed='foreground = #FF0000' projected='foreground = #E7DFD3')", r[2])
        self.assertIn("FAIL: 1 surface(s) drifted", r[2])
        self.assertEqual(r, self.python())

    def test_eof_and_missing_artifact(self):
        art = self.root / "usr/share/mios/theme/demo.conf"
        art.write_text("background = #363450\n")
        r = self.rust()
        self.assertIn("committed='<eof>' projected='foreground = #E7DFD3'", r[2])
        self.assertEqual(r, self.python())
        art.unlink()
        r = self.rust()
        self.assertIn("demo: artifact missing (usr/share/mios/theme/demo.conf)", r[2])
        self.assertEqual(r, self.python())

    def test_orphan_template_fails_full_gate_only(self):
        orphan = self.root / "usr/share/mios/theme/templates/stray.conf.tmpl"
        orphan.write_text("x = @MIOS:bg@\n")
        r = self.rust()
        self.assertEqual(r[0], 1)
        self.assertIn("ORPHAN TEMPLATE usr/share/mios/theme/templates/stray.conf.tmpl: no "
                      "[dotfiles.registry.*] surface references it", r[2])
        self.assertEqual(r, self.python())
        named = self.rust("demo")  # the sweep runs only on the full gate
        self.assertEqual(named[0], 0, named)
        self.assertEqual(named, self.python("demo"))

    def test_unmatched_glob_is_exit_2(self):
        r = self.rust("nope-*")
        self.assertEqual(r[0], 2)
        self.assertIn("[mios-dotfiles-render] FATAL: 'nope-*' selects no registered surface", r[2])
        self.assertEqual(r, self.python("nope-*"))


if __name__ == "__main__":
    unittest.main()
