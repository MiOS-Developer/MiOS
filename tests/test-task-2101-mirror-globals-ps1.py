#!/usr/bin/env python3
"""Task 2101: PowerShell globals mirror SSOT internal ports and network defaults."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GEN = ROOT / "tools/native/target/debug/mios-gen"
PORT_DEFAULTS = {
    "MIOS_PORTS_CRAWL4AI_INTERNAL": "11235",
    "MIOS_PORTS_FIRECRAWL_INTERNAL": "3002",
    "MIOS_PORTS_FORGE_INTERNAL": "3000",
    "MIOS_PORTS_PGVECTOR_INTERNAL": "5432",
    "MIOS_PORTS_REGISTRY_INTERNAL": "5000",
    "MIOS_PORTS_SEARXNG_INTERNAL": "8888",
}
NETWORK_DEFAULTS = {
    "MIOS_NETWORK_LOOPBACK": "'127.0.0.1'",
    "MIOS_NETWORK_BIND_ALL": "'0.0.0.0'",
    "MIOS_NETWORK_TAILNET_LITERAL_ALLOW": "'100.100.100.100,100.64.0.1'",
}


def render_check(root):
    return subprocess.run([str(GEN), "render-globals", "--root", str(root), "--check"],
                          capture_output=True, text=True)


class GlobalsPsMirror(unittest.TestCase):
    def test_ps1_exports_internal_ports_and_network_defaults(self):
        ps = (ROOT / "automation/lib/globals.ps1").read_text(encoding="utf-8")
        for name, default in {**PORT_DEFAULTS, **NETWORK_DEFAULTS}.items():
            with self.subTest(name=name):
                line = next((line for line in ps.splitlines()
                             if line.startswith(f"$script:{name} = if ($env:{name})")), None)
                self.assertIsNotNone(line, name)
                default_forms = (f"else {{ {default} }}", f"-Default ({default})")
                self.assertTrue(any(form in line for form in default_forms), line)

    def test_generated_twins_match_ssot_and_ps_drift_is_rejected(self):
        self.assertTrue(GEN.is_file(), "build mios-gen before running this focused test")
        clean = render_check(ROOT)
        self.assertEqual(clean.returncode, 0, clean.stderr)
        self.assertIn("both resolvers match SSOT", clean.stdout)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            for rel in ("usr/share/mios/mios.toml", "automation/lib/globals.sh",
                        "automation/lib/globals.ps1"):
                target = root / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / rel, target)
            twin = root / "automation/lib/globals.ps1"
            lines = twin.read_bytes().splitlines(keepends=True)
            key = b"$script:MIOS_PORTS_CRAWL4AI_INTERNAL ="
            index = next(i for i, line in enumerate(lines) if line.startswith(key))
            self.assertIn(b"else { 11235 }", lines[index])
            lines[index] = lines[index].replace(b"else { 11235 }", b"else { 11236 }")
            twin.write_bytes(b"".join(lines))

            drift = render_check(root)
            self.assertNotEqual(drift.returncode, 0, drift.stdout + drift.stderr)
            self.assertIn("automation/lib/globals.ps1", drift.stderr)


if __name__ == "__main__":
    unittest.main()
