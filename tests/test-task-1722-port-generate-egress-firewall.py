#!/usr/bin/env python3
"""Task 1722: egress-firewall generator is native (mios-gen) and validates input.

The Rust port already lives in tools/native/mios-gen (`egress-firewall`); the
remaining requirement is that a malformed CIDR / port in [security.egress].allow
is rejected with a diagnostic instead of being emitted as a live nft rule.

Binary: $MIOS_GEN_BIN, else built from this tree into $CARGO_TARGET_DIR
(default /var/tmp/mios-lane-x570-t1722/target).
"""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUSTUP_BIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def gen_bin():
    env_bin = os.environ.get("MIOS_GEN_BIN")
    if env_bin:
        return env_bin
    target = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1722/target")
    env = dict(os.environ, CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=target,
               PATH=RUSTUP_BIN + os.pathsep + os.environ.get("PATH", ""))
    subprocess.run(["cargo", "build", "--release", "--manifest-path",
                    str(ROOT / "tools/native/mios-gen/Cargo.toml")],
                   env=env, check=True, capture_output=True)
    return str(Path(target) / "release/mios-gen")


class EgressFirewall(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = gen_bin()

    def run_gen(self, allow, *extra):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            toml = root / "usr/share/mios/mios.toml"
            toml.parent.mkdir(parents=True)
            items = ", ".join('"%s"' % a for a in allow)
            toml.write_text('[security.egress]\nmode = "enforce"\nallow = [%s]\n' % items)
            r = subprocess.run([self.bin, "egress-firewall", "--root", str(root), *extra],
                               capture_output=True, text=True,
                               env={k: v for k, v in dict(os.environ, MIOS_AGENT_USER="mios").items()
                                    if k not in ("MIOS_TOML", "MIOS_EGRESS_OUT")})
            out = root / "usr/share/mios/security/egress.nft"
            return r, (out.read_text() if out.exists() else None)

    def test_valid_cidrs_emit_rules(self):
        r, text = self.run_gen(["10.0.0.0/8", "192.168.1.5", "fd00::/8"])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ip daddr { 10.0.0.0/8, 192.168.1.5 } accept", text)
        self.assertIn("ip6 daddr { fd00::/8 } accept", text)

    def test_bad_cidr_rejected(self):
        for bad in ("10.0.0.0/33", "300.1.1.1", "10.0.0.0/8; drop", "fd00::/129", "not-a-net"):
            with self.subTest(bad=bad):
                r, text = self.run_gen(["10.0.0.0/8", bad])
                self.assertNotEqual(r.returncode, 0, "accepted %r" % bad)
                self.assertIsNone(text, "rule file written for %r" % bad)

    def test_bad_port_rejected(self):
        for bad in ("10.0.0.0/8:70000", "10.0.0.0/8:abc"):
            with self.subTest(bad=bad):
                r, text = self.run_gen([bad])
                self.assertNotEqual(r.returncode, 0, "accepted %r" % bad)
                self.assertIsNone(text)

    def test_python_generator_gone(self):
        self.assertFalse((ROOT / "tools/generate-egress-firewall.py").exists())


if __name__ == "__main__":
    unittest.main()
