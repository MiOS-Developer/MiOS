#!/usr/bin/env python3
# AI-hint: task_1630 test: `miosd healthcheck` fails the check when Hermes is down or an installed core unit is inactive, degrades open when units are absent, and wanted.d (warn-only) wires it.
# AI-related: src/mios-rs/miosd/src/healthcheck.rs, usr/lib/greenboot/check/wanted.d/45-mios-healthcheck.sh, usr/share/mios/mios.toml
"""Drives the real miosd binary (built once into a scratch target dir) with stub systemctl and a local Hermes."""
import http.server, os, pathlib, subprocess, tempfile, threading, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
SCRIPT = ROOT / "usr/lib/greenboot/check/wanted.d/45-mios-healthcheck.sh"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1630/target")


def miosd():
    exe = os.environ.get("MIOSD_BIN")
    if exe:
        return exe
    rustc = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
    env = dict(os.environ, PATH=f"{rustc}:{os.environ['PATH']}", CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS="4")
    subprocess.run(["cargo", "build", "-q", "-p", "miosd", "--bin", "miosd"],
                   cwd=ROOT / "src/mios-rs", env=env, check=True)
    return f"{TARGET}/debug/miosd"


class Ok(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b"{}")
    def log_message(self, *a): pass


class Healthcheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = miosd()

    def run_hc(self, units, port):
        """units: name -> 'active' | 'inactive' | missing (not-found)."""
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            ssot = d / "mios.toml"
            ssot.write_text('[ports]\nhermes = 1\n[greenboot.healthcheck]\n'
                            'core_units = ["core.service"]\nhermes_unit = "hermes.service"\nwait_secs = 0\n')
            sc = d / "systemctl"
            lines = "\n".join(f'  {k}) echo loaded; echo {v};;' for k, v in units.items())
            sc.write_text(f'#!/usr/bin/env bash\ncase "${{@: -1}}" in\n{lines}\n  *) echo not-found; echo inactive;;\nesac\n')
            sc.chmod(0o755)
            env = dict(os.environ, MIOS_HEALTHCHECK_SSOT=str(ssot), MIOS_HEALTHCHECK_SYSTEMCTL=str(sc),
                       MIOS_PORT_HERMES=str(port))
            return subprocess.run([self.bin, "healthcheck"], env=env, capture_output=True, text=True)

    def test_hermes_up_and_core_active_is_green(self):
        srv = http.server.HTTPServer(("127.0.0.1", 0), Ok)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.shutdown)
        r = self.run_hc({"core.service": "active", "hermes.service": "active"}, srv.server_port)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("Hermes answers", r.stdout)

    def test_hermes_down_marks_boot_red(self):
        s = http.server.HTTPServer(("127.0.0.1", 0), Ok); port = s.server_port; s.server_close()
        r = self.run_hc({"core.service": "active", "hermes.service": "active"}, port)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Hermes did not answer", r.stderr)

    def test_installed_core_unit_inactive_is_red(self):
        r = self.run_hc({"core.service": "inactive"}, 1)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("core.service installed but not active", r.stderr)

    def test_absent_units_degrade_open(self):
        r = self.run_hc({}, 1)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("skip", r.stdout)


class Wiring(unittest.TestCase):
    def test_required_script_runs_healthcheck_and_is_listed(self):
        self.assertIn("healthcheck", SCRIPT.read_text())
        self.assertTrue(os.access(SCRIPT, os.X_OK))
        t = tomllib.loads(TOML.read_text())["greenboot"]
        self.assertIn(SCRIPT.name, t["wanted"]["scripts"])
        # required.d must never depend on the AI plane: the SLA check stays warn-only.
        self.assertNotIn(SCRIPT.name, t["required"]["scripts"])
        hc = t["healthcheck"]
        self.assertTrue(hc["core_units"] and hc["hermes_unit"])
        body = SCRIPT.read_text()
        for m in t["required"]["forbidden_markers"]:
            self.assertNotIn(m, body)

    def test_78_stays_thin(self):
        text = (ROOT / "automation/78-greenboot.sh").read_text()
        self.assertNotIn("curl", text)
        self.assertLess(len(text.splitlines()), 45)


if __name__ == "__main__":
    unittest.main()
