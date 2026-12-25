#!/usr/bin/env python3
# AI-hint: Task 2143 gate: mios-oscap-gate is a compiled Rust verb (tools/native/mios-oscap-gate) reproducing the retired python gate's count/exit code over golden fixtures; the libexec file is a pure shim; 86-oscap-compliance.sh drives it directly; SSOT lists the crate.
# AI-related: ../tools/native/mios-oscap-gate/, ../usr/libexec/mios/mios-oscap-gate, ../automation/86-oscap-compliance.sh
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
CRATE = os.path.join(ROOT, "tools/native/mios-oscap-gate")
SHIM = os.path.join(ROOT, "usr/libexec/mios/mios-oscap-gate")
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


def _read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


class Task2143(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin_dir = None
        if not os.path.isfile(os.path.join(CRATE, "Cargo.toml")):
            return
        tgt = os.environ.get("CARGO_TARGET_DIR")
        if not tgt:
            tgt = tempfile.mkdtemp(prefix="oscap2143-")
            cls.addClassCleanup(shutil.rmtree, tgt, True)
        env = dict(os.environ, CARGO_TARGET_DIR=tgt, CARGO_BUILD_JOBS="4",
                   PATH=TOOLCHAIN + os.pathsep + os.environ["PATH"])
        r = subprocess.run(["cargo", "build", "--offline", "--release", "-p", "mios-oscap-gate"],
                           cwd=os.path.join(ROOT, "tools/native"), env=env,
                           capture_output=True, text=True)
        if r.returncode == 0:
            cls.bin_dir = os.path.join(tgt, "x86_64-unknown-linux-musl", "release")
        else:
            sys.stderr.write(r.stderr[-2000:])

    def run_shim(self, args, bin_dir):
        env = dict(os.environ, MIOS_NATIVE_BIN_DIR=bin_dir or "/nonexistent-dir")
        return subprocess.run([sys.executable, SHIM] + args, env=env,
                              capture_output=True, text=True)

    def test_crate_registered(self):
        self.assertTrue(os.path.isfile(os.path.join(CRATE, "src/main.rs")))
        self.assertIn('"mios-oscap-gate"', _read("tools/native/Cargo.toml"))
        self.assertGreaterEqual(_read("usr/share/mios/mios.toml").count('"mios-oscap-gate"'), 2)

    def test_golden_parity_through_shim(self):
        self.assertIsNotNone(self.bin_dir, "compiled gate did not build")
        rows = [l.split() for l in open(os.path.join(CRATE, "tests/golden.txt"))]
        self.assertGreaterEqual(len(rows), 28)
        for row in rows:
            fx, gate = row[0], row[1]
            count, rc = ("", row[2]) if len(row) == 3 else (row[2], row[3])
            r = self.run_shim([os.path.join(CRATE, "tests/fixtures", fx), gate], self.bin_dir)
            self.assertEqual((r.stdout.strip(), str(r.returncode)), (count, rc), row)

    def test_negative_missing_or_bad_input_fails_closed(self):
        self.assertIsNotNone(self.bin_dir)
        r = self.run_shim(["/nonexistent/report.xml", "high"], self.bin_dir)
        self.assertEqual((r.returncode, r.stdout), (2, ""))
        r = self.run_shim([], self.bin_dir)
        self.assertEqual(r.returncode, 2)
        # no native binary anywhere reachable -> fail closed, never "clean"
        env = {k: v for k, v in os.environ.items() if k != "CARGO_TARGET_DIR"}
        env.update(MIOS_NATIVE_BIN_DIR="/nonexistent-dir", MIOS_ROOT="/nonexistent-root")
        fx = os.path.join(CRATE, "tests/fixtures/xccdf-clean.xml")
        r = subprocess.run([sys.executable, SHIM, fx], env=env, capture_output=True, text=True)
        if not os.path.exists("/usr/bin/mios-oscap-gate"):
            self.assertEqual(r.returncode, 2)

    def test_shim_has_no_parser(self):
        body = _read("usr/libexec/mios/mios-oscap-gate")
        self.assertNotIn("xml.etree", body)
        self.assertIn("os.execv", body)

    def test_build_script_runs_gate_directly(self):
        sh = _read("automation/86-oscap-compliance.sh")
        self.assertNotIn('python3 "$GATE_BIN"', sh)
        self.assertIn('"$GATE_BIN" "$ARF" "$SEVERITY"', sh)


if __name__ == "__main__":
    unittest.main()
