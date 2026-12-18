#!/usr/bin/env python3
"""task_2037: the [dotfiles.registry.*] schema invariants are a BUILD-TIME gate.

Two halves:
  1. wiring: miosd's typed registry validates tracked paths and apply.target
     safety, and automation/98-drift-checks.sh runs it (fails on the base tree,
     where only the runtime Python loader enforced them);
  2. contract: a reference validator of the same rules passes on the real
     registry and rejects each mis-authored entry (negative cases).
"""
import re, subprocess, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOME_PREFIXES = ("~/", "%USERPROFILE%/", "%LOCALAPPDATA%/", "%APPDATA%/")
MERGE = {"json-merge", "ini-merge", "registry", "ssh-merge"}


def tracked():
    out = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-z"], capture_output=True, check=True).stdout
    return set(out.decode().split("\0"))


def target_ok(t):
    if t.startswith("HKCU\\"):
        return True
    return t.startswith(HOME_PREFIXES) and ".." not in re.split(r"[\\/]", t)


def validate(reg, files):
    errs = []
    for name, cfg in reg.items():
        if not isinstance(cfg, dict):
            continue
        if "." in name:
            errs.append(f"{name}: dotted name")
        kind = cfg.get("kind") or "template"
        paths = [cfg.get("template"), cfg.get("target")]
        fx = cfg.get("fixture") or {}
        if kind in MERGE:
            if not fx.get("base") or not fx.get("expected"):
                errs.append(f"{name}: merge kind without fixture pair")
            paths += [fx.get("base"), fx.get("expected")]
        for p in paths:
            if not p:
                errs.append(f"{name}: missing path")
            elif p not in files and not (p == cfg.get("target") and kind in MERGE):
                # a merge surface's `target` is the live-file shape, not a committed artifact
                errs.append(f"{name}: untracked or absent path {p}")
        for plat, t in ((cfg.get("apply") or {}).get("target") or {}).items():
            if not target_ok(t):
                errs.append(f"{name}: unsafe apply.target.{plat} {t}")
    return errs


class RegistryGate(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.reg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["dotfiles"]["registry"]
        cls.files = tracked()

    # --- wiring: fails until the compiled gate exists ---
    def test_miosd_validates_apply_target_and_tracked_paths(self):
        src = (ROOT / "src/mios-rs/miosd/src/dotfiles/gate.rs").read_text()
        self.assertIn("fn validate_tracked", src, "fn validate_tracked absent")
        self.assertIn("fn validate_apply_target", src, "fn validate_apply_target absent")
        self.assertIn("HKCU", src, "HKCU absent")
        main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
        self.assertIn("DotfilesCheckRegistry", main, "subcommand not registered")

    def test_drift_gate_runs_the_registry_check(self):
        sh = (ROOT / "automation/98-drift-checks.sh").read_text()
        self.assertTrue(re.search(r"(?m)^check_dotfiles_registry_schema\(\)", sh), "gate function missing")
        self.assertTrue(re.search(r"(?m)^\s+check_dotfiles_registry_schema\s*$", sh), "gate not invoked")
        self.assertIn("dotfiles-check-registry", sh)

    # --- contract ---
    def test_current_registry_passes_unchanged(self):
        self.assertEqual(validate(self.reg, self.files), [])

    def test_negative_cases(self):
        good = {"template": "usr/share/mios/mios.toml", "target": "usr/share/mios/mios.toml"}
        cases = {
            "missing path": {"x": {**good, "template": "no/such/file"}},
            "absolute apply target": {"x": {**good, "apply": {"target": {"linux": "/etc/passwd"}}}},
            "traversal apply target": {"x": {**good, "apply": {"target": {"linux": "~/../etc/passwd"}}}},
            "dotted name": {"a.b": good},
            "merge without fixture": {"x": {**good, "kind": "json-merge"}},
        }
        for label, reg in cases.items():
            with self.subTest(label):
                self.assertTrue(validate(reg, self.files), label)
        ok = {"x": {**good, "apply": {"target": {"windows": "HKCU\\Console\\MiOS", "linux": "~/.a"}}}}
        self.assertEqual(validate(ok, self.files), [])

    # --- live binary against a scratch git repo (never the real root) ---
    def _bin(self):
        import os
        for c in (os.environ.get("MIOS_MIOSD_BIN"), "/var/tmp/mios-lane-x570-t2037/target/debug/miosd"):
            if c and Path(c).is_file():
                return c
        self.skipTest("miosd binary not built")

    def _scratch(self, tmp, apply_target):
        root = Path(tmp).resolve()
        if root == Path("/"):
            raise RuntimeError("refusing to run against the system root")
        (root / "usr/share/mios").mkdir(parents=True)
        (root / "a.tmpl").write_text("x")
        (root / "a.out").write_text("x")
        (root / "usr/share/mios/mios.toml").write_text('[versions]\nfedora="43"\n' +
            '[dotfiles.registry.a]\ntemplate="a.tmpl"\ntarget="a.out"\n'
            f'[dotfiles.registry.a.apply.target]\nlinux="{apply_target}"\n')
        for cmd in (["init", "-q"], ["add", "-A"]):
            subprocess.run(["git", "-C", str(root)] + cmd, check=True, capture_output=True)
        return root

    def test_binary_accepts_safe_and_rejects_absolute_target(self):
        import tempfile
        b = self._bin()
        with tempfile.TemporaryDirectory(dir="/var/tmp") as t:
            root = self._scratch(t, "~/.a")
            r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
        with tempfile.TemporaryDirectory(dir="/var/tmp") as t:
            root = self._scratch(t, "/etc/passwd")
            r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 1)
            self.assertIn("apply.target", r.stderr)
            (root / "a.out").unlink()
            r = subprocess.run([b, "dotfiles-check-registry", "--root", str(root)], capture_output=True, text=True)
            self.assertIn("absent on disk", r.stderr)


if __name__ == "__main__":
    unittest.main(buffer=True)
