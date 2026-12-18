#!/usr/bin/env python3
# AI-hint: Task 2468: every Linux build entry point forwards to the one installer, none execs a build-mios.sh that is not there.
import re, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHIM = ROOT / "automation" / "build-mios.sh"
FIELD = ROOT / "installation" / "field-image.sh"
BOOT = ROOT / "automation" / "install-bootstrap.sh"


def launcher_exec(text):
    return re.findall(r"^exec bash (\S+)(.*)$", text, re.M)


class EntryPoints(unittest.TestCase):
    def test_shim_only_forwards(self):
        lines = [l for l in SHIM.read_text().splitlines() if l.strip() and not l.startswith("#")]
        self.assertLessEqual(len(lines), 2)
        self.assertIn("install-bootstrap.sh", lines[-1])

    def test_media_launcher_uses_the_one_installer(self):
        text = FIELD.read_text()
        targets = [t for t, _ in launcher_exec(text) if "mios-bootstrap" in t]
        self.assertEqual(len(targets), 1)
        self.assertTrue(targets[0].endswith("installation/mios-install.sh"), targets)
        self.assertNotIn("mios-bootstrap/build-mios.sh", text)

    def test_media_launcher_runs_with_stubbed_installer(self):
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            script = FIELD.read_text()
            body = script.split("<<'INSTALLER'\n")[1].split("\nINSTALLER")[0]
            m = re.search(r"^exec bash (\S+) (\S+)$", body, re.M)
            self.assertIsNotNone(m)
            stub = d / "mios-bootstrap" / "installation" / "mios-install.sh"
            stub.parent.mkdir(parents=True)
            stub.write_text('#!/bin/bash\necho "forwarded:$*"\n')
            path = m.group(1).replace("@@COPY@@", str(d))
            self.assertEqual(Path(path), stub)
            out = subprocess.run(["bash", path, m.group(2)], capture_output=True, text=True)
            self.assertEqual(out.stdout.strip(), "forwarded:fedora")

    def test_no_loop_back_to_shim(self):
        self.assertNotIn("build-mios.sh", BOOT.read_text())
        self.assertNotIn("build-mios.sh", (ROOT / "installation" / "mios-install.sh").read_text().replace("former C:\\MiOS build-mios.sh", "").split("exec ")[-1])

    def test_negative_old_launcher_detected(self):
        old = "exec bash /x/mios-bootstrap/build-mios.sh"
        self.assertTrue(old.endswith("build-mios.sh"))
        self.assertFalse([t for t, _ in launcher_exec(old) if t.endswith("installation/mios-install.sh")])


if __name__ == "__main__":
    unittest.main()
