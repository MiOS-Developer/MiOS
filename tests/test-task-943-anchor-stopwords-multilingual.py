#!/usr/bin/env python3
# AI-hint: Task 943: the anchor stopword screen resolves per [locale] language.
"""Task 943: the anchor stopword screen resolves per [locale] language."""
import pathlib, sys, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
import _agentpipe_path  # noqa: F401,E402
import mios_web_research as W  # noqa: E402

TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class AnchorStopwords(unittest.TestCase):
    def setUp(self):
        self._orig = W._toml_section
        W._toml_section = lambda n: TOML.get(n, {}) if isinstance(TOML.get(n), dict) else {}
        self.addCleanup(lambda: setattr(W, "_toml_section", self._orig))

    def test_english_default_unchanged(self):
        self.assertEqual(W._anchor_tokens("What is the best weather in Toronto"), {"weather", "toronto"})
        self.assertEqual(W._anchor_tokens("the weather", "en"), {"weather"})

    def test_german_screen_and_english_words_kept(self):
        t = W._anchor_tokens("die Wetter von Berlin und sie", "de")
        self.assertEqual(t, {"wetter", "berlin"})
        # English screen no longer eats German content: 'the'/'best' are not German stopwords
        self.assertIn("best", W._anchor_tokens("best Wetter", "de"))

    def test_non_latin_cyrillic(self):
        t = W._anchor_tokens("погода в Москве и что", "ru")
        self.assertEqual(t, {"погода", "москве"})

    def test_unscreened_language_degrades_open(self):
        t = W._anchor_tokens("the weather", "xx")
        self.assertIn("the", t)          # no English fallback

    def test_locale_drives_default(self):
        W._toml_section = lambda n: {"language": "de_DE.UTF-8"} if n == "locale" else TOML[n]
        self.assertNotIn("die", W._anchor_tokens("die Wetter"))
        self.assertIn("the", W._anchor_tokens("the weather"))


if __name__ == "__main__":
    unittest.main()
