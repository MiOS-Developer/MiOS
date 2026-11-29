#!/usr/bin/env python3
# AI-hint: Asserts the session selector's streaming contract: every [streaming.hosts.*] surface declares a moonlight:// or steam:// launch hint whose only tokens are {host} and {port}, whose {port} is a [ports] key the surface opens over TCP on the tailnet, and whose key names, environment names, verb and JSON object type are documented where the selector reads them (the verb's output itself is tools/native/mios-gen/src/stream_hosts.rs's tests).
# AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/stream_hosts.rs, usr/share/doc/mios/manual/ch80-hardware-video-encoding.md
# AI-doc: usr/share/doc/mios/manual/tests.md
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOC = ROOT / "usr/share/doc/mios/manual/ch80-hardware-video-encoding.md"


def ssot() -> dict:
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


def tcp_ports(ports: dict, spec: dict) -> set:
    out = set()
    for entry in spec.get("tcp", []):
        lo, _, hi = entry.partition("..")
        out |= set(range(ports[lo], ports[hi or lo] + 1))
    return out


class LaunchHints(unittest.TestCase):
    def setUp(self):
        self.d = ssot()
        self.hosts = self.d["streaming"]["hosts"]

    def test_every_surface_declares_its_scheme(self):
        schemes = {name: spec["launch_uri"].split("://", 1)[0] for name, spec in self.hosts.items()}
        self.assertEqual(schemes, {"mios-sunshine": "moonlight", "mios-steam-remote-play": "steam"})
        for spec in self.hosts.values():
            self.assertTrue(spec["launch_cli"].split(), "launch_cli is a command line")

    def test_templates_use_only_host_and_port(self):
        for name, spec in self.hosts.items():
            # launch_help is what a remote terminal prints instead of launching the client.
            self.assertTrue(spec.get("launch_help", "").strip(), "%s: launch_help" % name)
            for template in (spec["launch_uri"], spec["launch_cli"], spec["launch_help"]):
                rest = template.replace("{host}", "").replace("{port}", "")
                self.assertNotRegex(rest, r"[{}]", "%s: %s" % (name, template))
                if "{port}" in template:
                    self.assertIn("launch_port", spec, name)

    def test_the_moonlight_port_is_sunshines_base_and_reaches_the_tailnet(self):
        sun = self.hosts["mios-sunshine"]
        self.assertEqual(sun["launch_port"], "sunshine")
        self.assertIn(self.d["ports"]["sunshine"], tcp_ports(self.d["ports"], sun))
        self.assertIn("{host}", sun["launch_uri"])

    def test_the_contract_is_documented_where_the_selector_reads_it(self):
        doc = DOC.read_text()
        for name in ("[streaming].capability", "launch_uri", "launch_cli", "launch_port", "launch_help",
                     "mios-gen stream-hints", "mios.stream.launch_hint", "\"requires\""):
            self.assertIn(name, doc, name)
        for spec in self.hosts.values():
            self.assertIn(spec["launch_uri"], doc)
        # The selector also reads the hints from the resolved environment.
        self.assertIn("MIOS_STREAMING_HOSTS_MIOS_SUNSHINE_LAUNCH_URI", doc)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
