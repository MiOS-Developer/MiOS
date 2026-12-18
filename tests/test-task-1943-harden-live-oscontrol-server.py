#!/usr/bin/env python3
"""Task 1943: mios-oscontrol-server.ps1 request boundary (source scope, launch allowlist, caps)."""
import json, os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PS1 = os.path.join(ROOT, "usr/share/mios/windows/mios-oscontrol-server.ps1")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
START = "# ---- request-boundary policy"
END = "# ---- scheduled-task install"
PWSH = shutil.which("pwsh")


def src():
    with open(PS1, encoding="utf-8") as f:
        return f.read()


def policy_block():
    s = src()
    a, b = s.find(START), s.find(END)
    if a < 0 or b < a:
        raise AssertionError("request-boundary policy block missing from server")
    return s[a:b]


def ps(expr):
    code = policy_block() + "\n" + expr
    r = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", code],
                       capture_output=True, text=True, timeout=120)
    if r.returncode != 0:
        raise AssertionError(r.stderr)
    return r.stdout.strip()


class Static(unittest.TestCase):
    def test_no_expression_sinks(self):
        s = src()
        self.assertNotIn("Invoke-Expression", s)
        self.assertNotRegex(s, r"(?m)^\s*iex\b")

    def test_request_layer_enforces_gates(self):
        s = src()
        self.assertIn("Test-MiosSourceAllowed $ctx.Request.RemoteEndPoint.Address", s)
        self.assertIn("Test-MiosTypeText", s)
        self.assertIn("Test-MiosKeyCombo", s)
        self.assertIn("Test-MiosLaunchRequest", s)

    def test_toml_policy_matches_defaults(self):
        import tomllib
        with open(TOML, "rb") as f:
            pol = tomllib.load(f)["windows"]["oscontrol"]
        self.assertEqual(pol["max_type_chars"], 4096)
        self.assertIn("100.64.0.0/10", pol["source_cidrs"])
        self.assertIn("172.16.0.0/12", pol["source_cidrs"])
        self.assertIn("powershell", pol["launch_denied"])


@unittest.skipUnless(PWSH, "pwsh not installed")
class Behaviour(unittest.TestCase):
    def test_source_scope(self):
        out = ps("'127.0.0.1','100.64.0.1','100.127.255.254','172.16.5.5','172.31.255.255','::1','::ffff:100.100.1.1',"
                 "'100.63.255.255','100.128.0.1','172.15.0.1','172.32.0.1','192.168.1.5','10.0.0.1','8.8.8.8','garbage','' "
                 "| ForEach-Object { '{0}={1}' -f $_, (Test-MiosSourceAllowed $_) }")
        got = dict(l.rsplit("=", 1) for l in out.splitlines())
        for ok in ("127.0.0.1", "100.64.0.1", "100.127.255.254", "172.16.5.5", "172.31.255.255", "::1", "::ffff:100.100.1.1"):
            self.assertEqual(got[ok], "True", ok)
        for bad in ("100.63.255.255", "100.128.0.1", "172.15.0.1", "172.32.0.1", "192.168.1.5", "10.0.0.1", "8.8.8.8", "garbage", ""):
            self.assertEqual(got[bad], "False", bad)

    def launch(self, name, args=""):
        return ps("(Test-MiosLaunchRequest '%s' '%s').ok" % (name.replace("'", "''"), args.replace("'", "''")))

    def test_launch_allowlist(self):
        for good in ("notepad", "Visual Studio Code", "steam://open/bigpicture", "ms-settings:network"):
            self.assertEqual(self.launch(good), "True", good)
        for bad in ("powershell", "pwsh.exe", "CMD", r"C:\Windows\System32\cmd.exe", r"..\..\evil.exe",
                    "../../etc/passwd", r"\\attacker\share\x.exe", "shell:startup", "file:///c:/x.exe",
                    "javascript:alert(1)", "notepad; calc", "calc|whoami", "a*b", "x" * 300, "bad\nname", ""):
            self.assertEqual(self.launch(bad), "False", repr(bad))
        self.assertEqual(self.launch("notepad", "a" * 2000), "False")
        self.assertEqual(self.launch("notepad", "--new-window"), "True")

    def test_type_cap(self):
        self.assertEqual(ps("[string](Test-MiosTypeText ('a' * 4096))"), "")
        self.assertNotEqual(ps("[string](Test-MiosTypeText ('a' * 4097))"), "")

    def test_key_combo(self):
        for good in ("ctrl+c", "alt+F4", "Enter", "a", "ctrl+shift+Esc", "win+d"):
            self.assertEqual(ps("[string](Test-MiosKeyCombo '%s')" % good), "", good)
        for bad in ("ctrl+{ENTER}", "^%{F4}", "ctrl+c~", "{", "ctrl+(", "ctrl+alt+shift+win+a", "x" * 100, "ctrl+", "+"):
            self.assertNotEqual(ps("[string](Test-MiosKeyCombo '%s')" % bad), "", bad)


if __name__ == "__main__":
    unittest.main()
