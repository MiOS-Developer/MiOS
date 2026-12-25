#!/usr/bin/env python3
# AI-hint: installation/stage-mios-repo.sh reads its partition labels from [field.*] tables that resolve, and stops when one is absent.
# AI-related: installation/stage-mios-repo.sh, src/mios-rs/mios-gate/src/port/release_checks.rs
import os
import subprocess
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.dirname(_HERE)

class TestStageMiosRepoReadsFieldTables(unittest.TestCase):
    """installation/stage-mios-repo.sh must read the partition labels from [field.*].

    It read `cat.repo_partition` / `cat.data_partition` after the table was renamed to
    [field.*], and its literal 'MiOS-Repo'/'MiOS-Data' defaults hid that the read found
    nothing. These cases pin the reads to tables that resolve, with no literal fallback.
    """
    SCRIPT = os.path.join(_ROOT, "installation", "stage-mios-repo.sh")

    def _reads(self):
        import re
        with open(self.SCRIPT, encoding="utf-8") as fh:
            text = fh.read()
        return re.findall(r"mios_ssot_value\s+'([^']+)'\s+'([^']+)'([^)\n]*)\)", text)

    def test_labels_come_from_resolving_field_tables(self):
        reads = [(t, k) for t, k, _ in self._reads() if t.endswith("_partition")]
        self.assertEqual(
            sorted(reads),
            [("field.data_partition", "label"), ("field.repo_partition", "label")])
        for table, key in reads:
            r = subprocess.run(
                [os.path.join(_HERE, "lib", "native.sh"), "mios-gate", "read-ssot-key.py", table + "." + key],
                env={**os.environ, "MIOS_DRIFT_ROOT": _ROOT}, capture_output=True, text=True, timeout=60)
            self.assertEqual(0, r.returncode, table + "." + key + ": " + r.stderr)

    def test_no_partition_read_supplies_a_literal_default(self):
        for table, key, rest in self._reads():
            if table.endswith("_partition"):
                self.assertEqual("", rest.strip(), "%s.%s has a literal default" % (table, key))

    def test_a_missing_label_fails_instead_of_staging(self):
        import shutil, tempfile
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "installation"))
            os.makedirs(os.path.join(tmp, "usr", "share", "mios"))
            shutil.copy(self.SCRIPT, os.path.join(tmp, "installation"))
            with open(os.path.join(tmp, "usr", "share", "mios", "mios.toml"), "w") as fh:
                fh.write('[field.data_partition]\nlabel = "MiOS-Data"\n')
            r = subprocess.run(
                ["bash", os.path.join(tmp, "installation", "stage-mios-repo.sh"), "--dry-run"],
                env={**os.environ, "MIOS_ROOT": tmp, "MIOS_BUILD_DIR": tmp},
                capture_output=True, text=True, timeout=60)
        self.assertNotEqual(0, r.returncode, r.stdout + r.stderr)
        self.assertIn("[field.repo_partition].label is not set", r.stderr)

if __name__ == "__main__":
    unittest.main(verbosity=1)
