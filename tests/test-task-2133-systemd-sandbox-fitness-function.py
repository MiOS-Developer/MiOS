#!/usr/bin/env python3
# AI-hint: Task 2133 -- the sandbox lint exists, the SSOT declares its floor, and a bare new unit fails it.
import os, shutil, subprocess, tempfile, unittest, tomllib, atexit
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("MIOS_UNIT_SANDBOX_LINT") or next((p for p in (
    os.path.join(os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2133/target"), "x86_64-unknown-linux-musl/debug/mios-unit-sandbox-lint"),
    os.path.join(ROOT, "tools/native/target/release/mios-unit-sandbox-lint"),
    os.path.join(ROOT, "tools/native/target/debug/mios-unit-sandbox-lint")) if os.path.exists(p)), None)
GOOD = "[Service]\nExecStart=/bin/true\nNoNewPrivileges=true\nProtectSystem=strict\nPrivateTmp=true\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE\nSystemCallFilter=@system-service\n"

def scratch(extra):
    d = tempfile.mkdtemp(prefix="mios-sbx-")
    atexit.register(shutil.rmtree, d, True)
    os.makedirs(f"{d}/usr/share/mios")
    shutil.copytree(f"{ROOT}/usr/lib/systemd/system", f"{d}/usr/lib/systemd/system")
    shutil.copy(f"{ROOT}/usr/share/mios/mios.toml", f"{d}/usr/share/mios/mios.toml")
    for n, t in extra.items():
        open(f"{d}/usr/lib/systemd/system/{n}", "w").write(t)
    return d

def lint(d):
    return subprocess.run([BIN, "--root", d], capture_output=True, text=True)

class T(unittest.TestCase):
    def test_ssot_and_wiring(self):
        c = tomllib.load(open(f"{ROOT}/usr/share/mios/mios.toml", "rb"))["security"]["unit_sandbox"]
        self.assertIn("NoNewPrivileges=true", c["floor"])
        self.assertIn("hermes-worker.service", c["exempt"])
        self.assertLessEqual(len(c["baseline"]), c["max_baseline"])
        self.assertIn("check_unit_sandbox_floor", open(f"{ROOT}/automation/98-drift-checks.sh").read())

    def test_behaviour(self):
        self.assertTrue(BIN, "mios-unit-sandbox-lint is not built")
        # the real tree is green
        r = lint(ROOT); self.assertEqual(r.returncode, 0, r.stderr)
        # a compliant new unit passes
        d = scratch({"mios-new-good.service": GOOD}); self.assertEqual(lint(d).returncode, 0)
        # negatives: a bare unit fails, naming it; a missing directive fails; an unbounded cap set fails
        for name, body in {"mios-new-bare.service": "[Service]\nExecStart=/bin/true\n",
                           "mios-new-nonp.service": GOOD.replace("NoNewPrivileges=true", "NoNewPrivileges=false"),
                           "mios-new-caps.service": GOOD.replace("CAP_NET_BIND_SERVICE", "~")}.items():
            d = scratch({name: body}); r = lint(d)
            self.assertEqual(r.returncode, 1, name); self.assertIn(name, r.stderr)
        # a oneshot is not long-running; the SSOT-exempt hermes-worker deviation is honoured
        self.assertEqual(lint(scratch({"mios-new-once.service": "[Service]\nType=oneshot\nExecStart=/bin/true\n"})).returncode, 0)
        self.assertEqual(lint(scratch({"hermes-worker.service": GOOD.replace("NoNewPrivileges=true", "NoNewPrivileges=false")})).returncode, 0)

if __name__ == "__main__":
    unittest.main()
