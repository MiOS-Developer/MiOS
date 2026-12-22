import os
from pathlib import Path
import subprocess
import tempfile
import unittest

MIOSD = str(Path(__file__).resolve().parents[1] / "tools/lib/miosd.sh")
UNIT = "mios-ps5-abcdef0-1234567890.service"


class Journal(unittest.TestCase):
    def test_backfill(self):
        with tempfile.TemporaryDirectory() as root:
            data = b"".join(f"line {n}\n".encode() for n in range(2000))
            done = subprocess.run(["bash", MIOSD, "mios-build-journal", "receive", UNIT], input=data,
                                  env=dict(os.environ, XDG_STATE_HOME=root), capture_output=True)
            if done.returncode == 127:
                self.skipTest("needs miosd: cd src/mios-rs && cargo build -p miosd")
            self.assertEqual(done.returncode, 0, done.stderr)
            f = Path(root) / "mios/build-journals" / f"{UNIT}.log"
            self.assertEqual(f.read_bytes(), data)
            self.assertEqual(f.stat().st_mode & 0o077, 0)
            self.assertEqual(f.parent.stat().st_mode & 0o077, 0)


if __name__ == "__main__":
    unittest.main()
