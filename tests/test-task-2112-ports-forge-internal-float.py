#!/usr/bin/env python3
"""task_2112: [ports].forge_internal=3000 exists and no active localhost:3000 literal remains."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = [
    "usr/lib/systemd/system/mios-forge-firstboot.service",
    "usr/lib/systemd/system/mios-git-root-init.service",
    "usr/libexec/mios/git-root-init.sh",
    "usr/libexec/mios/forge-firstboot.sh",
]
LITERAL = re.compile(r"(?:localhost|127\.0\.0\.1):3000")
FALLBACK = re.compile(r"\$\{MIOS_PORT_FORGE_INTERNAL:-3000\}")


def bare_literals(text):
    return [l for l in text.splitlines() if LITERAL.search(l)]


class ForgeInternal(unittest.TestCase):
    def test_key_present(self):
        ports = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["ports"]
        self.assertEqual(ports.get("forge_internal"), 3000)
        self.assertNotEqual(ports["forge_internal"], ports["forge_http"])

    def test_no_bare_literal_in_producers(self):
        for f in FILES:
            self.assertEqual(bare_literals((ROOT / f).read_text()), [], f)

    def test_unit_uses_floated_fallback(self):
        t = (ROOT / FILES[0]).read_text()
        self.assertRegex(t, FALLBACK)

    def test_category_pin_and_non_addressable(self):
        d = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertEqual(d["ports"]["categories"]["forge"]["pinned"].get("forge_internal"), 3000)
        self.assertIn("forge_internal", d["urls"]["non_addressable"])
        # internal bind is recognised as an *_internal port by the container-port gate
        internal = {k for k, v in d["ports"].items() if k.endswith("_internal") and isinstance(v, int)}
        self.assertIn("forge_internal", internal)
        self.assertNotIn("forge_http", internal)

    def test_scanner_negative_cases(self):
        self.assertTrue(bare_literals("git origin http://localhost:3000/x"))
        self.assertTrue(bare_literals("curl 127.0.0.1:3000"))
        self.assertFalse(bare_literals("loopback ${MIOS_PORT_FORGE_INTERNAL:-3000}"))


if __name__ == "__main__":
    unittest.main()
