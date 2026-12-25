#!/usr/bin/env python3
"""task_1650: the last small SSOT-to-config emitters live in `miosd render-*`.

Static contract (always runs): miosd defines render-sshd / render-dropins /
render-hostname / render-locale, and the four bash phases are shims that
dispatch to them without emitting config themselves.
Live parity (runs when a miosd binary exists: MIOS_MIOSD_BIN, or a cargo
target dir): hostname and drop-in fanout against a scratch root.
Run: python3 tests/test-task-1650-sweep-last-small-ssot.py
"""
import os, re, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MAIN_RS = ROOT / "src/mios-rs/miosd/src/main.rs"
MODULE = ROOT / "src/mios-rs/miosd/src/render_small.rs"
PHASES = {
    "render-sshd": "automation/46-sshd-port.sh",
    "render-dropins": "automation/48-mios-dropin-fanout.sh",
    "render-hostname": "automation/12-hostname.sh",
    "render-locale": "automation/10-locale-theme.sh",
}
VARIANT = {"render-sshd": "RenderSshd", "render-dropins": "RenderDropins",
           "render-hostname": "RenderHostname", "render-locale": "RenderLocale"}
ANY_OF = "usr/share/mios/dropins/blade-any-mios-llm-light.conf"
# config written by the shell itself: redirection into a file, heredoc python, install of a literal
EMITTER = re.compile(r"flatpak override|(printf|echo|cat)\b[^\n|]*>\s*[\"$/]|python3\s+-\s*<<|<<\s*'?EOF")


def has_bash_emitter(text):
    return any(EMITTER.search(l) for l in text.splitlines() if not l.lstrip().startswith("#"))


def find_miosd():
    for c in [os.environ.get("MIOS_MIOSD_BIN", ""),
              "/var/tmp/mios-lane-x570-t1650/target/release/miosd",
              "/var/tmp/mios-lane-x570-t1650/target/debug/miosd",
              str(ROOT / "src/mios-rs/target/release/miosd"),
              str(ROOT / "src/mios-rs/target/debug/miosd")]:
        if c and os.access(c, os.X_OK):
            return c
    return None


class StaticContract(unittest.TestCase):
    def test_miosd_defines_subcommands(self):
        src = MAIN_RS.read_text()
        for sub, var in VARIANT.items():
            self.assertIsNotNone(re.search(r"\b%s\s*[{,]" % var, src), f"{var} missing from main.rs")
            self.assertIn(f"render_small::render_{sub.split('-')[1]}", src, f"{sub} not dispatched")
        self.assertIn("mod render_small;", src)
        self.assertTrue(MODULE.is_file())

    def test_toggle_in_toml(self):
        t = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertRegex(t, r"(?m)^\[build\.native_render\]\nenable\s*=\s*true")

    def test_phases_are_shims(self):
        for sub, rel in PHASES.items():
            text = (ROOT / rel).read_text()
            self.assertIn(sub, text, f"{rel} does not dispatch to miosd {sub}")
            self.assertFalse(has_bash_emitter(text), f"{rel} still emits config from bash")

    def test_detector_negative_controls(self):
        self.assertTrue(has_bash_emitter("printf 'Port %s\\n' 22 > /etc/ssh/x.conf"))
        self.assertTrue(has_bash_emitter("python3 - <<'EOF' \"$ROOT\""))
        self.assertFalse(has_bash_emitter("# printf x > /etc/y\n\"$_miosd\" render-hostname"))

    def test_shipped_any_of_dropin_is_an_or(self):
        lines = [l for l in (ROOT / ANY_OF).read_text().splitlines() if l and not l.startswith("#")]
        self.assertEqual(lines, ["[Unit]", "ConditionPathExists=|/etc/mios/blade.d/service-plane",
                                 "ConditionPathExists=|/etc/mios/blade.d/seat-floor"])
        self.assertFalse((ROOT / ANY_OF).with_name("blade-seat-floor.conf").exists(),
                         "an opt-in capability has no drop-in of its own")


