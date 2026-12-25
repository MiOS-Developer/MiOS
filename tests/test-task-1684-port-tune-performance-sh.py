#!/usr/bin/env python3
"""task 1684: `miosd tune` ports tune-performance.sh's mutation set; --dry-run parity and checked apply."""
import atexit, os, pathlib, shutil, stat, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "usr/libexec/mios/tune-performance.sh"
CANDIDATES = [os.environ.get("MIOSD_BIN", ""), "/var/tmp/mios-lane-x570-t1684/target/debug/miosd",
              str(ROOT / "src/mios-rs/target/debug/miosd")]
MIOSD = next((c for c in CANDIDATES if c and os.access(c, os.X_OK)), None)
ARGS = ["--isolated", "8-9,12", "--host", "0-7", "--method", "both"]


def fixture(kind="grub"):
    d = pathlib.Path(tempfile.mkdtemp(prefix="tune1684-"))
    atexit.register(shutil.rmtree, d, True)
    (d / "etc/systemd").mkdir(parents=True)
    (d / "etc/systemd/system.conf").write_text("[Manager]\n#CPUAffinity=\n")
    (d / "usr/share/mios").mkdir(parents=True)
    (d / "usr/share/mios/mios.toml").write_text('[tune]\nmethod = "both"\nisolated_cpus = ""\nhost_cpus = ""\n')
    if kind == "grub":
        (d / "etc/default").mkdir()
        (d / "etc/default/grub").write_text('GRUB_CMDLINE_LINUX_DEFAULT="quiet isolcpus=1,2 splash"\n')
    else:
        (d / "boot/loader/entries").mkdir(parents=True)
        for n in ("b.conf", "a.conf", "a.conf.backup-1"):
            (d / "boot/loader/entries" / n).write_text("title x\noptions root=/x quiet\n")
    return d


def stubs():
    b = pathlib.Path(tempfile.mkdtemp(prefix="tune1684-bin-"))
    atexit.register(shutil.rmtree, b, True)
    for n in ("bootctl", "grub-mkconfig", "systemctl"):
        (b / n).write_text("#!/bin/sh\necho %s \"$@\" >> \"$STUBLOG\"\n" % n)
        (b / n).chmod(0o755)
    return b


def env(b, log):
    return {**os.environ, "PATH": "%s:%s" % (b, os.environ["PATH"]), "STUBLOG": str(log)}


def sh(root, extra, b, log):
    return subprocess.run(["bash", str(SCRIPT), "--dry-run", "--root", str(root)] + extra,
                          capture_output=True, text=True, env=env(b, log))


def rs(root, extra, b, log, mode="--dry-run"):
    return subprocess.run([MIOSD, "tune", mode, "--root", str(root)] + extra,
                          capture_output=True, text=True, env=env(b, log))


class Bash(unittest.TestCase):
    def test_dry_run_plan(self):
        d, b = fixture(), stubs()
        r = sh(d, ARGS, b, d / "log")
        self.assertEqual(r.returncode, 0, r.stderr)
        out = r.stdout.splitlines()
        self.assertIn("PLAN cmdline grub /etc/default/grub isolcpus=8,9,12 nohz_full=8,9,12 rcu_nocbs=8,9,12", out)
        self.assertIn("PLAN file /etc/systemd/system.conf CPUAffinity=0 1 2 3 4 5 6 7", out)
        self.assertFalse((d / "log").exists(), "dry-run must not run commands")
        self.assertNotIn(".backup", "".join(p.name for p in (d / "etc/default").iterdir()))

    def test_negative(self):
        d, b = fixture(), stubs()
        for bad in (["--isolated", "1-3", "--host", "3-5"], ["--isolated", "9-2", "--host", "0"],
                    ["--isolated", "1", "--host", "0", "--method", "x"], []):
            self.assertNotEqual(sh(d, bad, b, d / "log").returncode, 0, bad)


@unittest.skipUnless(MIOSD, "miosd binary not built (set MIOSD_BIN)")
class Native(unittest.TestCase):
    def test_parity(self):
        for kind in ("grub", "boot"):
            d, b = fixture(kind), stubs()
            a, c = sh(d, ARGS, b, d / "log"), rs(d, ARGS, b, d / "log")
            self.assertEqual(c.returncode, 0, c.stderr)
            self.assertEqual(a.stdout, c.stdout, kind)
            self.assertGreater(len(c.stdout.splitlines()), 5)

    def test_apply(self):
        d, b = fixture(), stubs()
        r = rs(d, ARGS, b, d / "log", "--apply")
        self.assertEqual(r.returncode, 0, r.stderr)
        g = (d / "etc/default/grub").read_text()
        self.assertEqual(g, 'GRUB_CMDLINE_LINUX_DEFAULT="quiet splash isolcpus=8,9,12 nohz_full=8,9,12 rcu_nocbs=8,9,12"\n')
        self.assertIn("CPUAffinity=0 1 2 3 4 5 6 7", (d / "etc/systemd/system.conf").read_text())
        for p in ("etc/libvirt/hooks/qemu", "usr/local/bin/cpu-isolate", "usr/local/bin/cpu-verify", "usr/local/bin/cpu-topology"):
            self.assertTrue((d / p).stat().st_mode & stat.S_IXUSR, p)
        self.assertIn("systemctl daemon-reexec", (d / "log").read_text())
        self.assertTrue(list((d / "etc/default").glob("grub.backup-*")))

    def test_failed_write_is_nonzero(self):
        d, b = fixture(), stubs()
        (d / "etc/systemd/system.conf").chmod(0o444)
        r = rs(d, ARGS, b, d / "log", "--apply")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("FAILED", r.stderr)

    def test_bad_input_rejected(self):
        d, b = fixture(), stubs()
        self.assertNotEqual(rs(d, ["--isolated", "1-3", "--host", "3"], b, d / "log").returncode, 0)
        self.assertNotEqual(rs(d, [], b, d / "log").returncode, 0)


class Wiring(unittest.TestCase):
    def test_ssot_and_module(self):
        self.assertTrue((ROOT / "src/mios-rs/miosd/src/tune.rs").is_file())
        t = (ROOT / "usr/share/mios/mios.toml").read_text()
        self.assertIn("\n[tune]\n", t)
        self.assertIn("use_rust_tune", t)


if __name__ == "__main__":
    unittest.main()
