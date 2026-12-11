#!/usr/bin/env python3
# AI-hint: Sibling test for tools/read-ssot-key.py; proves an absent key exits non-zero instead of printing a default.
# AI-related: tools/read-ssot-key.py, automation/98-drift-checks.sh
"""The point of this reader is that it CANNOT supply a value it did not read.

check_repo_partition_label_ssot used to end in `|| echo "MiOS-Repo"`, so when the
SSOT table was renamed away the shell fallback produced the very label the gate
claimed to verify, and the gate passed on exactly the change it existed to catch.
These cases hold the reader to the opposite contract.
"""
import importlib.util
import os
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.dirname(_HERE)

def _load():
    spec = importlib.util.spec_from_file_location(
        "read_ssot_key", os.path.join(_HERE, "read-ssot-key.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

MOD = _load()

class TestReadSsotKey(unittest.TestCase):
    def setUp(self):
        os.environ["MIOS_DRIFT_ROOT"] = _ROOT

    def test_a_present_scalar_is_printed_and_exits_zero(self):
        self.assertEqual(0, MOD.main(["field.repo_partition.label"]))

    def test_an_absent_key_exits_non_zero(self):
        """The whole contract: no value read, no value printed."""
        self.assertNotEqual(0, MOD.main(["cat.no_such_table.label"]))

    def test_an_absent_top_level_table_exits_non_zero(self):
        self.assertNotEqual(0, MOD.main(["mios_absent_table.key"]))

    def test_a_table_is_refused_rather_than_stringified(self):
        """A caller expecting a scalar must not receive a dict's repr."""
        self.assertNotEqual(0, MOD.main(["cat.repo_partition"]))

    def test_no_argument_is_a_usage_error(self):
        self.assertEqual(2, MOD.main([]))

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
            self.assertEqual(0, MOD.main([table + "." + key]), table + "." + key)

    def test_no_partition_read_supplies_a_literal_default(self):
        for table, key, rest in self._reads():
            if table.endswith("_partition"):
                self.assertEqual("", rest.strip(), "%s.%s has a literal default" % (table, key))

    def test_a_missing_label_fails_instead_of_staging(self):
        import shutil, subprocess, tempfile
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
