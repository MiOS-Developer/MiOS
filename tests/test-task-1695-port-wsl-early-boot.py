#!/usr/bin/env python3
"""task_1695: mios-wsl-{early,init} units invoke `miosd wsl <sub>` with a degrade-open bash fallback."""
import pathlib, re, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
UNITS = {"early": "wsl-early", "init": "wsl-init"}


def exec_start(sub):
    text = (ROOT / f"usr/lib/systemd/system/mios-wsl-{sub}.service").read_text()
    m = re.search(r"^ExecStart=(.*)$", text, re.M)
    return text, (m.group(1) if m else "")


def check(line, sub, script):
    """True when the line runs miosd wsl <sub> and falls back to the bash script."""
    return (f"/usr/bin/miosd wsl {sub}" in line and "||" in line
            and line.index(f"miosd wsl {sub}") < line.index(f"/usr/libexec/mios/{script}"))


class WslUnits(unittest.TestCase):
    def test_units_call_miosd_with_fallback(self):
        for sub, script in UNITS.items():
            with self.subTest(sub=sub):
                text, line = exec_start(sub)
                self.assertTrue(check(line, sub, script), line)
                self.assertIn("ConditionVirtualization=wsl", text)

    def test_early_unit_stays_unsandboxed(self):
        text, _ = exec_start("early")
        self.assertIsNone(re.search(r"^(PrivateTmp|ProtectSystem|ReadWritePaths)=", text, re.M))

    def test_negative_bash_only_or_no_fallback_rejected(self):
        self.assertFalse(check("/usr/libexec/mios/wsl-early", "early", "wsl-early"))
        self.assertFalse(check("/usr/bin/miosd wsl early", "early", "wsl-early"))
        self.assertFalse(check("/usr/libexec/mios/wsl-init || /usr/bin/miosd wsl init", "init", "wsl-init"))

    def test_fallback_runs_when_miosd_fails(self):
        _, line = exec_start("early")
        with tempfile.TemporaryDirectory() as d:
            marker = pathlib.Path(d) / "ran"
            stub = pathlib.Path(d) / "wsl-early"
            stub.write_text(f"#!/bin/sh\necho fallback > {marker}\n")
            stub.chmod(0o755)
            cmd = line.replace("/usr/libexec/mios/wsl-early", str(stub)).replace("/usr/bin/miosd", str(pathlib.Path(d) / "absent"))
            subprocess.run(["sh", "-c", cmd.replace("/bin/sh -c ", "", 1).strip("'")], check=True, stderr=subprocess.DEVNULL)
            self.assertTrue(marker.exists())


MIOSD = pathlib.Path("/var/tmp/mios-lane-x570-t1695/target/debug/miosd")


class UserUnitsAndSource(unittest.TestCase):
    def test_user_units_call_miosd_with_fallback(self):
        for unit, sub, script in (("mios-wsl-theme-bridge", "theme-bridge", "wsl-theme-bridge.sh"),
                                  ("mios-wslg-env", "wslg-env", "mios-wslg-env-import")):
            text = (ROOT / f"usr/lib/systemd/user/{unit}.service").read_text()
            line = re.search(r"^ExecStart=(.*)$", text, re.M).group(1)
            self.assertTrue(check(line, sub, script), line)

    def test_rust_module_registered_and_bash_has_tail(self):
        rs = ROOT / "src/mios-rs/miosd/src/wsl_boot.rs"
        self.assertTrue(rs.is_file())
        main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
        self.assertIn("mod wsl_boot;", main)
        self.assertIn("wsl_boot::run(action)", main)
        self.assertIn("--tail", (ROOT / "usr/libexec/mios/wsl-init").read_text())


@unittest.skipUnless(MIOSD.is_file(), "built miosd not present")
class Characterization(unittest.TestCase):
    """Run the built `miosd wsl` against a scratch root and compare with the bash."""

    def scratch(self, d):
        r = pathlib.Path(d)
        for p in ("usr/lib", "etc", "run/WSL", "dev", "mnt/wslg", "tmp", "usr/libexec/mios"):
            (r / p).mkdir(parents=True, exist_ok=True)
        (r / "usr/lib/wsl.conf").write_text("[boot]\nsystemd=true\n")
        return r

    def test_init_restores_wsl_conf_and_links_x11(self):
        with tempfile.TemporaryDirectory() as d:
            r = self.scratch(d)
            (r / "etc/wsl.conf").write_text("drifted\n")
            subprocess.run([MIOSD, "wsl", "init", "--root", str(r)], check=True, capture_output=True,
                           env={"PATH": "/usr/bin:/bin"})
            self.assertEqual((r / "etc/wsl.conf").read_text(), "[boot]\nsystemd=true\n")
            self.assertEqual(oct((r / "etc/wsl.conf").stat().st_mode & 0o777), "0o644")
            self.assertTrue(list((r / "etc").glob("wsl.conf.drifted-*")))
            self.assertEqual((r / "tmp/.X11-unix").readlink().as_posix(), "/mnt/wslg/.X11-unix")

    def test_early_marker_and_negative_not_wsl(self):
        with tempfile.TemporaryDirectory() as d:
            r = self.scratch(d)
            subprocess.run([MIOSD, "wsl", "early", "--root", str(r)], check=True, capture_output=True)
            self.assertTrue((r / "run/mios-is-wsl").is_file())
        with tempfile.TemporaryDirectory() as d:
            r = pathlib.Path(d)
            (r / "run").mkdir()
            subprocess.run([MIOSD, "wsl", "early", "--root", str(r)], check=True, capture_output=True,
                           env={"PATH": "/nonexistent"})
            self.assertFalse((r / "run/mios-is-wsl").exists())

    def test_early_refuses_symlink_marker(self):
        with tempfile.TemporaryDirectory() as d:
            r = self.scratch(d)
            (r / "run/mios-is-wsl").symlink_to("/nonexistent")
            p = subprocess.run([MIOSD, "wsl", "early", "--root", str(r)], capture_output=True, text=True)
            self.assertEqual(p.returncode, 0)
            self.assertIn("refused WSL runtime marker", p.stderr)


if __name__ == "__main__":
    unittest.main()
