#!/usr/bin/env python3
# AI-hint: Law 16 template toolchain (scaffolder, conformance checker, round-trip compiler) is registered in [laws.projection_registry].surfaces, so check_projection_registry audits it like Law 8; negative cases prove a missing backing check or generator turns the gate red.
# AI-related: usr/share/mios/mios.toml [laws.projection_registry], tools/drift-checks.py check_projection_registry, automation/98-drift-checks.sh
import os, shutil, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOML = ROOT / "usr/share/mios/mios.toml"
DRIFT = ROOT / "automation/98-drift-checks.sh"
WANT = {
    "usr/libexec/mios/mios-new": "check_template_conformance",
    "tools/native/mios-template-conform/src/main.rs": "check_template_conformance",
    "tools/native/mios-template-compile/src/main.rs": "check_templates_compilation",
}


def surfaces(path=TOML):
    return tomllib.loads(path.read_text())["laws"]["projection_registry"]["surfaces"]


def run_gate(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=str(root))
    return subprocess.run([sys.executable, str(ROOT / "tools/drift-checks.py"), "projection-registry"],
                          env=env, cwd=str(root), capture_output=True, text=True)


def scratch_root():
    d = Path(tempfile.mkdtemp(prefix="mios-t1908-"))
    (d / "usr/share/mios").mkdir(parents=True)
    (d / "automation").mkdir()
    shutil.copy(TOML, d / "usr/share/mios/mios.toml")
    shutil.copy(DRIFT, d / "automation/98-drift-checks.sh")
    for gen in WANT:
        (d / gen).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / gen, d / gen)
    # every other registered generator must exist too, so only our edits can fail the gate
    for s in surfaces():
        g = s["generator"]
        if not (d / g).exists():
            (d / g).parent.mkdir(parents=True, exist_ok=True)
            (d / g).write_text("")
    return d


class TemplateToolchainRegistry(unittest.TestCase):
    def test_rows_registered(self):
        rows = {s["generator"]: s["check"] for s in surfaces()}
        for gen, chk in WANT.items():
            self.assertEqual(rows.get(gen), chk, f"{gen} not registered against {chk}")

    def test_backing_checks_exist(self):
        code = DRIFT.read_text()
        for chk in set(WANT.values()):
            self.assertRegex(code, rf"(?m)^{chk}\s*\(\)")

    def test_gate_green(self):
        d = scratch_root()
        try:
            r = run_gate(d)
            self.assertEqual(r.returncode, 0, r.stderr)
        finally:
            shutil.rmtree(d, ignore_errors=True)

    def test_deleting_backing_check_is_red(self):
        for chk in sorted(set(WANT.values())):
            d = scratch_root()
            try:
                f = d / "automation/98-drift-checks.sh"
                f.write_text(f.read_text().replace(f"\n{chk}() {{", f"\n{chk}_gone() {{"))
                r = run_gate(d)
                self.assertNotEqual(r.returncode, 0, f"gate stayed green without {chk}")
                self.assertIn(chk, r.stderr)
            finally:
                shutil.rmtree(d, ignore_errors=True)

    def test_missing_generator_is_red(self):
        for gen in WANT:
            d = scratch_root()
            try:
                (d / gen).unlink()
                r = run_gate(d)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn(gen, r.stderr)
            finally:
                shutil.rmtree(d, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
