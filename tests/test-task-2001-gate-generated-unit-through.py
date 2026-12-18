#!/usr/bin/env python3
"""Task 2001: check_units_verify runs systemd-analyze verify over shipped units."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GATE = ROOT / "automation" / "98-drift-checks.sh"
HAVE = shutil.which("systemd-analyze") is not None
CLEAN = "[Unit]\nDescription=ok\n[Service]\nExecStart=/usr/bin/true\n"


def run(root, env_extra=None, path=None):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(root), MIOS_DRIFT_ROOT=str(root))
    env.pop("CI", None)
    env.update(env_extra or {})
    if path is not None:
        env["PATH"] = path
    return subprocess.run(["bash", str(GATE), "check_units_verify"], env=env,
                          capture_output=True, text=True)


def fixture(tmp, **units):
    d = Path(tmp) / "usr/lib/systemd/system"
    d.mkdir(parents=True)
    Path(tmp, "usr/share/mios").mkdir(parents=True)
    shutil.copy(ROOT / "usr/share/mios/mios.toml", Path(tmp, "usr/share/mios/mios.toml"))
    for n, body in units.items():
        (d / n).write_text(body)
    return Path(tmp)


class UnitsVerify(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="t2001-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_registered(self):
        self.assertIn("check_units_verify", GATE.read_text())

    @unittest.skipUnless(HAVE, "systemd-analyze absent")
    def test_clean_passes(self):
        r = run(fixture(self.tmp, **{"good.service": CLEAN}))
        self.assertEqual(r.returncode, 0, r.stderr)

    @unittest.skipUnless(HAVE, "systemd-analyze absent")
    def test_bad_directive_fails_and_prints_output(self):
        r = run(fixture(self.tmp, **{"bad.service": CLEAN + "BogusDirective=1\n"}))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("BogusDirective", r.stderr)

    @unittest.skipUnless(HAVE, "systemd-analyze absent")
    def test_dangling_requires_fails(self):
        body = CLEAN.replace("[Service]", "Requires=nope.service\n[Service]")
        r = run(fixture(self.tmp, **{"dang.service": body}))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("nope.service", r.stderr)

    def test_soft_skip_without_tool(self):
        bindir = Path(self.tmp, "bin"); bindir.mkdir()
        for t in ("bash", "uname", "python3", "git", "mktemp", "rm", "dirname", "realpath", "cat", "grep", "sed"):
            p = shutil.which(t)
            if p:
                (bindir / t).symlink_to(p)
        root = fixture(Path(self.tmp, "r"), **{"bad.service": CLEAN + "Bogus=1\n"})
        r = run(root, path=str(bindir))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("SKIP", r.stderr)
        r = run(root, {"CI": "true"}, path=str(bindir))
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
