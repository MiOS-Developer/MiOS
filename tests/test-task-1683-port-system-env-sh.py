#!/usr/bin/env python3
"""Task 1683: `miosd env` / `miosd summary` ports; system-env.sh is a shim."""
import os, re, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "src/mios-rs/miosd/src")


def rd(*p):
    with open(os.path.join(ROOT, *p), encoding="utf-8") as f:
        return f.read()


class Shim(unittest.TestCase):
    def test_env_shim_execs_miosd_env(self):
        s = rd("usr/libexec/mios/system-env.sh")
        self.assertRegex(s, r'exec "\$_miosd" env "\$@"')

    def test_env_shim_falls_back_when_miosd_lacks_env(self):
        # Negative: a miosd without `env` must leave the legacy path working.
        with tempfile.TemporaryDirectory() as d:
            home = os.path.join(d, "h"); os.mkdir(home)
            with open(os.path.join(home, ".env.mios"), "w") as f:
                f.write("MIOS_T1683=ok\n")
            env = {"HOME": home, "PATH": os.environ["PATH"]}
            r = subprocess.run(["bash", os.path.join(ROOT, "usr/libexec/mios/system-env.sh"),
                                "MIOS_T1683"], env=env, capture_output=True, text=True)
            self.assertEqual(r.stdout.strip(), "ok", r.stderr)

    def test_unknown_arg_rejected(self):
        r = subprocess.run(["bash", os.path.join(ROOT, "usr/libexec/mios/system-env.sh"), "bogus"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 2)


class RustPort(unittest.TestCase):
    def test_env_and_summary_modules_exist(self):
        for m in ("env.rs", "summary.rs"):
            self.assertTrue(os.path.isfile(os.path.join(SRC, m)), m)

    def test_subcommands_registered(self):
        main = rd("src/mios-rs/miosd/src/main.rs")
        for v in ("Env", "Summary"):
            self.assertRegex(main, r"\b%s\b" % v)

    def test_cli_verbs_route_to_miosd(self):
        cli = rd("src/mios-rs/miosd/src/cli.rs")
        self.assertRegex(cli, r'\("env",\s*&\["/usr/libexec/mios/miosd",\s*"env"\]')
        self.assertRegex(cli, r'\("summary",\s*&\["/usr/libexec/mios/miosd",\s*"summary"\]')

    def test_env_uses_toml_core_not_shell(self):
        p = os.path.join(SRC, "env.rs")
        self.assertTrue(os.path.isfile(p))
        s = rd("src/mios-rs/miosd/src/env.rs")
        self.assertIn("mios_resolver::resolve_env", s)
        self.assertNotIn("Command::new(\"bash\")", s)

    def test_summary_shim_and_verb_map(self):
        self.assertIn('exec "$_miosd" summary', rd("usr/libexec/mios/system-summary.sh"))
        self.assertIn('"summary":["/usr/libexec/mios/miosd","summary"]', rd("usr/bin/mios"))
        self.assertIn('"env":    ["/usr/libexec/mios/miosd","env"]', rd("usr/bin/mios"))


class Golden(unittest.TestCase):
    """Run the built miosd (MIOSD_BIN) against a scratch HOME and compare with the bash verb."""
    BIN = os.environ.get("MIOSD_BIN", "")

    def run_both(self, *args):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, ".env.mios"), "w") as f:
                f.write("export MIOS_T1683_A=\"x y\"\nMIOS_T1683_B=plain\n")
            env = {"HOME": d, "PATH": os.environ["PATH"], "MIOS_ROOT": d, "MIOS_ENV_FORCE_LEGACY": "1"}
            sh = subprocess.run(["bash", os.path.join(ROOT, "usr/libexec/mios/system-env.sh"), *args],
                                env=env, capture_output=True, text=True)
            rs = subprocess.run([self.BIN, "env", *args], env=env, capture_output=True, text=True)
            return sh, rs

    @unittest.skipUnless(os.environ.get("MIOSD_BIN"), "set MIOSD_BIN to the built miosd")
    def test_env_matches_bash_on_fixture(self):
        for args in (("MIOS_T1683_A",), ("MIOS_T1683_B",)):
            sh, rs = self.run_both(*args)
            self.assertEqual(sh.stdout, rs.stdout)
        _, rs = self.run_both()
        self.assertIn("MIOS_T1683_A=x\\ y\n", rs.stdout)
        _, rs = self.run_both("--unset")
        self.assertIn("unset MIOS_T1683_B\n", rs.stdout)

    @unittest.skipUnless(os.environ.get("MIOSD_BIN"), "set MIOSD_BIN to the built miosd")
    def test_env_unknown_argument_rejected(self):
        sh, rs = self.run_both("bogus")
        self.assertEqual((sh.returncode, rs.returncode), (2, 2))
        self.assertEqual(sh.stderr, rs.stderr)


if __name__ == "__main__":
    unittest.main()
