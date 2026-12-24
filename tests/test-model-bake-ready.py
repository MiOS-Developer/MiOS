#!/usr/bin/env python3
# AI-hint: Exercise the model-bake readiness gate with complete and planted incomplete model sets, without host writes or downloads.
# AI-related: automation/73-model-prep.sh, usr/share/mios/mios.toml [llamacpp]
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class TestModelBakeReady(unittest.TestCase):
    LICENCE = "LICENCE-FIXTURE\n"

    def run_bake(self, spec, present=(), licence="", served=False, live=False):
        """Run the real stage. `served` makes the fake host serve a LICENSE and nothing else;
        self.shipped is the licence text the image would carry for head.gguf."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "automation/73-model-prep.sh"
            script.parent.mkdir()
            common = script.parent / "lib/common.sh"
            common.parent.mkdir()
            common.write_text("mios_log(){ echo \"$*\"; }; mios_ok(){ echo \"$*\"; }; "
                              "mios_skip(){ echo \"$*\"; }; mios_warn(){ echo \"$*\"; }; mios_err(){ echo \"$*\"; };\n")
            # Relocate every fixed FHS path in the fixture; execute the actual gate.
            source = (ROOT / "automation/73-model-prep.sh").read_text()
            for prefix in ("/usr/share/mios", "/usr/share/licenses", "/var/lib/mios", "/usr/lib/mios"):
                source = source.replace(prefix, str(root / prefix.lstrip("/")))
            script.write_text(source)
            models = root / "models"
            models.mkdir()
            (root / "usr/share/mios/vllm").mkdir(parents=True)
            (models / ".ready").touch()  # stale readiness must not survive failure
            for name in present:
                (models / name).write_bytes(b"GGUF fixture")
            binary = root / "bin"
            binary.mkdir()
            curl = binary / "curl"
            serve = (f"[[ \"${{@: -1}}\" != */org/repo/resolve/main/LICENSE ]] || "
                     f"{{ while (($#)); do [[ $1 != -o ]] || out=$2; shift; done; "
                     f"printf {self.LICENCE!r} > \"$out\"; exit 0; }}\n") if served else ""
            curl.write_text("#!/bin/bash\n" + serve + "printf 'DEVLOOP-PLANTED-DOWNLOAD-FAILURE\\n' >&2\nexit 22\n")
            curl.chmod(0o755)
            result = subprocess.run(["bash", str(script)], capture_output=True, text=True,
                                    env={**os.environ, "PATH": str(binary) + os.pathsep + os.environ["PATH"],
                                         "MIOS_LLAMACPP_MODELS_DIR": str(models),
                                         "MIOS_LLAMACPP_BAKE_MODELS": spec, "MIOS_SGLANG_BAKE_MODEL": "",
                                         "MIOS_LIVE_APPLY": str(int(live)),
                                         "MIOS_LLAMACPP_GGUF_HEAD_GGUF_LICENCE": licence})
            text = root / "usr/share/licenses/head/LICENSE"
            self.shipped = text.read_text() if text.is_file() else None
            return result, (models / ".ready").exists()

    def test_complete_required_set_is_ready(self):
        result, ready = self.run_bake("head.gguf=org/repo:head,embed.gguf=org/repo:embed",
                                      ("head.gguf", "embed.gguf"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(ready)

    def test_embedding_only_cannot_certify_missing_head(self):
        result, ready = self.run_bake("head.gguf=org/repo:head,embed.gguf=org/repo:embed", ("embed.gguf",))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("DEVLOOP-PLANTED-DOWNLOAD-FAILURE", result.stderr)
        self.assertIn("Incomplete GGUF bake: 1/2", result.stdout)
        self.assertFalse(ready)

    def test_malformed_required_entry_cannot_certify_ready(self):
        result, ready = self.run_bake("DEVLOOP-PLANTED-MALFORMED,embed.gguf=org/repo:embed", ("embed.gguf",))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Malformed entry", result.stdout)
        self.assertFalse(ready)

    def test_a_baked_licenseref_model_ships_its_licence(self):
        result, ready = self.run_bake("head.gguf=org/repo:head", ("head.gguf",), "LicenseRef-Test", served=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.shipped, ready), (self.LICENCE, True))

    def test_a_licenseref_model_without_its_licence_is_not_baked(self):
        result, ready = self.run_bake("head.gguf=org/repo:head", ("head.gguf",), "LicenseRef-Test")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("LicenseRef-Test", result.stdout)
        self.assertEqual((self.shipped, ready), (None, False))

    def test_an_spdx_model_needs_no_licence_text(self):
        result, ready = self.run_bake("head.gguf=org/repo:head", ("head.gguf",), "Apache-2.0")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.shipped, ready), (None, True))

    def test_a_live_host_keeps_its_lane_without_the_licence(self):
        result, ready = self.run_bake("head.gguf=org/repo:head", ("head.gguf",), "LicenseRef-Test", live=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("No LICENSE for head.gguf", result.stdout)
        self.assertTrue(ready)

    def test_every_served_gguf_names_its_licence(self):
        rows = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["llamacpp"]["gguf"]
        self.assertEqual([name for name, row in rows.items() if not row.get("licence")], [])
        # The LFM weights are baked, so their licence must take the LicenseRef path above.
        self.assertTrue(rows["lfm2-700m.gguf"]["licence"].startswith("LicenseRef-"))



class TestWindowsInstallEnvNames(unittest.TestCase):
    """build-mios.ps1 writes MIOS_* keys into MiOS-DEV's install.env; each must be a name the
    resolver emits (env-baseline.txt), or every consumer reading the canonical name sees nothing."""

    def test_install_env_keys_are_emitted_names(self):
        import re
        source = (ROOT / "build-mios.ps1").read_text(encoding="utf-8", errors="replace")
        loop = re.search(r'^for p in (.+); do$', source, re.M)
        self.assertIsNotNone(loop, "the install.env key loop is gone from build-mios.ps1")
        keys = re.findall(r'"(MIOS_[A-Z0-9_]+)=', loop.group(1))
        self.assertTrue(keys)
        baseline = (ROOT / "usr/share/mios/reference/env-baseline.txt").read_text()
        emitted = {line.split("=", 1)[0] for line in baseline.splitlines() if "=" in line}
        self.assertEqual([k for k in keys if k not in emitted], [], "install.env keys the resolver does not emit")

if __name__ == "__main__":
    unittest.main()
