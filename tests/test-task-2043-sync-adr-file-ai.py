#!/usr/bin/env python3
"""Task 2043: ADR-0010/0011 and projector headers name miosd and document [migration]."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
ADR10 = ROOT / "usr/share/doc/mios/adr/0010-ssot-as-system-dotfiles.md"
ADR11 = ROOT / "usr/share/doc/mios/adr/0011-unified-languages-and-file-patterns.md"
HEADERS = [ROOT / "usr/libexec/mios" / n for n in ("mios-dotfiles-render", "mios-dotfiles", "mios-sync-theme")]


def head(p, n=12):
    return "\n".join(p.read_text().splitlines()[:n])


def claims_python_authoritative(text):
    return re.search(r"(python|mios-theme-render)[^.\n]{0,40}\bis (the )?authoritative", text, re.I) is not None


class Task2043(unittest.TestCase):
    def test_adr10_hint_names_miosd(self):
        h = head(ADR10, 3)
        self.assertIn("miosd", h)
        self.assertNotIn("generalized mios-theme-render", h)

    def test_adr10_documents_migration_toggle(self):
        t = ADR10.read_text()
        self.assertIn("[migration]", t)
        self.assertIn("use_miosd_projector", t)
        self.assertIn("surface registry", t)

    def test_adr11_names_miosd(self):
        t = ADR11.read_text()
        self.assertIn("miosd", t)
        self.assertIn("use_miosd_projector", t)

    def test_headers_point_at_miosd(self):
        for p in HEADERS:
            self.assertIn("miosd", head(p), p.name)

    def test_no_doc_claims_python_authoritative(self):
        for p in [ADR10, ADR11] + HEADERS:
            self.assertFalse(claims_python_authoritative(p.read_text()), p.name)
        self.assertIn("interim", ADR10.read_text().lower())

    def test_negative_detector(self):
        self.assertTrue(claims_python_authoritative("The Python engine is authoritative here"))
        self.assertFalse(claims_python_authoritative("miosd is authoritative; Python is interim"))


if __name__ == "__main__":
    unittest.main()
