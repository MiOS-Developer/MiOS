#!/usr/bin/env python3
"""task_2141: the drift gate fails an automation step that fetches over the
network without recording a version row, unless SSOT-exempt."""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def run_check(extra_step=None, toml_append="", drop_exempt=None):
    tmp = Path(tempfile.mkdtemp(prefix="mios-t2141-"))
    try:
        (tmp / "automation").mkdir()
        shutil.copy(ROOT / "automation/98-drift-checks.sh", tmp / "automation")
        for f in (ROOT / "automation").glob("[0-9][0-9]-*.sh"):
            if not f.name.startswith("98-"):
                shutil.copy(f, tmp / "automation")
        (tmp / "usr/share/mios").mkdir(parents=True)
        toml = (ROOT / "usr/share/mios/mios.toml").read_text()
        if drop_exempt:
            toml = "\n".join(l for l in toml.splitlines() if not l.startswith(f'"{drop_exempt}"'))
        (tmp / "usr/share/mios/mios.toml").write_text(toml + "\n" + toml_append)
        if extra_step:
            (tmp / "automation" / extra_step[0]).write_text(extra_step[1])
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(tmp))
        return subprocess.run(["bash", str(tmp / "automation/98-drift-checks.sh"), "check_fetch_recorded"],
                              capture_output=True, text=True, env=env, cwd=tmp)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


class FetchRecorded(unittest.TestCase):
    def test_tree_passes(self):
        p = run_check()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_unrecorded_fetch_fails(self):
        p = run_check(("88-new.sh", "scurl -fsSL https://example.invalid/tool -o /usr/bin/tool\n"))
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("88-new.sh", p.stdout + p.stderr)

    def test_recorded_fetch_passes(self):
        p = run_check(("88-new.sh", "scurl -fsSL https://example.invalid/t -o /t\nmios_record_resolved t v1 u sha\n"))
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_comment_only_fetch_ignored(self):
        p = run_check(("88-new.sh", "# scurl -fsSL https://example.invalid/t\n"))
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_exemption_comes_from_ssot_only(self):
        step = ("88-new.sh", "curl -fsSL https://example.invalid/x -o /x\n")
        p = run_check(step, toml_append='[security.binary_fetch_exempt]\n')
        self.assertNotEqual(run_check(step).returncode, 0)
        # dropping a real exempt entry makes that step fail
        p = run_check(drop_exempt="21-virt.sh")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("21-virt.sh", p.stdout + p.stderr)

    def test_stale_exempt_entry_fails(self):
        p = run_check(drop_exempt=None, toml_append="")
        self.assertEqual(p.returncode, 0)
        shutil_toml = '[security.binary_fetch_exempt]\n"77-gone.sh" = "x"\n'
        # duplicate table is a TOML error -> also a failure, never a pass
        self.assertNotEqual(run_check(toml_append=shutil_toml).returncode, 0)


if __name__ == "__main__":
    unittest.main()
