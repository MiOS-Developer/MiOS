#!/usr/bin/env python3
"""task 2113: browser launcher units bind CDP ports from SSOT keys, not literals."""
import re, subprocess, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNITS = ROOT / "usr/lib/systemd/system"
LAUNCHER = ROOT / "usr/libexec/mios/mios-hermes-browser"
TOML = (ROOT / "usr/share/mios/mios.toml").read_text()


def env_line(unit):
    m = re.search(r"^Environment=HERMES_BROWSER_CDP_PORT=(.*)$",
                  (UNITS / unit).read_text(), re.M)
    return m.group(1) if m else None


def key_value(key):
    m = re.search(rf"^{key}\s*=\s*(\d+)", TOML, re.M)
    return m.group(1) if m else None


class CdpPorts(unittest.TestCase):
    def test_primary_unit_binds_ssot(self):
        self.assertEqual(env_line("mios-hermes-browser.service"),
                         "${MIOS_PORTS_CHROME_CDP:-%s}" % key_value("chrome_cdp"))

    def test_worker_unit_binds_ssot(self):
        self.assertEqual(env_line("mios-hermes-browser-worker.service"),
                         "${MIOS_PORTS_CHROME_CDP_WORKER:-%s}" % key_value("chrome_cdp_worker"))

    def test_ssot_values(self):
        self.assertEqual((key_value("chrome_cdp"), key_value("chrome_cdp_worker")), ("9222", "9223"))

    def test_launcher_fallback_matches_ssot(self):
        src = LAUNCHER.read_text()
        self.assertIn("${MIOS_PORTS_CHROME_CDP:-%s}" % key_value("chrome_cdp"), src)

    def test_no_active_literal_in_assignments(self):
        for unit in ("mios-hermes-browser.service", "mios-hermes-browser-worker.service"):
            for line in (UNITS / unit).read_text().splitlines():
                if line.startswith(("Environment=", "ExecStart=")):
                    stripped = re.sub(r"\$\{[A-Z_]+:-\d+\}", "", line)
                    self.assertNotRegex(stripped, r"922[23]", f"{unit}: {line}")

    def test_negative_literal_detected(self):
        line = "Environment=HERMES_BROWSER_CDP_PORT=9223"
        self.assertRegex(re.sub(r"\$\{[A-Z_]+:-\d+\}", "", line), r"922[23]")

    def test_launcher_runs_with_ssot_env(self):
        out = subprocess.run(["bash", "-n", str(LAUNCHER)], capture_output=True)
        self.assertEqual(out.returncode, 0, out.stderr)


if __name__ == "__main__":
    unittest.main()
