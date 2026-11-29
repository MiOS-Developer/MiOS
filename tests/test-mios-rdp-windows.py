#!/usr/bin/python3 -I
# AI-hint: Tests for the Windows-host path of usr/libexec/mios/mios-rdp: `windows-sessions` orders the choices for a Windows host (stream the live console first, RDP as the console user to reconnect, any other local MiOS account only explicitly and with [windows.remote].other_user_warning), always in local .\name form, never a Microsoft account; and the .rdp file it writes. Fake query output and mios-toml-get only.
# AI-related: usr/libexec/mios/mios-rdp, usr/share/mios/mios.toml, mios.toml [windows.remote] [remote.sunshine] [ports].sunshine [ports].windows_rdp, tests/test-mios-rdp-gnome.py
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import urllib.parse

sys.dont_write_bytecode = True
_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.environ.get("MIOS_RDP_TEST_ROOT") or os.path.normpath(os.path.join(_HERE, ".."))
_RDP = os.environ.get("MIOS_RDP") or os.path.join(_ROOT, "usr", "libexec", "mios", "mios-rdp")


def _load(path: str, name: str):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


_GNOME = _load(os.path.join(_HERE, "test-mios-rdp-gnome.py"), "mios_rdp_gnome_suite")
with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _f:
    SSOT = tomllib.load(_f)

# Fake mios-toml-get: sections from FAKE_SECTIONS; `<table> <key> <default>` from FAKE_KEYS, else the default.
FAKE_TOML = r"""#!/usr/bin/env python3
import json, os, sys
if sys.argv[1:2] == ["--section"]:
    print(json.dumps(json.loads(os.environ.get("FAKE_SECTIONS", "{}")).get(sys.argv[2], {})))
else:
    keys = json.loads(os.environ.get("FAKE_KEYS", "{}"))
    print(keys.get(sys.argv[1] + "." + sys.argv[2], sys.argv[-1] if len(sys.argv) > 3 else ""))
"""

QUSER_CONSOLE = """ USERNAME              SESSIONNAME        ID  STATE   IDLE TIME  LOGON TIME
>user                  console             1  Active      none   11/28/2026 9:01 AM
"""
QUSER_NOBODY = """ USERNAME              SESSIONNAME        ID  STATE   IDLE TIME  LOGON TIME
 admin                                     2  Disc          5  11/28/2026 8:00 AM
"""


