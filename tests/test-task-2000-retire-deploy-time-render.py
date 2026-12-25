#!/usr/bin/env python3
"""Task 2000: stage 34 counts (and can forbid) deploy-time rewrites of generated units."""
import os, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GEN = "# DO NOT EDIT -- regenerate via tools/x from [containers.a] in mios.toml\n[Container]\nPort=${MIOS_PORTS_A}\n"


def run(mode, rewrite, extra_env=None):
    root = Path(tempfile.mkdtemp(prefix="t2000-"))
    try:
        (root / "automation").mkdir(parents=True)
        shutil.copytree(REPO / "automation/lib", root / "automation/lib")
        shutil.copy(REPO / "automation/34-render-quadlets.sh", root / "automation/34-render-quadlets.sh")
        for rel in ("usr/lib/mios/log.sh", "tools/lib/miosd.sh", "tools/lib/native.sh"):
            if (REPO / rel).exists():
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(REPO / rel, root / rel)
        ssot = root / "usr/share/mios"
        ssot.mkdir(parents=True)
        (ssot / "mios.toml").write_text(
            '[build.quadlet_render]\ngenerated_marker = "DO NOT EDIT -- regenerate via"\n'
            'generated_dirs = ["/usr/share/containers/systemd"]\n'
            f'generated_mode = "{mode}"\n')
        unit = root / "usr/share/containers/systemd/mios-a.container"
        unit.parent.mkdir(parents=True)
        unit.write_text(GEN)
        stub = root / "tools/native/target/release/mios-render-quadlets"
        stub.parent.mkdir(parents=True)
        body = f'sed -i "s/\\${{MIOS_PORTS_A}}/80/" "{unit}"\n' if rewrite else ""
        stub.write_text("#!/bin/sh\n" + body + "exit 0\n")
        stub.chmod(0o755)
        env = dict(os.environ, MIOS_RENDER_QUADLETS_BIN=str(stub), MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE=str(root / "store"))
        env.update(extra_env or {})
        r = subprocess.run(["bash", str(root / "automation/34-render-quadlets.sh")],
                           capture_output=True, text=True, env=env)
        return r.returncode, r.stdout + r.stderr
    finally:
        shutil.rmtree(root, ignore_errors=True)


class Stage34(unittest.TestCase):
    def test_ssot_declares_the_guard(self):
        d = tomllib.loads((REPO / "usr/share/mios/mios.toml").read_text())["build"]["quadlet_render"]
        self.assertIn(d["generated_mode"], ("off", "report", "enforce"))
        self.assertTrue(d["generated_marker"] and d["generated_dirs"])

    def test_report_mode_counts_a_rewrite_without_failing(self):
        rc, out = run("report", True)
        self.assertEqual(rc, 0, out)
        self.assertIn("rewritten by the deploy-time pass: 1 of 1", out)

    def test_report_mode_counts_zero_when_nothing_changes(self):
        rc, out = run("report", False)
        self.assertEqual(rc, 0, out)
        self.assertIn("rewritten by the deploy-time pass: 0 of 1", out)

    def test_enforce_fails_on_a_rewrite(self):
        rc, out = run("enforce", True)
        self.assertNotEqual(rc, 0, out)
        self.assertIn("float the values at generation", out)

    def test_enforce_passes_at_zero(self):
        rc, out = run("enforce", False)
        self.assertEqual(rc, 0, out)

    def test_off_says_nothing(self):
        rc, out = run("off", True)
        self.assertEqual(rc, 0, out)
        self.assertNotIn("rewritten by the deploy-time pass", out)

    def test_env_overrides_the_mode(self):
        rc, _ = run("report", True, {"MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE": "enforce"})
        self.assertNotEqual(rc, 0)


if __name__ == "__main__":
    unittest.main()
