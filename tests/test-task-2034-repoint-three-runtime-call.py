#!/usr/bin/env python3
"""Task 2034: mios-sync-theme.service runs miosd first, Python as degrade-open fallback."""
import os, re, shutil, stat, subprocess, tempfile, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UNIT = os.path.join(ROOT, "usr/lib/systemd/system/mios-sync-theme.service")

def unit():
    return open(UNIT, encoding="utf-8").read()

def execstart():
    m = re.search(r"^ExecStart=(.*)$", unit(), re.M)
    return m.group(1) if m else ""

def shell_body():
    m = re.match(r"/bin/sh -c '(.*)'$", execstart())
    return m.group(1) if m else None

class T(unittest.TestCase):
    def test_invariants_kept(self):
        u = unit()
        self.assertIn("SuccessExitStatus=0 1", u)
        self.assertIn("Before=mios-agent-pipe.service hermes-dashboard.service", u)
        self.assertIn("After=local-fs.target", u)
        self.assertIn("Type=oneshot", u)

    def test_miosd_first_python_fallback(self):
        e = execstart()
        self.assertIn("command -v miosd", e)
        self.assertIn("miosd dotfiles sync --bridge-only", e)
        self.assertLess(e.index("miosd dotfiles"), e.index("/usr/libexec/mios/mios-sync-theme"))
        self.assertIn("--bridge-only", e.split("exec ")[-1])

    def _run(self, miosd_rc):
        body = shell_body()
        self.assertIsNotNone(body, "ExecStart must be /bin/sh -c '...'")
        d = tempfile.mkdtemp()
        try:
            log = os.path.join(d, "log")
            def stub(name, text):
                p = os.path.join(d, name)
                with open(p, "w") as fh:
                    fh.write("#!/bin/sh\n" + text)
                os.chmod(p, 0o755)
            if miosd_rc is not None:
                stub("miosd", 'echo "miosd $*" >> %s; exit %d\n' % (log, miosd_rc))
            stub("fallback", 'echo "py $*" >> %s\n' % log)
            b = body.replace("/usr/libexec/mios/mios-sync-theme", os.path.join(d, "fallback"))
            env = {"PATH": d}
            r = subprocess.run(["/bin/sh", "-c", b], env=env)
            out = open(log).read() if os.path.exists(log) else ""
            return r.returncode, out
        finally:
            shutil.rmtree(d)

    def test_miosd_success_skips_python(self):
        rc, out = self._run(0)
        self.assertEqual(rc, 0)
        self.assertIn("miosd dotfiles sync --bridge-only", out)
        self.assertNotIn("py ", out)

    def test_miosd_failure_falls_back(self):
        rc, out = self._run(2)
        self.assertEqual(rc, 0)
        self.assertIn("py --bridge-only", out)

    def test_miosd_missing_falls_back(self):
        rc, out = self._run(None)
        self.assertEqual(rc, 0)
        self.assertEqual(out.strip(), "py --bridge-only")

VERBS = os.path.join(ROOT, "etc/profile.d/50-mios.sh")
MIOSD = os.path.join(ROOT, "src/mios-rs/miosd/src")

def verb_case():
    t = open(VERBS, encoding="utf-8").read()
    m = re.search(r"^        dotfiles\)\n(.*?)^            ;;", t, re.M | re.S)
    return m.group(1) if m else ""

class VerbAndSubcommand(unittest.TestCase):
    def test_subcommand_registered(self):
        self.assertTrue(os.path.isfile(os.path.join(MIOSD, "dotfiles/cmd.rs")))
        self.assertIn("pub mod cmd;", open(os.path.join(MIOSD, "dotfiles/mod.rs")).read())
        main = open(os.path.join(MIOSD, "main.rs")).read()
        self.assertIn("Dotfiles {", main)
        self.assertIn("dotfiles::cmd::run", main)

    def test_verb_prefers_miosd_then_python_then_mnt(self):
        c = verb_case()
        self.assertIn('miosd dotfiles "$@"', c)
        self.assertLess(c.index("miosd dotfiles"), c.index("/usr/libexec/mios/mios-dotfiles"))
        self.assertLess(c.index("/usr/libexec/mios/mios-dotfiles"), c.index("/mnt/m/usr/libexec"))

    def _run_verb(self, miosd_rc):
        body = verb_case().replace("shift\n", "", 1)
        body = body.replace("/usr/libexec/mios/mios-dotfiles", "$STUB/py").replace("/mnt/m/$STUB/py", "$STUB/none")
        d = tempfile.mkdtemp()
        try:
            log = os.path.join(d, "log")
            def stub(n, t):
                p = os.path.join(d, n)
                with open(p, "w") as fh:
                    fh.write("#!/bin/sh\n" + t)
                os.chmod(p, 0o755)
            if miosd_rc is not None:
                stub("miosd", 'echo "miosd $*" >> %s; exit %d\n' % (log, miosd_rc))
            stub("py", 'echo "py $*" >> %s; exit 0\n' % log)
            script = "STUB=%s\nf() {\n%s\n}\nf status\n" % (d, body)
            r = subprocess.run(["/bin/bash", "-c", script], env={"PATH": d})
            return r.returncode, open(log).read() if os.path.exists(log) else ""
        finally:
            shutil.rmtree(d)

    def test_verb_miosd_result_wins(self):
        rc, out = self._run_verb(1)
        self.assertEqual(rc, 1)
        self.assertEqual(out.strip(), "miosd dotfiles status")

    def test_verb_unknown_subcommand_or_missing_falls_back(self):
        for m in (2, None):
            rc, out = self._run_verb(m)
            self.assertEqual(rc, 0)
            self.assertIn("py status", out)

    def test_live_binary_if_built(self):
        exe = os.environ.get("MIOSD_BIN")
        if not exe or not os.path.exists(exe):
            self.skipTest("set MIOSD_BIN to a built miosd")
        d = tempfile.mkdtemp()
        try:
            eng = os.path.join(d, "engine")
            open(eng, "w").write("import sys\nprint('[mios-dotfiles-render] %s a: up-to-date (/h/a)' % sys.argv[1])\n"
                                 "print('[mios-dotfiles-render] %s b: skipping -- win' % sys.argv[1])\n")
            env = {"PATH": "/usr/bin:/bin", "MIOS_DOTFILES_ENGINE": eng, "MIOS_THEME_ROOT": d}
            r = subprocess.run([exe, "dotfiles", "diff"], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("up-to-date", r.stdout)
            r = subprocess.run([exe, "dotfiles", "bogus"], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 2)
        finally:
            shutil.rmtree(d)

if __name__ == "__main__":
    unittest.main()
