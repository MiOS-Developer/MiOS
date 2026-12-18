#!/usr/bin/env python3
"""task 1940: tracked powershell/profile.ps1 is the sole profile source.

Install-MiOSPowerShellProfile must not embed a profile body heredoc; it copies
the tracked file verbatim and writes only the marker-delimited redirector.
"""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INSTALLER = ROOT / "Get-MiOS.ps1"
TRACKED = ROOT / "powershell" / "profile.ps1"
MARK = "# >>> MiOS oh-my-posh init >>>"
END = "# <<< MiOS oh-my-posh init <<<"


def function_body(text: str, name: str) -> str:
    # end at the next top-level `function` (a literal here-string may hold a column-0 brace)
    m = re.search(r"^function %s\b.*?(?=^function |\Z)" % re.escape(name), text, re.S | re.M)
    if not m:
        raise AssertionError("function %s not found" % name)
    return m.group(0)


def heredoc_lines(body: str) -> int:
    """Largest expandable/literal here-string, in lines."""
    best = 0
    for m in re.finditer(r'@(["\'])\s*\n(.*?)\n\1@', body, re.S):
        best = max(best, m.group(2).count("\n") + 1)
    return best


class TrackedProfileIsSoleSource(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = INSTALLER.read_text(encoding="utf-8-sig")
        cls.fn = function_body(cls.text, "Install-MiOSPowerShellProfile")

    def test_tracked_profile_exists(self):
        self.assertTrue(TRACKED.is_file(), "powershell/profile.ps1 missing")
        self.assertGreater(TRACKED.stat().st_size, 1000)

    def test_no_embedded_profile_body(self):
        self.assertNotIn("$miosScriptBody", self.fn)
        self.assertLess(heredoc_lines(self.fn), 40, "installer still embeds a large heredoc")

    def test_copies_tracked_file_verbatim(self):
        self.assertIn("powershell", self.fn)
        self.assertRegex(self.fn, r"Copy-Item[^\n]*profile\.ps1|Copy-Item[^\n]*\$tracked")
        self.assertNotRegex(self.fn, r"WriteAllText\(\s*\$miosProfileScript")

    def test_redirector_block_kept(self):
        self.assertIn(MARK, self.fn)
        self.assertIn(END, self.fn)
        self.assertRegex(self.fn, r"\. '\$miosProfileScript'")

    def test_profile_has_no_install_time_interpolation(self):
        body = TRACKED.read_text(encoding="utf-8-sig")
        for bad in ("$safeInstallRoot", "$safeNativeBin", "$ompBlobBase64", "$userTomlHelperBlock",
                    "$windowsRefreshBlock", "$miosDevDistroLiteral", "$($Script:MiosBootstrapRaw)"):
            self.assertNotIn(bad, body)
        self.assertGreater(body.count("\n"), 400)
        self.assertNotIn("`$", body.replace("``$", ""), "heredoc escaping leaked into tracked file")

    def test_install_values_go_to_generated_sibling(self):
        self.assertIn("profile-install.ps1", self.fn)
        self.assertIn("profile-install.ps1", TRACKED.read_text(encoding="utf-8-sig"))

    def test_native_startup_lives_in_redirector(self):
        self.assertIn("$nativeStartup", self.fn)
        self.assertNotIn("MiOS native SSOT runtime", TRACKED.read_text(encoding="utf-8-sig"))

    def test_deployed_body_never_appended_to(self):
        self.assertNotRegex(self.fn, r"Add-Content[^\n]*\$miosProfileScript")

    # negative: the checker itself rejects a bloated function
    def test_checker_rejects_embedded_body(self):
        fake = "function F {\n$x = @\"\n" + "line\n" * 100 + "\"@\n}\n"
        self.assertGreaterEqual(heredoc_lines(fake), 100)

    def test_checker_accepts_small_heredoc(self):
        fake = "function F {\n$b = @\"\n" + MARK + "\n" + END + "\n\"@\n}\n"
        self.assertLess(heredoc_lines(fake), 40)


if __name__ == "__main__":
    unittest.main()