class _Env(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-rdp-windows-test-")
        self.bin = os.path.join(self.tmp, "bin")
        os.mkdir(self.bin)
        _GNOME._bin(self.bin, "mios-toml-get", FAKE_TOML)
        self.remote = dict(SSOT["windows"]["remote"])
        self.keys = {"identity.username": "user", "identity.admin_username": "admin", "identity.hostname": "mios-1.tail.test",
                     "ports.windows_rdp": str(SSOT["ports"]["windows_rdp"]), "ports.sunshine": str(SSOT["ports"]["sunshine"])}

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_rdp(self, *args, sections=None, **extra):
        env = {"PATH": self.bin + ":/usr/bin:/bin", "MIOS_TOML_GET": os.path.join(self.bin, "mios-toml-get"),
               "FAKE_KEYS": json.dumps(self.keys), "FAKE_SECTIONS": json.dumps(sections or {"windows.remote": self.remote}),
               "HOME": self.tmp, "LANG": "C"}
        env.update(extra)
        return subprocess.run(["bash", _RDP, *args], capture_output=True, text=True, timeout=60, env=env)

    def sessions(self, quser, *extra):
        q = os.path.join(self.tmp, "quser.txt")
        with open(q, "w") as f:
            f.write(quser)
        r = self.run_rdp("windows-sessions", "--quser", q, *extra)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout


class TestWindowsSessionChoice(_Env):
    def test_stream_first_then_reconnect_as_console_user_then_other_user_with_warning(self):
        d = json.loads(self.sessions(QUSER_CONSOLE))
        self.assertEqual(d["console_user"], "user")
        ids = [o["id"] for o in d["options"]]
        self.assertEqual(ids, ["stream", "rdp-console", "rdp-admin"])
        stream, same, other = d["options"]
        self.assertIs(stream["default"], True)
        self.assertEqual(stream["address"], "mios-1.tail.test:%d" % SSOT["ports"]["sunshine"])
        self.assertIsNone(stream["disconnects"])
        self.assertEqual(same["user"], ".\\user")
        self.assertIs(same["reconnects"], True)
        self.assertNotIn("warning", same)
        self.assertEqual(other["user"], ".\\admin")
        self.assertIs(other["explicit"], True)
        self.assertEqual(other["warning"], "this disconnects the active console session of user")
        self.assertEqual(other["disconnects"], "user")

    def test_no_console_session_offers_rdp_without_a_warning(self):
        d = json.loads(self.sessions(QUSER_NOBODY))
        self.assertIsNone(d["console_user"])
        rdp = [o for o in d["options"] if o["transport"] == "rdp"]
        self.assertEqual([o["user"] for o in rdp], [".\\user", ".\\admin"])
        self.assertFalse([o for o in rdp if "warning" in o])  # nothing to disconnect

    def test_unqueryable_console_warns_on_every_rdp_option(self):
        r = self.run_rdp("windows-sessions", sections={"windows.remote": dict(self.remote, console_probe="/nonexistent")})
        self.assertEqual(r.returncode, 0, r.stderr)
        d = json.loads(r.stdout)
        self.assertIs(d["probed"], False)
        self.assertTrue(all("warning" in o for o in d["options"] if o["transport"] == "rdp"))

    def test_rdp_uri_and_file_use_the_local_account_form(self):
        d = json.loads(self.sessions(QUSER_CONSOLE))
        same = d["options"][1]
        q = urllib.parse.unquote(same["uri"][len("rdp://"):])
        self.assertIn("full address=s:mios-1.tail.test:%d" % SSOT["ports"]["windows_rdp"], q)
        self.assertIn("username=s:.\\user", q)
        text = self.sessions(QUSER_CONSOLE, "--rdp-file", "rdp-console")
        self.assertIn("username:s:.\\user", text)
        self.assertIn("full address:s:mios-1.tail.test:%d" % SSOT["ports"]["windows_rdp"], text)
        self.assertIn("authentication level:i:2", text)
        self.assertNotIn("@", text)

    def test_never_a_microsoft_account_form(self):
        for form in ("{user}@outlook.com", "MicrosoftAccount\\{user}@x", "no-user-placeholder"):
            with self.subTest(form=form):
                r = self.run_rdp("windows-sessions", "--quser", "/dev/null",
                                 sections={"windows.remote": dict(self.remote, account_form=form)})
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("account_form", r.stderr)

    def test_hostile_names_are_dropped(self):
        self.keys["identity.admin_username"] = "x;rm -rf"
        d = json.loads(self.sessions(">evil$(id)       console    1  Active  none  11/28/2026\n"))
        self.assertIsNone(d["console_user"])
        self.assertEqual([o["user"] for o in d["options"] if o["transport"] == "rdp"], [".\\user"])

    def test_identity_section_is_never_read_wholesale(self):
        # [identity] carries credentials: only the account-name keys are asked for.
        log = os.path.join(self.tmp, "toml.log")
        _GNOME._bin(self.bin, "mios-toml-get", FAKE_TOML.replace("import json, os, sys",
                    "import json, os, sys\nopen(%r, 'a').write(' '.join(sys.argv[1:]) + '\\n')" % log))
        self.sessions(QUSER_CONSOLE)
        with open(log) as f:
            calls = f.read().splitlines()
        self.assertNotIn("--section identity", calls)
        self.assertTrue([c for c in calls if c.startswith("identity username")])


if __name__ == "__main__":
    unittest.main(verbosity=2)
