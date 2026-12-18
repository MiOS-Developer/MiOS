#!/usr/bin/env python3
"""task_1969: ListenStream in the cockpit socket family floats from [ports]."""
import re, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SYSTEM = ROOT / "usr/lib/systemd/system"
FAMILY = [SYSTEM / "mios-cockpit-link.socket", SYSTEM / "cockpit.socket.d/listen.conf"]
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
PH = re.compile(r"\$\{MIOS_PORTS_([A-Z_]+)(?::-[^}]*)?\}")
BIND = re.compile(r"\$\{MIOS_NETWORK_BIND_ALL(?::-([^}]*))?\}")


def listen(text):
    return [l.split("=", 1)[1] for l in text.splitlines() if l.startswith("ListenStream=")]


def render(text, ports):
    text = BIND.sub(lambda m: m.group(1) or "0.0.0.0", text)
    return PH.sub(lambda m: str(ports[m.group(1).lower()]), text)


class ListenStreamFloats(unittest.TestCase):
    def test_no_bare_port_literal(self):
        for f in FAMILY:
            for v in listen(f.read_text()):
                self.assertFalse(re.search(r":\d+$", v), f"{f.name}: bare port in {v!r}")
        for f in sorted(SYSTEM.glob("*.socket")) + sorted(SYSTEM.glob("cockpit.socket.d/*.conf")):
            self.assertNotRegex(f.read_text(), r"(?m)^ListenStream=(0\.0\.0\.0:)?[0-9]+$", f.name)

    def test_placeholders_resolve_to_ports_table(self):
        ports = TOML["ports"]
        for f in FAMILY:
            for v in listen(f.read_text()):
                if not v:
                    continue
                m = PH.search(v)
                self.assertIsNotNone(m, f"{f.name}: {v!r}")
                self.assertIn(m.group(1).lower(), ports)
        self.assertEqual(render("ListenStream=0.0.0.0:${MIOS_PORTS_COCKPIT_LINK}", ports),
                         f"ListenStream=0.0.0.0:{ports['cockpit_link']}")

    def test_port_change_moves_listener(self):
        ports = dict(TOML["ports"], cockpit_internal=19090)
        out = render((SYSTEM / "cockpit.socket.d/listen.conf").read_text(), ports)
        self.assertIn("ListenStream=0.0.0.0:19090", out)
        self.assertNotIn("9090\n", out.replace("19090", ""))

    def test_toml_matches_files(self):
        units = TOML["units"]
        self.assertEqual(units["cockpit.socket.d/listen.conf"]["Socket"]["ListenStream"],
                         ["", "${MIOS_NETWORK_BIND_ALL:-0.0.0.0}:${MIOS_PORTS_COCKPIT_INTERNAL:-9090}"])
        self.assertEqual(listen((SYSTEM / "cockpit.socket.d/listen.conf").read_text()),
                         ["", "${MIOS_NETWORK_BIND_ALL:-0.0.0.0}:${MIOS_PORTS_COCKPIT_INTERNAL:-9090}"])

    def test_negative_literal_detected(self):
        self.assertTrue(re.search(r":\d+$", listen("[Socket]\nListenStream=0.0.0.0:9090\n")[0]))
        self.assertRaises(KeyError, render, "${MIOS_PORTS_NOPE}", TOML["ports"])


if __name__ == "__main__":
    sys.exit(unittest.main())
