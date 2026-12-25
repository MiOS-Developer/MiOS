#!/usr/bin/env python3
"""task 1705: `miosd build-log-copy` replaces copy-build-log.sh as the unit ExecStart."""
import os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MOD = ROOT / "src/mios-rs/miosd/src/build_log_copy.rs"
MAIN = ROOT / "src/mios-rs/miosd/src/main.rs"
TOML = ROOT / "usr/share/mios/mios.toml"


def unit_section():
    t = TOML.read_text()
    m = re.search(r'\[units\."mios-copy-build-log\.service"\.Service\]\n(.*?)\n\[', t, re.S)
    return m.group(1)


class Registration(unittest.TestCase):
    def test_unit_invokes_miosd(self):
        s = unit_section()
        self.assertIn("ExecStart = '/usr/bin/miosd build-log-copy'", s)
        self.assertNotIn("copy-build-log.sh", s)

    def test_subcommand_registered(self):
        self.assertTrue(MOD.is_file())
        m = MAIN.read_text()
        self.assertIn("mod build_log_copy;", m)
        self.assertIn("BuildLogCopy", m)

    def test_negative_unit_is_not_bash(self):
        self.assertFalse(re.search(r"ExecStart = '[^']*\.sh'", unit_section()))


class Behaviour(unittest.TestCase):
    """Compile the module alone and compare with the bash original on fixtures."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="t1705-")
        cls.addClassCleanup(shutil.rmtree, cls.tmp, True)
        h = Path(cls.tmp) / "h.rs"
        h.write_text(
            '#[path = "%s"] mod b;\nfn main(){let a:Vec<String>=std::env::args().collect();'
            "std::process::exit(b::main(Some(a[1].clone().into()),Some(a[2].clone().into())));}\n" % MOD
        )
        cls.exe = Path(cls.tmp) / "h"
        r = subprocess.run(["rustc", "--edition", "2021", "-o", str(cls.exe), str(h)],
                           capture_output=True, text=True)
        if r.returncode:
            raise unittest.SkipTest("rustc: " + r.stderr[-300:])

    def run_both(self, files):
        outs = []
        for impl in ("rs", "sh"):
            d = Path(tempfile.mkdtemp(dir=self.tmp))
            logs = d / "logs"
            logs.mkdir()
            for n, c in files.items():
                (logs / n).write_text(c)
            dest = d / "out" / "last-build.log"
            if impl == "rs":
                cmd = [str(self.exe), str(dest), str(logs)]
            else:
                src = (ROOT / "usr/libexec/mios/copy-build-log.sh").read_text()
                src = src.replace("source /usr/lib/mios/paths.sh", "").replace(
                    "/var/log/mios/last-build.log", str(dest))
                sh = d / "c.sh"
                sh.write_text(src)
                cmd = ["bash", str(sh)]
            env = dict(os.environ, MIOS_LOG_DIR=str(logs))
            r = subprocess.run(cmd, capture_output=True, text=True, env=env)
            self.assertEqual(r.returncode, 0)
            outs.append((r.stdout.replace(str(d), "D"), dest.read_text() if dest.exists() else None))
        return outs

    def test_prefers_plain_log(self):
        rs, sh = self.run_both({"mios-build.log": "A", "mios-build-chain.log.gz": "B"})
        self.assertEqual(rs, sh)
        self.assertEqual(rs[1], "A")

    def test_falls_back_to_chain(self):
        rs, sh = self.run_both({"mios-build-chain.log.gz": "B"})
        self.assertEqual(rs, sh)
        self.assertEqual(rs[1], "B")

    def test_no_log_is_clean_noop(self):
        rs, sh = self.run_both({"other.txt": "x"})
        self.assertEqual(rs, sh)
        self.assertIsNone(rs[1])
        self.assertIn("No build log found", rs[0])

    def test_missing_dir_exit_zero(self):
        r = subprocess.run([str(self.exe), str(Path(self.tmp) / "d"), str(Path(self.tmp) / "nope")],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0)
        self.assertIn("not found", r.stdout)


if __name__ == "__main__":
    unittest.main()
