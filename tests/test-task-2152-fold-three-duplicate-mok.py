#!/usr/bin/env python3
# AI-hint: Task 2152 -- the three MOK scripts are shims over one compiled `mios-mok` verb whose constants come from [security.secureboot]; drives the binary against a scratch root with a stub mokutil.
import os, re, shutil, stat, subprocess, tempfile, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2152/target")
TC = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
SSOT = """[security.secureboot]
key_dir = "/etc/pki/mios-module-signing"
days = 30
rsa_bits = 2048
org = "MiOS-Test"
ca_cn = "Test CA"
signing_cn = "Test Signing"
log_dir = "/var/log/mios"
mok_candidates = ["/etc/pki/mios/mok.der", "/etc/pki/akmods/certs/akmods-ublue.der"]
ublue_certs = ["/etc/pki/akmods/certs/akmods-ublue.der", "/etc/pki/akmods/certs/public_key.der"]
"""
STUB = """#!/bin/sh
case "$1" in
  --sb-state) echo "$STUB_SB";;
  --list-enrolled) printf '%s\\n' "$STUB_ENROLLED";;
  --list-new) printf '%s\\n' "$STUB_NEW";;
  --import) echo "$@" >> "$STUB_LOG";;
  *) echo "$@" >> "$STUB_LOG";;
esac
"""


def binary():
    p = Path(os.environ.get("MIOS_MOK_BIN", ""))
    if p.is_file():
        return str(p)
    env = dict(os.environ, PATH=TC + ":" + os.environ["PATH"], CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS="4")
    subprocess.run(["cargo", "build", "-q", "-p", "mios-probe", "--bin", "mios-mok"],
                   cwd=REPO / "src/mios-rs", env=env, check=True)
    return f"{TARGET}/debug/mios-mok"


