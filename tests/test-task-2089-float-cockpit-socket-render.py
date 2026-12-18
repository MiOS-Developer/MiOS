#!/usr/bin/env python3
"""Task 2089: cockpit socket bind addresses and ports float through the bake-time renderer."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UNITS = ["usr/lib/systemd/system/cockpit.socket.d/listen.conf",
         "usr/lib/systemd/system/mios-cockpit-link.socket"]
LITERAL = re.compile(r"^ListenStream=\d+\.\d+\.\d+\.\d+:", re.M)


def renderer():
    for c in ["/usr/libexec/mios/mios-render-quadlets",
              os.path.join(ROOT, "tools/native/target/release/mios-render-quadlets"),
              os.path.join(ROOT, "tools/native/target/debug/mios-render-quadlets")]:
        if os.access(c, os.X_OK):
            return c


def read(p):
    with open(os.path.join(ROOT, p)) as f:
        return f.read()


class FloatCockpitSockets(unittest.TestCase):
    def test_sources_carry_no_literal_bind(self):
        for u in UNITS:
            self.assertIsNone(LITERAL.search(read(u)), u)
        toml = read("usr/share/mios/mios.toml")
        self.assertNotIn("'0.0.0.0:9090'", toml)
        self.assertNotRegex(toml, r'ListenStream = \["0\.0\.0\.0:')

    def test_literal_detector_catches_regression(self):
        self.assertTrue(LITERAL.search("ListenStream=0.0.0.0:9090\n"))
        self.assertIsNone(LITERAL.search("ListenStream=${MIOS_NETWORK_BIND_ALL:-0.0.0.0}:${MIOS_PORTS_COCKPIT:-8110}\n"))

    def test_render_bakes_original_values(self):
        r = renderer()
        if not r:
            self.skipTest("no mios-render-quadlets binary")
        with tempfile.TemporaryDirectory() as d:
            shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"),
                        os.path.join(d, "mios.toml"))
            os.makedirs(os.path.join(d, "usr/share/mios"))
            os.replace(os.path.join(d, "mios.toml"), os.path.join(d, "usr/share/mios/mios.toml"))
            for u in UNITS:
                os.makedirs(os.path.dirname(os.path.join(d, u)), exist_ok=True)
                shutil.copy(os.path.join(ROOT, u), os.path.join(d, u))
            p = subprocess.run([r, "--root", d], capture_output=True, text=True)
            self.assertEqual(p.returncode, 0, p.stderr)
            lc = open(os.path.join(d, UNITS[0])).read()
            sk = open(os.path.join(d, UNITS[1])).read()
            self.assertIn("ListenStream=0.0.0.0:9090\n", lc)
            self.assertIn("ListenStream=0.0.0.0:8110\n", sk)
            self.assertIn("ListenStream=0.0.0.0:8120\n", sk)
            self.assertNotIn("${", lc + sk)


if __name__ == "__main__":
    unittest.main()
