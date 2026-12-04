#!/usr/bin/env python3
# AI-hint: Runs the command that valkey.service runs after it stopped: data that valkey cannot read is moved aside and kept, and healthy data stays, whatever the reason of the stop.
# AI-related: usr/lib/systemd/system/valkey.service.d/10-mios-damaged-data.conf, usr/share/mios/mios.toml [units]
import pathlib
import shlex
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
DROP_IN = ROOT / "usr/lib/systemd/system/valkey.service.d/10-mios-damaged-data.conf"
CHECK = "/usr/bin/valkey-check-rdb"


class DamagedData(unittest.TestCase):
    def setUp(self):
        lines = DROP_IN.read_text().splitlines()
        self.settings = dict(line.split("=", 1) for line in lines if "=" in line and not line.startswith("#"))
        tmp = tempfile.TemporaryDirectory(prefix="mios-valkey-")
        self.addCleanup(tmp.cleanup)
        self.data = pathlib.Path(tmp.name)

    def stop(self, result, check_status):
        """Run the command as systemd does after a stop; the check of the data ends with check_status."""
        words = shlex.split(self.settings["ExecStopPost"].replace("$$", "$"))
        self.assertEqual(words[:2], ["/bin/sh", "-c"])
        self.assertIn(CHECK, words[2])
        script = f"check() {{ return {check_status}; }}; " + words[2].replace(CHECK, "check")
        done = subprocess.run(["/bin/sh", "-c", script], cwd=self.data, env={"PATH": "/usr/bin:/bin", "SERVICE_RESULT": result},
                              capture_output=True, text=True)
        self.assertEqual((done.returncode, done.stderr), (0, ""))
        return {path.name: path.read_text() for path in self.data.iterdir()}

    def test_damaged_data_is_kept_under_another_name(self):
        (self.data / "dump.rdb").write_text("first")
        self.assertEqual(self.stop("exit-code", 1), {"dump.rdb.damaged": "first"})
        (self.data / "dump.rdb").write_text("second")
        self.assertEqual(self.stop("exit-code", 1), {"dump.rdb.damaged": "second", "dump.rdb.damaged.~1~": "first"})

    def test_healthy_data_stays(self):
        (self.data / "dump.rdb").write_text("data")
        # A normal stop, a failure for another reason, and a check that was killed or could not start.
        for result, check_status in (("success", 1), ("signal", 1), ("exit-code", 0), ("exit-code", 137), ("exit-code", 126), ("exit-code", 127)):
            with self.subTest(result=result, check_status=check_status):
                self.assertEqual(self.stop(result, check_status), {"dump.rdb": "data"})

    def test_a_stop_without_data_is_no_failure(self):
        self.assertEqual(self.stop("exit-code", 1), {})

    def test_valkey_starts_again_after_the_failure(self):
        self.assertEqual(self.settings["Restart"], "on-failure")


if __name__ == "__main__":
    unittest.main(verbosity=2)