class Base(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = binary()

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = self.tmp / "root"
        self.write("usr/share/mios/mios.toml", SSOT)
        self.stubs = self.tmp / "bin"
        self.stubs.mkdir()
        m = self.stubs / "mokutil"
        m.write_text(STUB)
        m.chmod(m.stat().st_mode | stat.S_IXUSR)
        self.log = self.tmp / "stub.log"

    def write(self, rel, text):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def run_mok(self, *args, **stub):
        env = {k: v for k, v in os.environ.items() if not k.startswith(("MIOS_TOML", "MIOS_VENDOR", "MIOS_HOST", "MIOS_USER"))}
        env.update(MIOS_ROOT=str(self.root), PATH=f"{self.stubs}:{os.environ['PATH']}",
                   STUB_SB="SecureBoot enabled", STUB_ENROLLED="", STUB_NEW="", STUB_LOG=str(self.log), HOME=str(self.tmp))
        env.update({k.upper(): v for k, v in stub.items()})
        return subprocess.run([self.bin, *args], env=env, capture_output=True, text=True)

    def gen_key(self):
        r = self.run_mok("gen")
        self.assertEqual(r.returncode, 0, r.stderr)
        return self.root / "etc/pki/mios-module-signing/ca.der"


class Shims(unittest.TestCase):
    def test_scripts_are_short_shims_to_the_binary(self):
        for rel, verb in (("automation/generate-mok-key.sh", "mios-mok gen"),
                          ("automation/enroll-mok.sh", "mios-mok enroll"),
                          ("usr/libexec/mios/sec/mios-enroll-secure-boot", "mios-mok enroll-ublue")):
            lines = (REPO / rel).read_text().splitlines()
            self.assertLessEqual(len(lines), 3, rel)
            self.assertIn(verb, "\n".join(lines), rel)
            self.assertNotIn("openssl", "\n".join(lines))

    def test_ssot_carries_the_constants(self):
        t = (REPO / "usr/share/mios/mios.toml").read_text()
        sec = t.split("\n[security.secureboot]\n")[1].split("\n[")[0]
        for k in ("key_dir", "days", "rsa_bits", "org", "ca_cn", "signing_cn", "log_dir", "mok_candidates", "ublue_certs"):
            self.assertRegex(sec, rf"(?m)^{k}\s*=", k)


class Verb(Base):
    def test_gen_creates_keys_and_refuses_to_rotate(self):
        der = self.gen_key()
        d = der.parent
        for f in ("ca.key", "signing.key", "ca.der", "signing.der", "ca.crt", "signing.crt"):
            self.assertTrue((d / f).is_file(), f)
        self.assertFalse((d / "ca.csr").exists())
        self.assertEqual(stat.S_IMODE((d / "ca.key").stat().st_mode), 0o600)
        subj = subprocess.run(["openssl", "x509", "-inform", "DER", "-in", str(der), "-subject", "-noout"],
                              capture_output=True, text=True).stdout
        self.assertIn("Test CA", subj)  # CN came from the SSOT, not a script constant
        again = self.run_mok("gen")
        self.assertEqual(again.returncode, 1)
        self.assertIn("already exists", again.stderr)

    def test_status_vocabulary(self):
        der = self.gen_key()
        fp = subprocess.run(["openssl", "x509", "-inform", "DER", "-in", str(der), "-fingerprint", "-sha256", "-noout"],
                            capture_output=True, text=True).stdout.strip().split("=")[1]
        line = f"  SHA256 Fingerprint: {fp}"
        key = ("--key", str(der))
        self.assertEqual(self.run_mok("status", *key, stub_enrolled=line).stdout.strip(), "Enrolled")
        self.assertEqual(self.run_mok("status", *key, stub_new=line).stdout.strip(), "Pending")
        self.assertEqual(self.run_mok("status", *key).stdout.strip(), "Not-enrolled")
        self.assertEqual(self.run_mok("status", *key, stub_enrolled="  Subject: O=x, CN=Test CA\n  SHA256 Fingerprint: 00:11").stdout.strip(),
                         "Conflict")
        self.assertEqual(self.run_mok("status", *key, stub_sb="SecureBoot disabled").stdout.strip(), "No-secureboot")
        self.assertEqual(self.run_mok("status", "--key", str(self.tmp / "nope.der")).stdout.strip(), "Error")

    def test_enroll_queues_once_and_stops_on_conflict(self):
        der = self.gen_key()
        r = self.run_mok("enroll", "--key", str(der))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn(f"--import {der} --root-pw", self.log.read_text())
        self.log.unlink()
        fp = subprocess.run(["openssl", "x509", "-inform", "DER", "-in", str(der), "-fingerprint", "-sha256", "-noout"],
                            capture_output=True, text=True).stdout.strip().split("=")[1]
        r = self.run_mok("enroll", "--key", str(der), stub_new=f"SHA256 Fingerprint: {fp}")
        self.assertEqual(r.returncode, 0)
        self.assertFalse(self.log.exists(), "a pending key must not be imported again")
        r = self.run_mok("enroll", "--key", str(der), stub_enrolled="CN=Test CA\nSHA256 Fingerprint: 00:11")
        self.assertEqual(r.returncode, 3)
        self.assertFalse(self.log.exists())
        r = self.run_mok("enroll")  # no candidate key in the scratch root
        self.assertEqual(r.returncode, 2)

    def test_enroll_ublue(self):
        r = self.run_mok("enroll-ublue")
        self.assertEqual(r.returncode, 1)
        self.assertIn("no akmods MOK cert found", r.stderr)
        self.write("etc/pki/akmods/certs/akmods-ublue.der", "x")
        r = self.run_mok("enroll-ublue", stub_enrolled="Subject: CN=ublue akmods")
        self.assertEqual(r.returncode, 0)
        self.assertIn("already appears enrolled", r.stdout)
        self.assertFalse(self.log.exists())

    def test_missing_ssot_section_is_an_error(self):
        self.write("usr/share/mios/mios.toml", "[other]\nx = 1\n")
        r = self.run_mok("status")
        self.assertEqual(r.returncode, 1)
        self.assertIn("[security.secureboot]", r.stderr)


if __name__ == "__main__":
    unittest.main()
