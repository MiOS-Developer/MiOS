#!/usr/bin/env python3
"""task_3592: the miosd names drift check must be read-only (generator --check)."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src/mios-rs/miosd/src/drift/names.rs"


def run_body(text):
    start = text.index("fn run(")
    return text[start:text.index("#[cfg(test)]", start)]


def is_read_only(body):
    """The check passes --check and never goes through the write+restore helper."""
    return ('"--check"' in body
            and "regen_and_compare_native" not in body
            and not re.search(r"fs::write|File::create", body))


class NamesCheckReadOnly(unittest.TestCase):
    def test_run_is_read_only(self):
        self.assertTrue(is_read_only(run_body(SRC.read_text())))

    def test_negative_write_and_restore_helper_is_rejected(self):
        old = 'fn run(){ regen_and_compare_native(ctx,"generate-names-registry",&[]) }\n#[cfg(test)]'
        self.assertFalse(is_read_only(run_body(old)))

    def test_negative_missing_check_flag_is_rejected(self):
        self.assertFalse(is_read_only(run_body('fn run(){ Command::new(b).output() }\n#[cfg(test)]')))

    def test_negative_direct_write_is_rejected(self):
        self.assertFalse(is_read_only(run_body('fn run(){ "--check"; fs::write(p, b) }\n#[cfg(test)]')))


if __name__ == "__main__":
    unittest.main()
