# AI-hint: Hermetic tests that mios-theme-render --web never destroys user Gecko CSS (MiOS-owned marker block, timestamped backups) and that AppMenu.qml renders app-supplied strings as plain text.
# AI-related: usr/libexec/mios/mios-theme-render (apply_web, write_css), usr/share/mios/quickshell/AppMenu.qml
# AI-functions: TestManagedCss, TestAppMenuPlainText, main

import os
import re
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, ".."))
MIOSD = os.path.join(ROOT, "tools", "lib", "miosd.sh")
APPMENU = os.path.join(ROOT, "usr", "share", "mios", "quickshell", "AppMenu.qml")
BEGIN = "/* BEGIN MiOS managed theme (mios-theme-render --web): edits inside this block are replaced */"
END = "/* END MiOS managed theme */"
MIOS = "/* AI-hint: MiOS browser chrome for Zen/Firefox profiles */\n:root { --x: red !important; }\n"
USER = "@namespace url(http://www.mozilla.org/keymaster/gatekeeper/there.is.only.xul);\n#nav-bar { display: none; }\n"


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class TestManagedCss(unittest.TestCase):
    """The other file states (marked, legacy, edited, damaged, not UTF-8) are the port's own unit tests."""

    def test_new_and_unmarked_files_in_a_profile(self):
        with tempfile.TemporaryDirectory() as root:
            for sheet in ("mios-web.css", "gecko-userChrome.css"):
                write(os.path.join(root, "usr/share/mios/theme", sheet), MIOS)
            write(os.path.join(root, "usr/share/mios/mios.toml"),
                  f'[browser.zen]\nprefs = []\nprofile_roots = ["{root}/zen"]\n')
            write(os.path.join(root, "zen/profiles.ini"), "[Profile0]\nPath=p\n")
            chrome = os.path.join(root, "zen/p/chrome")
            write(os.path.join(chrome, "userChrome.css"), USER)
            env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
            env.update(HOME=root, XDG_CONFIG_HOME=os.path.join(root, "config"), MIOS_TOML_ROOT=root)
            for _ in range(2):  # the second run changes nothing
                res = subprocess.run([MIOSD, "mios-theme-render", "--web"], env=env, capture_output=True, text=True)
                if res.returncode == 127:
                    self.skipTest(res.stderr.strip())
                self.assertEqual(res.returncode, 0, res.stderr)
                block = f"{BEGIN}\n{MIOS}{END}\n"
                self.assertEqual(read(os.path.join(chrome, "userContent.css")), block)
                self.assertEqual(read(os.path.join(chrome, "userChrome.css")), f"{USER}\n{block}")
                backup, = (f for f in os.listdir(chrome) if "backup" in f)
                self.assertRegex(backup, r"^userChrome\.css\.mios-backup-\d{8}T\d{6}$")
                self.assertEqual(read(os.path.join(chrome, backup)), USER)


def unsafe_texts(qml):
    """Line numbers of Text elements that do not force Text.PlainText."""
    bad = []
    for m in re.finditer(r"\bText\s*\{", qml):
        depth, i = 0, m.end() - 1
        while i < len(qml):
            depth += {"{": 1, "}": -1}.get(qml[i], 0)
            if depth == 0:
                break
            i += 1
        if "textFormat: Text.PlainText" not in qml[m.end():i]:
            bad.append(qml[:m.start()].count("\n") + 1)
    return bad


class TestAppMenuPlainText(unittest.TestCase):
    def test_every_text_in_appmenu_is_plain_text(self):
        with open(APPMENU, encoding="utf-8") as fh:
            qml = fh.read()
        self.assertGreaterEqual(qml.count("Text {"), 3)
        self.assertEqual(unsafe_texts(qml), [], "Text elements without PlainText (app strings render as markup)")

    def test_checker_flags_autotext_label(self):
        # Negative control: the pre-fix shape (AutoText default) must be caught.
        qml = "Item {\n  Text {\n    id: itemLabel\n    text: rowBox.it.label\n  }\n}\n"
        self.assertEqual(unsafe_texts(qml), [2])

    def test_menu_row_keeps_overflow_pills_reachable(self):
        with open(APPMENU, encoding="utf-8") as fh:
            qml = fh.read()
        self.assertIn("Flickable {\n        id: pillViewport", qml)
        self.assertIn("contentWidth: pills.implicitWidth", qml)
        self.assertIn("pillViewport.contentX - delta", qml)
        self.assertIn("Math.ceil(pills.implicitWidth)", qml)
        self.assertNotIn('text: "›"', qml)


if __name__ == "__main__":
    unittest.main(verbosity=2)
