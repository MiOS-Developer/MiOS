#!/usr/bin/env python3
# AI-hint: Task 1698: the fail-closed Rust port of the security-enrollment tools matches the bash on golden fixtures, exits non-zero when a security assertion fails and writes an audit line.
# AI-related: src/mios-rs/miosd/src/bin/mios-security-enroll.rs, usr/libexec/mios/mios-clevis-luks-gen, usr/share/mios/mios.toml
import json, os, shutil, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src/mios-rs/miosd/src/bin/mios-security-enroll.rs"
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
_TMP = tempfile.mkdtemp(prefix="mios-sec-")
BIN = os.path.join(_TMP, "mios-security-enroll")


def setUpModule():
    if not SRC.is_file():
        raise unittest.SkipTest("port missing") if False else AssertionError(f"missing {SRC}")
    env = dict(os.environ, PATH=TOOLCHAIN + os.pathsep + os.environ["PATH"])
    r = subprocess.run(["rustc", "--edition", "2021", "-O", str(SRC), "-o", BIN],
                       env=env, capture_output=True, text=True)
    assert r.returncode == 0, r.stderr


def tearDownModule():
    shutil.rmtree(_TMP, ignore_errors=True)


class Base(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp(prefix="case-", dir=_TMP))
        self.stubs = self.d / "stubs"; self.stubs.mkdir()
        self.audit = self.d / "audit.jsonl"
        for t in ("sha256sum", "cat", "timeout"):  # only these; host mokutil/semodule/sudo stay out of PATH
            (self.stubs / t).symlink_to(shutil.which(t))

    def stub(self, name, body):
        p = self.stubs / name
        p.write_text("#!/bin/sh\n" + body + "\n"); p.chmod(p.stat().st_mode | stat.S_IXUSR)

    def run_tool(self, *args, extra=None):
        env = {"PATH": str(self.stubs), "MIOS_SECURITY_AUDIT_LOG": str(self.audit),
               "HOME": str(self.d), "XDG_RUNTIME_DIR": str(self.d / "run")}
        env.update(extra or {})
        return subprocess.run([BIN, *args], env=env, capture_output=True, text=True)

    def last_audit(self):
        return json.loads(self.audit.read_text().splitlines()[-1])


class Enroll(Base):
    def cert(self):
        c = self.d / "akmods.der"; c.write_bytes(b"x"); return {"MIOS_AKMODS_CERTS": str(c)}

    def test_no_cert_fails_closed(self):
        r = self.run_tool("enroll-secure-boot", extra={"MIOS_AKMODS_CERTS": str(self.d / "none")})
        self.assertEqual(r.returncode, 1); self.assertEqual(self.last_audit()["outcome"], "fail")

    def test_no_mokutil_fails_closed(self):
        r = self.run_tool("enroll-secure-boot", extra=self.cert())
        self.assertEqual(r.returncode, 1); self.assertIn("mokutil", self.last_audit()["reason"])

    def test_already_enrolled_ok(self):
        self.stub("mokutil", 'echo "Subject: CN=akmods ublue"')
        r = self.run_tool("enroll-secure-boot", extra=self.cert())
        self.assertEqual(r.returncode, 0); self.assertEqual(self.last_audit()["outcome"], "ok")

    def test_import_failure_exits_nonzero(self):
        self.stub("sudo", 'exec "$@"')
        self.stub("mokutil", 'case "$1" in --list-enrolled) exit 0;; --import) exit 5;; esac')
        r = self.run_tool("enroll-secure-boot", extra=self.cert())
        self.assertEqual(r.returncode, 2); self.assertEqual(self.last_audit()["outcome"], "fail")

    def test_unreadable_listing_exits_nonzero(self):
        self.stub("mokutil", "exit 3")
        self.assertEqual(self.run_tool("enroll-secure-boot", extra=self.cert()).returncode, 2)

    def test_import_success(self):
        self.stub("sudo", 'exec "$@"')
        self.stub("mokutil", f'echo "$@" >> {self.d}/calls; exit 0')
        r = self.run_tool("enroll-secure-boot", extra=self.cert())
        self.assertEqual(r.returncode, 0)
        self.assertIn("--import", (self.d / "calls").read_text())


