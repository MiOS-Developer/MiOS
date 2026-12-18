#!/usr/bin/env python3
"""Task 1975: AI-plane units float ports through ${MIOS_PORTS_*} (SSOT [ports])."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
UNITS = ROOT / "usr/lib/systemd/system"
# unit -> (env var, [ports] key, placeholder key)
FLOATS = {
    "mios-opencode-gateway": ("MIOS_PORTS_OPENCODE_GATEWAY", "opencode_gateway"),
    "mios-hermes-browser-worker": ("HERMES_BROWSER_CDP_PORT", "chrome_cdp_worker"),
    "mios-finetune-serve": ("MIOS_FINETUNE_SERVE_PORT", "finetune_serve"),
}


def env_line(text, var):
    m = re.search(r"^Environment=%s=(.*)$" % re.escape(var), text, re.M)
    return m.group(1) if m else None


def toml_envs(unit):
    svc = TOML["units"][unit + ".service"]["Service"]
    out = []
    for k, v in svc.items():
        if k.startswith("Environment"):
            out += v if isinstance(v, list) else [v]
    return out


class AiPlanePorts(unittest.TestCase):
    def test_ports_key_exists(self):
        self.assertEqual(TOML["ports"]["finetune_serve"], TOML["finetune"]["serve_port"])

    def test_unit_files_and_toml_float(self):
        for unit, (var, key) in FLOATS.items():
            lit = TOML["ports"][key]
            want = "${MIOS_PORTS_%s:-%d}" % (key.upper(), lit)
            got = env_line((UNITS / (unit + ".service")).read_text(), var)
            self.assertEqual(got, want, unit)
            self.assertIn("%s=%s" % (var, want), toml_envs(unit), unit)

    def test_no_bare_literal(self):
        bare = re.compile(r"^(Environment=\w*(PORT)\w*=)(\d{4,5})$", re.M)
        for unit in FLOATS:
            self.assertIsNone(bare.search((UNITS / (unit + ".service")).read_text()), unit)

    def test_negative_control_detects_literal(self):
        bare = re.compile(r"^Environment=\w*PORT\w*=\d{4,5}$", re.M)
        self.assertTrue(bare.search("Environment=HERMES_BROWSER_CDP_PORT=9223"))
        self.assertFalse(bare.search("Environment=X_PORT=${MIOS_PORTS_X:-9223}"))

    def test_hermes_worker_ports_already_float(self):
        t = (UNITS / "hermes-worker.service").read_text()
        self.assertIn("API_SERVER_PORT=${MIOS_PORTS_HERMES:-", t)
        self.assertIn("${MIOS_PORTS_CHROME_CDP_WORKER:-", t)


if __name__ == "__main__":
    unittest.main()
