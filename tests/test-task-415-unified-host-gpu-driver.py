#!/usr/bin/env python3
"""Task 415: host GPU driver verification at image build (stub modinfo, scratch inputs)."""
import os, subprocess, tempfile, textwrap, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIB = ROOT / "automation" / "lib" / "gpu-driver-verify.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"

STUB = textwrap.dedent("""\
    #!/bin/bash
    # stub modinfo: MODS="name=signer,..." ; empty signer = unsigned; absent = not found
    mod="${@: -1}"
    for kv in ${MODS//,/ }; do
      [[ "${kv%%=*}" == "$mod" ]] || continue
      [[ "$*" == *"-F signer"* ]] && echo "${kv#*=}"
      exit 0
    done
    exit 1
""")


def run(mods, strict):
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        stub = d / "modinfo"; stub.write_text(STUB); stub.chmod(0o755)
        text = TOML.read_text()
        cfg = d / "mios.toml"
        cfg.write_text(text.replace("strict = false\nnvidia", f"strict = {'true' if strict else 'false'}\nnvidia", 1))
        env = dict(os.environ, MIOS_TOML=str(cfg), MIOS_MODINFO=str(stub), MODS=mods)
        r = subprocess.run(["bash", "-c", f"source {LIB}; mios_verify_gpu_modules 6.1.0"],
                           capture_output=True, text=True, env=env)
        return r.returncode, r.stdout + r.stderr


GOOD = "nvidia=MiOS Module Signing CA,nvidia_modeset=MiOS Module Signing CA,amdgpu=Fedora kernel signing key,xe=Fedora kernel signing key,i915=Fedora kernel signing key"


class HostGpu(unittest.TestCase):
    def test_toml_section(self):
        g = tomllib.loads(TOML.read_text())["build"]["host_gpu_drivers"]
        self.assertIn("amdgpu", g["amd"])
        self.assertTrue({"xe", "i915"} <= set(g["intel"]))
        self.assertTrue(set(g["mios_signed"]) <= set(g["nvidia"]))

    def test_hooked_into_hardware_stage(self):
        s = (ROOT / "automation" / "20-hardware.sh").read_text()
        self.assertIn("mios_verify_gpu_modules", s)

    def test_all_signed_passes_strict(self):
        rc, out = run(GOOD, True)
        self.assertEqual(rc, 0, out)
        self.assertIn("signed by", out)

    def test_unsigned_inkernel_fails_strict_warns_otherwise(self):
        bad = GOOD.replace("amdgpu=Fedora kernel signing key", "amdgpu=")
        rc, out = run(bad, True)
        self.assertEqual(rc, 1, out); self.assertIn("amdgpu is UNSIGNED", out)
        rc, out = run(bad, False)
        self.assertEqual(rc, 0, out); self.assertIn("UNSIGNED", out)

    def test_nvidia_signed_by_other_authority_fails_strict(self):
        bad = GOOD.replace("nvidia=MiOS Module Signing CA", "nvidia=akmods throwaway")
        rc, out = run(bad, True)
        self.assertEqual(rc, 1, out); self.assertIn("not the MiOS module authority", out)

    def test_absent_module_is_not_failure(self):
        rc, out = run("amdgpu=Fedora kernel signing key", True)
        self.assertEqual(rc, 0, out); self.assertIn("not present", out)


if __name__ == "__main__":
    unittest.main()
