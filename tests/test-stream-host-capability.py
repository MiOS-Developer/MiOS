#!/usr/bin/env python3
# AI-hint: Asserts game/desktop streaming stays on a Blade that owns a GPU encoder: only the GPU and desktop archetypes grant stream-host, [blade.hardware_caps] gates it on the gpu-encoder proof (so the WSL GPU fallback and every hosted guest lose it), mios-sunshine requires it, its generated drop-in and k3s/Pacemaker projections condition on the marker, and the drop-in fanout puts a user-scope Quadlet's drop-ins where the user manager reads them.
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/blade.sh, usr/libexec/mios/role-apply, automation/48-mios-dropin-fanout.sh, usr/share/mios/dropins/blade-stream-host.conf
# AI-doc: usr/share/doc/mios/manual/tests.md
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CAP = "stream-host"


def ssot() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


def caps(value) -> list:
    return [value] if isinstance(value, str) else list(value or [])


class StreamHostCapability(unittest.TestCase):
    def setUp(self):
        self.d = ssot()
        self.blade = self.d["blade"]

    def test_only_the_gpu_and_desktop_blades_grant_it(self):
        arche = self.blade["archetypes"]
        granted = sorted(n for n, c in arche.items() if CAP in caps(c))
        self.assertEqual(granted, ["compute", "desktop", "hybrid"])
        self.assertEqual(caps(arche["endpoint"]), [], "a seat must grant nothing")

    def test_it_is_held_only_where_the_encoder_is_proven(self):
        self.assertEqual(self.blade["hardware_caps"].get(CAP), "gpu-encoder")
        self.assertEqual(self.blade["hardware_caps"].get("gpu-serving"), "gpu-vram")
        self.assertEqual(self.d["streaming"]["capability"], CAP)
        vendors = self.d["streaming"]["encoder"]["vendors"]
        for v in vendors:
            self.assertRegex(v, r"^0x[0-9a-f]{4}$", "a sysfs PCI vendor id, lower case")
        # AMD VCN serves both the B550 dGPU and the PS5 APU.
        self.assertIn("0x1002", vendors)

    def test_the_wsl_gpu_fallback_keeps_it_off_only_through_the_proof(self):
        # [blade].wsl_gpu_fallback hands a GPU-backed WSL guest an archetype that
        # grants stream-host; the hardware proof is what withholds it there.
        fallback = self.blade["wsl_gpu_fallback"]
        self.assertIn(CAP, caps(self.blade["archetypes"][fallback]))
        self.assertIn(CAP, self.blade["hardware_caps"])
        self.assertNotIn(CAP, caps(self.blade["archetypes"][self.blade["fallback"]]))

    def test_sunshine_requires_it_and_is_a_user_unit(self):
        self.assertEqual(caps(self.blade["requires"]["mios-sunshine"]), ["service-plane", CAP])
        self.assertIn("mios-sunshine", self.d["quadlets"]["scope"]["user"])

    def test_the_projections_condition_on_the_marker(self):
        dropins = ROOT / "usr/share/mios/dropins"
        text = (dropins / f"blade-{CAP}.conf").read_text()
        self.assertIn(f"ConditionPathExists=/etc/mios/blade.d/{CAP}\n", text)
        selectors = (dropins / "k3s-node-selectors.yaml").read_text()
        block = selectors.split("  mios-sunshine:\n", 1)[1].split("\n  mios-", 1)[0]
        self.assertIn(f'mios.capability/{CAP}: "true"', block)
        pcs = (dropins / "pcs-location-rules.pcs").read_text()
        self.assertIn(f"mios-sunshine rule score=100 mios-cap-service-plane eq true and mios-cap-{CAP} eq true", pcs)

    def test_role_apply_and_mios_blade_share_the_proof(self):
        lib = (ROOT / "usr/lib/mios/blade.sh").read_text()
        self.assertIn('hw_caps = blade.get("hardware_caps")', lib)
        self.assertIn("_hw_withheld()", lib)
        self.assertIn("gpu-vram)", lib)
        verb = (ROOT / "usr/libexec/mios/mios-blade").read_text()
        self.assertIn('why="$(_hw_withheld "$cap")"', verb)


class UserScopeFanout(unittest.TestCase):
    """automation/48-mios-dropin-fanout.sh against a fixture tree."""

    SSOT = """
[blade.requires]
mios-sunshine = ["service-plane", "stream-host"]
mios-llm-heavy = ["gpu-serving", "service-plane"]

[quadlets.scope]
user = ["mios-sunshine"]
"""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-fanout-"))
        (self.tmp / "automation").mkdir()
        shutil.copy2(ROOT / "automation/48-mios-dropin-fanout.sh", self.tmp / "automation")
        (self.tmp / "usr/share/mios/dropins").mkdir(parents=True)
        (self.tmp / "usr/share/mios/mios.toml").write_text(self.SSOT)
        for cap in ("service-plane", "stream-host", "gpu-serving"):
            shutil.copy2(ROOT / f"usr/share/mios/dropins/blade-{cap}.conf",
                         self.tmp / "usr/share/mios/dropins")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_user_scope_dropins_land_where_the_user_manager_reads_them(self):
        r = subprocess.run(["bash", str(self.tmp / "automation/48-mios-dropin-fanout.sh")],
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        user = self.tmp / "usr/lib/systemd/user/mios-sunshine.service.d"
        system = self.tmp / "usr/lib/systemd/system"
        self.assertEqual(sorted(p.name for p in user.iterdir()),
                         ["50-blade-service-plane.conf", "50-blade-stream-host.conf"])
        self.assertIn(f"ConditionPathExists=/etc/mios/blade.d/{CAP}",
                      (user / "50-blade-stream-host.conf").read_text())
        self.assertFalse((system / "mios-sunshine.service.d").exists(),
                         "a system-directory drop-in is never read for a user unit")
        self.assertTrue((system / "mios-llm-heavy.service.d/50-blade-gpu-serving.conf").is_file())
        self.assertFalse((self.tmp / "usr/lib/systemd/user/mios-llm-heavy.service.d").exists())


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
