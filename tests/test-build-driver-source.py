#!/usr/bin/env python3
# AI-hint: `mios build` takes / as its source when Git has a working tree there, also when the image keeps the history under /var, and never builds another source or changes the history instead.
# AI-related: usr/libexec/mios/mios-build-driver, tools/native/mios-gen/src/source_stage.rs, usr/libexec/mios/git-root-init.sh
"""Only the function that chooses the source runs, on a private tree."""
import hashlib
import json
import pathlib
import re
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
DRIVER = (ROOT / "usr/libexec/mios/mios-build-driver").read_text()


class RootSource(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mios-build-source-")
        self.addCleanup(tmp.cleanup)
        base = pathlib.Path(tmp.name).resolve()
        self.base, self.root, self.store, self.receipt = base, base / "root", base / "root-git", base / "revision.json"
        self.root.mkdir()

    def git(self, *args, where=None):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-C", str(where or self.root), *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def repository(self, *options):
        self.git("init", "-q", *options)
        (self.root / "owner-file").write_text("owner\n")
        self.git("add", "-A")
        self.git("commit", "-qm", "owner")

    def record(self, marker):
        self.receipt.write_text(json.dumps({"root_git": {"gitfile_sha256": hashlib.sha256(marker).hexdigest()}}))

    def choose(self):
        """(exit code, output): 0 is the live root, 1 the build workspace, 9 a stopped build."""
        function = re.search(r"^_root_is_source\(\) \{.*?^\}", DRIVER, re.M | re.S).group()
        done = subprocess.run(["bash", "-c", f'set -euo pipefail\n_fail() {{ echo "$*"; exit 9; }}\n{function}\n'
                               'if _root_is_source "$1" "$2"; then exit 0; else exit 1; fi', "driver", str(self.root), str(self.receipt)],
                              capture_output=True, text=True, timeout=30)
        return done.returncode, done.stdout + done.stderr

    def test_a_checkout_is_the_source(self):
        self.repository()
        self.assertEqual(self.choose(), (0, ""))

    def test_the_separate_store_an_image_recorded_is_the_source(self):
        self.repository(f"--separate-git-dir={self.store}")
        self.record((self.root / ".git").read_bytes())
        (self.root / "owner-file").write_text("not committed\n")
        head = self.git("rev-parse", "HEAD")
        self.assertEqual(self.choose(), (0, ""))
        self.assertEqual((self.git("rev-parse", "HEAD"), self.git("status", "--short")), (head, "M owner-file"))
        # The driver then clones its build context from this root.
        self.git("clone", "-q", "--depth=1", f"file://{self.root}", str(self.base / "context"), where=self.base)
        self.assertEqual((self.base / "context/owner-file").read_text(), "owner\n")

    def test_another_pointer_stops_the_build(self):
        self.repository(f"--separate-git-dir={self.store}")
        self.assertEqual(self.choose()[0], 9, "no receipt")
        self.record(b"gitdir: /var/lib/elsewhere\n")
        code, output = self.choose()
        self.assertEqual(code, 9)
        self.assertIn("did not record", output)

    def test_a_history_that_is_not_set_up_stops_the_build(self):
        marker = f"gitdir: {self.store}\n".encode()
        (self.root / ".git").write_bytes(marker)
        self.record(marker)
        code, output = self.choose()
        self.assertEqual(code, 9)
        self.assertIn("mios-git-root-init.service", output)

    def test_without_git_the_workspace_is_used(self):
        self.git("init", "-q", where=self.base)  # a repository around the root is not its source
        self.assertEqual(self.choose(), (1, ""))

    def test_the_driver_asks_this_question_for_the_live_root(self):
        self.assertRegex(DRIVER, r"(?m)^if _root_is_source / ")
        self.assertNotIn("-d /.git ", DRIVER)


if __name__ == "__main__":
    unittest.main()