class Clevis(Base):
    GOOD = '[security.luks]\nenabled = false\npin = "tpm2"\npcrs = "7"\n'

    def toml(self, text):
        p = self.d / "m.toml"; p.write_text(text); return str(p)

    def test_golden_matches_bash_on_repo_ssot(self):
        ssot = str(ROOT / "usr/share/mios/mios.toml")
        want = subprocess.run(["bash", str(ROOT / "usr/libexec/mios/mios-clevis-luks-gen"), ssot],
                              capture_output=True, text=True, check=True).stdout
        self.assertEqual(self.run_tool("clevis-luks-gen", ssot).stdout, want)

    def test_golden_fixtures_match_bash(self):
        for body in (self.GOOD, '[security.luks]\nenabled = true\npin = "tang"\npcrs = [1, 7]\n',
                     '[security.luks]\nenabled = true # c\npin = "sss"\npcrs = "0, 7"\n'):
            f = self.toml(body)
            want = subprocess.run(["bash", str(ROOT / "usr/libexec/mios/mios-clevis-luks-gen"), f],
                                  capture_output=True, text=True, check=True).stdout
            self.assertEqual(self.run_tool("clevis-luks-gen", f).stdout, want)

    def test_bad_inputs_fail_like_bash(self):
        bad = ["[x]\na=1\n", '[security.luks]\nenabled = false\npin = "tpm2"\n',
               '[security.luks]\nenabled = "no"\npin = "tpm2"\npcrs = "7"\n',
               '[security.luks]\nenabled = true\npin = "usb"\npcrs = "7"\n',
               '[security.luks]\nenabled = true\npin = "tpm2"\npcrs = "24"\n',
               '[security.luks]\nenabled = true\npin = "tpm2"\npcrs = ""\n']
        for body in bad:
            f = self.toml(body)
            self.assertEqual(self.run_tool("clevis-luks-gen", f).returncode, 1, body)
            self.assertEqual(self.last_audit()["outcome"], "fail")
            self.assertNotEqual(subprocess.run(["bash", str(ROOT / "usr/libexec/mios/mios-clevis-luks-gen"), f],
                                               capture_output=True).returncode, 0, body)

    def test_missing_ssot_fails(self):
        self.assertEqual(self.run_tool("clevis-luks-gen", str(self.d / "nope.toml")).returncode, 1)


class Keyring(Base):
    def test_daemon_failure_fails_closed(self):
        self.stub("gnome-keyring-daemon", "cat >/dev/null; exit 9")
        r = self.run_tool("keyring-autounlock", extra={"MIOS_GNOME_KEYRING": str(self.stubs / "gnome-keyring-daemon")})
        self.assertEqual(r.returncode, 2); self.assertEqual(self.last_audit()["outcome"], "fail")

    def test_password_without_newline_and_audit_has_no_secret(self):
        self.stub("gnome-keyring-daemon", f"cat > {self.d}/pw")
        r = self.run_tool("keyring-autounlock", extra={"MIOS_GNOME_KEYRING": str(self.stubs / "gnome-keyring-daemon")})
        self.assertEqual(r.returncode, 0)
        pw = (self.d / "pw").read_bytes()
        self.assertEqual(pw, b"mios")
        self.assertNotIn("mios", self.audit.read_text().replace("MiOS", "").replace("mios-", "").replace("tool", ""))


class Selinux(Base):
    def setup_pkg(self):
        pkg = self.d / "pkg"; pkg.mkdir(); (pkg / "a.pp").write_bytes(b"1")
        self.stub("getenforce", "echo Enforcing")
        return {"MIOS_SELINUX_PKG_DIR": str(pkg), "MIOS_SELINUX_STATE": str(self.d / "st")}

    def test_missing_semodule_fails_closed(self):
        self.stub("getenforce", "echo Enforcing")
        r = self.run_tool("selinux-init", extra={"MIOS_SELINUX_PKG_DIR": str(self.d)})
        self.assertEqual(r.returncode, 1)

    def test_disabled_ok(self):
        self.stub("getenforce", "echo Disabled")
        self.assertEqual(self.run_tool("selinux-init").returncode, 0)

    def test_load_failure_nonzero_then_success(self):
        env = self.setup_pkg()
        self.stub("semodule", 'case "$1" in -l) exit 0;; -i) exit 1;; esac')
        self.assertEqual(self.run_tool("selinux-init", extra=env).returncode, 2)
        self.stub("semodule", 'case "$1" in -l) exit 0;; -i) exit 0;; esac')
        self.assertEqual(self.run_tool("selinux-init", extra=env).returncode, 0)
        self.assertIn("a ", (self.d / "st/modules").read_text())

    def test_boolean_failure_nonzero(self):
        env = self.setup_pkg()
        (self.d / "pkg/booleans.conf").write_text("httpd_x=on\n")
        self.stub("semodule", "exit 0"); self.stub("getsebool", "echo 'httpd_x --> off'"); self.stub("setsebool", "exit 1")
        self.assertEqual(self.run_tool("selinux-init", extra=env).returncode, 2)


class Usage(Base):
    def test_unknown_tool_rejected(self):
        self.assertEqual(self.run_tool("bogus").returncode, 2)


if __name__ == "__main__":
    unittest.main()
