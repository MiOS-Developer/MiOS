#!/usr/bin/env python3
# AI-hint: task_3587 -- mios-agents.service carries no literal lane-B model (it reads [frontier].lane_b_model); mios-cockpit-link.socket's header names no port number.
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNIT = ROOT / "usr/lib/systemd/system/mios-agents.service"
SOCK = ROOT / "usr/lib/systemd/system/mios-cockpit-link.socket"
TOML = ROOT / "usr/share/mios/mios.toml"


def agents_problems(text, model):
    """Violations of 'the lane-B model comes from the SSOT'."""
    out = []
    if model in text:
        out.append("literal model name")
    if re.search(r'^Environment="?MIOS_FRONTIER_LANE_B_MODEL=', text, re.M):
        out.append("literal Environment= supply")
    if not re.search(r"^ExecStartPre=.*mios-toml-get frontier lane_b_model", text, re.M):
        out.append("no SSOT read")
    if not re.search(r"^EnvironmentFile=-?/run/mios-agents-frontier\.env", text, re.M):
        out.append("read value not loaded")
    return out


def socket_header_ports(text):
    return [
        l
        for l in text.splitlines()
        if l.startswith("#") and re.search(r"(?:\bports?\s+\d{2,5}\b|:\d{4,5}\b)", l, re.I)
    ]


def socket_header_problems(text):
    header = "\n".join(line for line in text.splitlines() if line.startswith("#"))
    required = ("[ports].cockpit", "[ports].cockpit_link")
    return [f"header omits {key}" for key in required if key not in header]


class Task3587(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ssot = tomllib.loads(TOML.read_text())
        cls.model = cls.ssot["frontier"]["lane_b_model"]

    def test_unit_has_no_literal_and_reads_ssot(self):
        self.assertEqual(agents_problems(UNIT.read_text(), self.model), [])

    def test_projection_matches_unit(self):
        svc = self.ssot["units"]["mios-agents.service"]["Service"]
        self.assertNotIn(self.model, str(svc))
        self.assertIn("-/run/mios-agents-frontier.env", svc["EnvironmentFile"])
        self.assertTrue(any("mios-toml-get frontier lane_b_model" in c for c in svc["ExecStartPre"]))

    def test_socket_header_names_no_port_number(self):
        self.assertEqual(socket_header_ports(SOCK.read_text()), [])
        self.assertEqual(socket_header_problems(SOCK.read_text()), [])
        self.assertIn("cockpit", self.ssot["ports"])
        self.assertIn("cockpit_link", self.ssot["ports"])

    def test_negatives(self):
        good = UNIT.read_text()
        bad = good.replace("[Service]\n", '[Service]\nEnvironment="MIOS_FRONTIER_LANE_B_MODEL=%s"\n' % self.model, 1)
        bad_problems = agents_problems(bad, self.model)
        self.assertIn("literal model name", bad_problems)
        self.assertIn("literal Environment= supply", bad_problems)
        self.assertIn("no SSOT read", agents_problems(good.replace("lane_b_model", "x"), self.model))
        self.assertIn(
            "read value not loaded",
            agents_problems(good.replace("EnvironmentFile=-/run/mios-agents-frontier.env", ""), self.model),
        )
        self.assertTrue(socket_header_ports("# AI-hint: listens on port 8091\n"))
        self.assertTrue(socket_header_ports("# AI-hint: listens on :8120\n"))
        header_missing = socket_header_problems("# Cockpit listeners use canonical ports\n")
        self.assertIn("header omits [ports].cockpit", header_missing)
        self.assertIn("header omits [ports].cockpit_link", header_missing)


if __name__ == "__main__":
    unittest.main()