@unittest.skipUnless(find_miosd(), "no miosd binary built")
class LiveParity(unittest.TestCase):
    def run_miosd(self, *a):
        return subprocess.run([find_miosd(), *a], capture_output=True, text=True)

    def test_hostname_golden_and_reject(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d, "hostname.default")
            r = self.run_miosd("render-hostname", "--hostname", "mios", "--out", str(out))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(out.read_bytes(), b"mios\n")
            bad = self.run_miosd("render-hostname", "--hostname", "a b\nc", "--out", str(Path(d, "x")))
            self.assertNotEqual(bad.returncode, 0)
            self.assertFalse(Path(d, "x").exists())

    def test_dropins_copy_and_missing_capability(self):
        with tempfile.TemporaryDirectory() as d:
            r = Path(d)
            (r / "usr/share/mios/dropins").mkdir(parents=True)
            (r / "usr/share/mios/dropins/blade-gpu.conf").write_bytes(b"[Service]\nX=1\n")
            (r / "usr/share/mios/mios.toml").write_text('[blade.requires]\n"mios-a" = ["gpu"]\n')
            ok = self.run_miosd("render-dropins", "--root", d)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            got = r / "usr/lib/systemd/system/mios-a.service.d/50-blade-gpu.conf"
            self.assertEqual(got.read_bytes(), b"[Service]\nX=1\n")
            (r / "usr/share/mios/mios.toml").write_text('[blade.requires]\n"mios-a" = ["nope"]\n')
            self.assertNotEqual(self.run_miosd("render-dropins", "--root", d).returncode, 0)

    def test_any_of_dropin_is_installed_and_must_exist(self):
        with tempfile.TemporaryDirectory() as d:
            r = Path(d)
            (r / ANY_OF).parent.mkdir(parents=True)
            (r / ANY_OF).write_bytes((ROOT / ANY_OF).read_bytes())
            (r / "usr/share/mios/mios.toml").write_text(
                '[blade.any_of]\nmios-llm-light = ["service-plane", "seat-floor"]\n')
            ok = self.run_miosd("render-dropins", "--root", d)
            self.assertEqual(ok.returncode, 0, ok.stderr)
            got = r / "usr/lib/systemd/system/mios-llm-light.service.d/50-blade-any.conf"
            self.assertEqual(got.read_bytes(), (ROOT / ANY_OF).read_bytes())
            (r / ANY_OF).unlink()
            self.assertNotEqual(self.run_miosd("render-dropins", "--root", d).returncode, 0)

    def test_sshd_golden_and_toggle(self):
        toml = ('[ports]\nssh=8100\nssh_wsl=22\n[ssh]\nuser="agent"\nlogin_networks=["10.0.0.0/8"]\n'
                '[ssh.ca]\nca_file="/etc/ssh/ca.pub"\nprincipals_dir="/usr/lib/ssh/p"\n')
        with tempfile.TemporaryDirectory() as d:
            t = Path(d, "m.toml"); t.write_text(toml)
            r = self.run_miosd("render-sshd", "--toml", str(t), "--root", d)
            self.assertEqual(r.returncode, 0, r.stderr)
            sd = Path(d, "etc/ssh/sshd_config.d")
            self.assertEqual((sd / "09-mios-ssh-port.conf").read_text(), "Port 8100\nPort 22\n")
            self.assertEqual((sd / "05-mios-vendor.conf").read_text(), "Include /usr/lib/ssh/sshd_config.d/*.conf\n")
            self.assertEqual((sd / "04-mios-password-login.conf").read_text(),
                "Match Address 10.0.0.0/8 User *,!root\n    PasswordAuthentication yes\n    KbdInteractiveAuthentication yes\n    AuthenticationMethods any\nMatch all\n")
            self.assertEqual(Path(d, "usr/lib/ssh/sshd_config.d/20-mios-user-ca.conf").read_text(),
                "TrustedUserCAKeys /etc/ssh/ca.pub\nAuthorizedPrincipalsFile /usr/lib/ssh/p/%u\n")
            self.assertEqual(Path(d, "usr/lib/ssh/p/agent").read_text(), "agent\n")
            self.assertFalse((sd / "25-mios-host-cert.conf").exists())
            # empty login_networks removes the password drop-in; toggle off writes nothing new
            t.write_text(toml.replace('["10.0.0.0/8"]', "[]"))
            self.assertEqual(self.run_miosd("render-sshd", "--toml", str(t), "--root", d).returncode, 0)
            self.assertFalse((sd / "04-mios-password-login.conf").exists())
            t.write_text("[build.native_render]\nenable=false\n")
            with tempfile.TemporaryDirectory() as d2:
                self.assertEqual(self.run_miosd("render-sshd", "--toml", str(t), "--root", d2).returncode, 0)
                self.assertFalse(Path(d2, "etc").exists())
            # missing [ports].ssh is an error
            t.write_text("[ssh]\nuser='a'\n")
            self.assertNotEqual(self.run_miosd("render-sshd", "--toml", str(t), "--root", d).returncode, 0)

    def test_locale_prints_overrides(self):
        with tempfile.TemporaryDirectory() as d:
            t = Path(d, "m.toml")
            t.write_text('[flatpak.overrides.global]\nfilesystems=["/etc/gtk-3.0:ro","!/usr/share/fonts"]\n'
                         '[flatpak.overrides.global.environment_from]\nXCURSOR_SIZE="appearance.cursor_size"\n[appearance]\ncursor_size=24\n')
            r = self.run_miosd("render-locale", "--toml", str(t))
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout.splitlines(), [
                "flatpak override --system --env=XCURSOR_SIZE=24",
                "flatpak override --system --unset-env=GTK_THEME",
                "flatpak override --system --filesystem=/etc/gtk-3.0:ro",
                "flatpak override --system --nofilesystem=/usr/share/fonts"])
            t.write_text('[flatpak.overrides.global.environment_from]\nX="no.such"\n')
            self.assertNotEqual(self.run_miosd("render-locale", "--toml", str(t)).returncode, 0)


if __name__ == "__main__":
    unittest.main()
