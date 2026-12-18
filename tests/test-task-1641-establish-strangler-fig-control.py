#!/usr/bin/env python3
"""Task 1641: per-phase MIOS_NATIVE toggle + cutover order in the SSOT."""
import os, subprocess, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ORDER = ["error-model", "config-resolver", "shared-libs", "host-tool-sandbox",
         "renderers", "postcheck", "orchestrator"]


def native(phase, **env):
    e = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_NATIVE")}
    e.update(env)
    r = subprocess.run(["bash", "-c", f'. "{ROOT}/automation/lib/common.sh" >/dev/null 2>&1; mios_native_phase {phase}'],
                       env=e, capture_output=True)
    return r.returncode == 0


class T(unittest.TestCase):
    def test_ssot_order(self):
        d = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        n = d["migration"]["native"]
        self.assertEqual(n["order"], ORDER)
        self.assertIs(n["default"], False)

    def test_default_is_bash(self):
        self.assertFalse(native("98-drift-checks"))

    def test_global_on(self):
        self.assertTrue(native("98-drift-checks", MIOS_NATIVE="1"))

    def test_phase_overrides_global(self):
        self.assertFalse(native("98-drift-checks", MIOS_NATIVE="1", MIOS_NATIVE_98_DRIFT_CHECKS="0"))
        self.assertTrue(native("98-drift-checks", MIOS_NATIVE="0", MIOS_NATIVE_98_DRIFT_CHECKS="1"))

    def test_other_phase_unaffected(self):
        self.assertFalse(native("99-postcheck", MIOS_NATIVE_98_DRIFT_CHECKS="1"))

    def test_garbage_is_off(self):
        self.assertFalse(native("postcheck", MIOS_NATIVE="maybe"))

    def test_adr(self):
        t = (ROOT / "usr/share/doc/mios/adr/0032-strangler-fig-native-cutover.md").read_text()
        pos = [t.index(f"| {s} |") for s in ORDER]
        self.assertEqual(pos, sorted(pos))


if __name__ == "__main__":
    unittest.main()
