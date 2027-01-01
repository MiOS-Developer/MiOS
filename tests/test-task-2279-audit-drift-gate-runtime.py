#!/usr/bin/env python3
# AI-hint: Task 2279 test -- the comment census is computed once per file state, shared in-process and across processes.
"""Census-once behaviour of usr/lib/mios/mios_comments.py."""
import os, shutil, sys, tempfile, unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "usr", "lib", "mios"))
import mios_comments as mc


class CensusOnce(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d, True)
        self.f = os.path.join(self.d, "a.sh")
        with open(self.f, "w") as fh:
            fh.write("#!/bin/sh\n# AI-hint: x\n\n# a narrative comment line.\necho hi\n")
        mc._LEX_MEMO.clear()

    def test_second_lex_does_not_relex(self):
        first = mc.lex(self.f)
        with mock.patch.object(mc, "_lex_uncached", side_effect=AssertionError("re-lexed")):
            second = mc.lex(self.f)
        self.assertEqual(first, second)
        self.assertTrue(first)

    def test_changed_file_is_relexed(self):
        first = mc.lex(self.f)
        with open(self.f, "a") as fh:
            fh.write("\n# another comment block here.\necho more\n")
        os.utime(self.f, ns=(1, 2))
        self.assertGreater(len(mc.lex(self.f)), len(first))

    def test_raw_bypasses_memo(self):
        mc.lex(self.f)
        self.assertEqual(mc.lex(self.f, raw=b"echo x\n"), [])

    def test_disk_cache_shared_across_processes(self):
        cache = os.path.join(self.d, "cache")
        with mock.patch.dict(os.environ, {mc._CENSUS_CACHE_ENV: cache}):
            first = mc.lex(self.f)
            self.assertTrue(os.listdir(cache))
            mc._LEX_MEMO.clear()
            with mock.patch.object(mc, "_lex_uncached", side_effect=AssertionError("re-lexed")):
                self.assertEqual(mc.lex(self.f), first)

    def test_tracked_modes_read_once_per_index_state(self):
        calls = []
        real = mc._tracked_file_modes_uncached

        def spy(root):
            calls.append(root)
            return real(root)
        mc._MODES_MEMO.clear()
        with mock.patch.object(mc, "_tracked_file_modes_uncached", side_effect=spy):
            a = mc.tracked_file_modes(ROOT)
            b = mc.tracked_file_modes(ROOT)
        self.assertEqual(len(calls), 1)
        self.assertEqual(a, b)
        b.clear()
        self.assertTrue(mc.tracked_file_modes(ROOT))  # callers get copies


if __name__ == "__main__":
    unittest.main()
