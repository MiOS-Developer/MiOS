#!/usr/bin/env python3
# AI-hint: task_2119 -- both LUKS tools read the single [security.luks] table; recovery keyslot is mandatory.
# AI-related: usr/libexec/mios/mios-luks-enroll, usr/libexec/mios/mios-clevis-luks-gen, usr/share/mios/mios.toml
"""Stdlib unittest. Uses stub binaries on PATH; never touches a real device."""
import importlib.machinery
import importlib.util
import io
import json
import os
import pty
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENROLL = ROOT / "usr/libexec/mios/mios-luks-enroll"
CLEVIS = ROOT / "usr/libexec/mios/mios-clevis-luks-gen"
SSOT = ROOT / "usr/share/mios/mios.toml"

LUKS = '[security.luks]\nenabled = true\npin = "tpm2"\npcrs = "7,14"\nbackend = "systemd-cryptenroll"\nrecovery = %s\n'


def load_enroll():
    sys.path.insert(0, str(ROOT / "usr/lib/mios"))
    loader = importlib.machinery.SourceFileLoader("luks_enroll_under_test", str(ENROLL))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class OneTable(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.mod = load_enroll()
        self._env = dict(os.environ)
        self.addCleanup(lambda: (os.environ.clear(), os.environ.update(self._env)))
        os.environ["MIOS_HOST_TOML"] = str(self.dir / "none-host.toml")
        os.environ["MIOS_USER_TOML"] = str(self.dir / "none-user.toml")
        os.environ["MIOS_RESOLVER_NATIVE"] = "0"
        import mios_toml
        self.addCleanup(mios_toml.clear_cache)

    def ssot(self, body):
        p = self.dir / "vendor.toml"
        p.write_text(body)
        os.environ["MIOS_VENDOR_TOML"] = str(p)
        import mios_toml
        mios_toml.clear_cache()
        return p

    def test_enroll_reads_security_luks(self):
        self.ssot(LUKS % "true")
        mode, backend, pcrs, recovery = self.mod.load_settings()
        self.assertEqual((mode, backend, pcrs, recovery), ("tpm2", "systemd-cryptenroll", [7, 14], True))

    def test_enroll_ignores_old_table(self):
        self.ssot('[security.disk_encryption]\nmode = "tpm2"\n[security.luks]\nenabled = false\n')
        self.assertEqual(self.mod.load_settings()[0], "none")

    def test_recovery_false_refused(self):
        self.ssot(LUKS % "false")
        with self.assertRaisesRegex(self.mod.EnrollmentError, "recovery"):
            self.mod.load_settings()
        err = io.StringIO()
        with redirect_stderr(err), redirect_stdout(io.StringIO()):
            self.assertEqual(self.mod.main(["--check"]), 1)
        self.assertIn("recovery", err.getvalue())

    def test_bad_pcr_refused(self):
        self.ssot(LUKS.replace('"7,14"', '"7,99"') % "true")
        with self.assertRaises(self.mod.EnrollmentError):
            self.mod.load_settings()

    def test_clevis_gen_reads_same_table(self):
        p = self.ssot(LUKS % "true")
        out = subprocess.run([str(CLEVIS), str(p)], capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn('CLEVIS_PCRS="7,14"', out.stdout)
        self.assertIn('CLEVIS_LUKS_ENABLED="true"', out.stdout)
        bad = self.dir / "old.toml"
        bad.write_text('[security.disk_encryption]\nmode = "tpm2"\n')
        out = subprocess.run([str(CLEVIS), str(bad)], capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)

    def test_shipped_ssot(self):
        import tomllib
        data = tomllib.loads(SSOT.read_text())
        luks = data["security"]["luks"]
        self.assertIs(luks["recovery"], True)
        self.assertIn(luks["backend"], ("systemd-cryptenroll", "clevis"))
        self.assertNotIn("disk_encryption", data["security"])

    def test_stub_argv_includes_recovery_keyslot(self):
        bindir = self.dir / "bin"
        bindir.mkdir()
        log = self.dir / "argv.log"
        state = self.dir / "state.json"
        state.write_text(json.dumps({"keyslots": {}, "tokens": {}}))
        (bindir / "cryptsetup").write_text("#!/bin/sh\necho \"cryptsetup $*\" >> %s\ncat %s\n" % (log, state))
        (bindir / "systemd-cryptenroll").write_text(
            "#!/bin/sh\necho \"systemd-cryptenroll $*\" >> %s\n"
            "python3 - \"$@\" <<'PY'\nimport json,sys\n"
            "p=%r\nd=json.load(open(p))\na=sys.argv[1:]\n"
            "t='systemd-recovery' if '--recovery-key' in a else 'systemd-tpm2'\n"
            "n=str(len(d['tokens']))\nd['keyslots'][n]={}\n"
            "d['tokens'][n]={'type':t,'keyslots':[n],'tpm2-pcrs':[7,14]}\n"
            "json.dump(d,open(p,'w'))\nPY\n" % (log, str(state)))
        for f in bindir.iterdir():
            f.chmod(0o755)
        os.environ["PATH"] = str(bindir) + os.pathsep + os.environ["PATH"]
        self.ssot(LUKS % "true")
        mode, backend, pcrs, recovery = self.mod.load_settings()
        ops = self.mod.pending_operations(self.mod.metadata("/dev/stub"), backend, recovery, pcrs)
        self.assertEqual(ops, ["recovery", "tpm2"])
        master, slave = pty.openpty()
        os.write(master, b"\n")
        with os.fdopen(slave, "r+b", buffering=0) as term:
            for op in ops:
                self.mod.enroll(op, "/dev/stub", backend, pcrs, term)
        os.close(master)
        text = log.read_text()
        self.assertIn("systemd-cryptenroll --recovery-key /dev/stub", text)
        self.assertIn("systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=7+14 /dev/stub", text)
        if os.environ.get("MIOS_T2119_ARGV_LOG"):
            Path(os.environ["MIOS_T2119_ARGV_LOG"]).write_text(text)

    def test_no_disk_encryption_table_in_usr_code_or_ssot(self):
        hits = []
        # Outside this lane's owned paths; needs its own change (read [security.luks_rotate]).
        pending_elsewhere = {"usr/libexec/mios/sec/mios-luks-rotate"}
        for base in ("usr/libexec", "usr/lib/mios", "usr/bin", "usr/sbin"):
            for f in (ROOT / base).rglob("*"):
                if f.is_file() and not f.name.startswith("test_") and f.suffix != ".pyc":
                    try:
                        if "disk_encryption" in f.read_text() and str(f.relative_to(ROOT)) not in pending_elsewhere:
                            hits.append(str(f.relative_to(ROOT)))
                    except (UnicodeDecodeError, OSError):
                        pass
        if "disk_encryption" in SSOT.read_text():
            hits.append("usr/share/mios/mios.toml")
        self.assertEqual(hits, [])


if __name__ == "__main__":
    unittest.main()
