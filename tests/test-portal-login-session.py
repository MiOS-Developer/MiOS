#!/usr/bin/env python3
# AI-hint: Positive and negative controls for the Linux MiOS Portal session at sign-in: [desktop.portal].start_on_login, the mios-portal-home.service user unit (one-shot, mios-desktop.target, rendered from [user_units]) and `mios-portal --login`, which asks the compositor to open the Portal home only when the flag is true; the Linux side of MiOS-Xbox's Portal gaming home.
# AI-related: usr/bin/mios-portal, usr/share/mios/mios.toml [desktop.portal] [user_units."mios-portal-home.service"], usr/lib/systemd/user/mios-portal-home.service
# AI-functions: run_login, TestSsot, TestLogin
"""The unit and flag are read from the repository; `mios-portal --login` runs against fake mios-toml-get and hyprctl."""

import os
import subprocess
import tempfile
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
UNIT = "mios-portal-home.service"

FAKE_TOML_GET = r'''#!/bin/sh
# --dump <section> k1 k2 ...: print k=v for every key; "<section> <key>": print one value.
if [ "$1" = --dump ]; then
    shift 2
    for k in "$@"; do printf '%s=%s\n' "$k" 8700; done
    exit 0
fi
case "$1 $2" in
    "desktop.portal start_on_login") printf '%s\n' "$FAKE_START_ON_LOGIN" ;;
    *) printf '%s\n' 8700 ;;
esac
'''

FAKE_HYPRCTL = '#!/bin/sh\nprintf "%s\\n" "$*" >> "$FAKE_HYPRCTL_LOG"\n'


def run_login(flag):
    with tempfile.TemporaryDirectory() as tmp:
        bindir = os.path.join(tmp, "bin")
        os.mkdir(bindir)
        for name, body in (("mios-toml-get", FAKE_TOML_GET), ("hyprctl", FAKE_HYPRCTL)):
            path = os.path.join(bindir, name)
            with open(path, "w") as f:
                f.write(body)
            os.chmod(path, 0o755)
        log = os.path.join(tmp, "hyprctl.log")
        env = dict(os.environ, PATH=bindir + ":/usr/bin:/bin", FAKE_START_ON_LOGIN=flag, FAKE_HYPRCTL_LOG=log,
                   XDG_RUNTIME_DIR=tmp, MIOS_PORTAL_BIN=os.path.join(tmp, "absent"))
        script = os.path.join(REPO, "usr/bin/mios-portal")
        proc = subprocess.run(["sh", script, "--login"], env=env, capture_output=True, text=True, timeout=30)
        calls = open(log).read().splitlines() if os.path.exists(log) else []
        return proc, calls, script


class TestSsot(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(REPO, "usr/share/mios/mios.toml"), "rb") as f:
            cls.toml = tomllib.load(f)

    def test_positive_a_desktop_signs_in_to_the_portal_by_default(self):
        self.assertIs(self.toml["desktop"]["portal"]["start_on_login"], True)

    def test_positive_the_unit_is_a_one_shot_of_the_desktop_session(self):
        u = self.toml["user_units"][UNIT]
        self.assertEqual(u["Service"]["Type"], "oneshot")
        self.assertEqual(u["Service"]["ExecStart"], "/usr/bin/mios-portal --login")
        self.assertEqual(u["Service"]["ExecCondition"], "/usr/bin/hyprctl -q version")
        self.assertEqual(u["Install"]["WantedBy"], "mios-desktop.target")
        self.assertEqual(u["Unit"]["PartOf"], "mios-desktop.target")
        wants = self.toml["user_units"]["mios-desktop.target"]["Unit"]["Wants"].split()
        self.assertIn(UNIT, wants)

    def test_positive_the_rendered_unit_is_shipped(self):
        path = os.path.join(REPO, "usr/lib/systemd/user", UNIT)
        text = open(path).read()
        self.assertIn("ExecStart=/usr/bin/mios-portal --login\n", text)
        self.assertIn("WantedBy=mios-desktop.target\n", text)
        self.assertIn("Type=oneshot\n", text)


class TestLogin(unittest.TestCase):
    def test_positive_true_opens_the_portal_through_the_compositor(self):
        proc, calls, script = run_login("true")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, ["-q eval hl.dispatch(hl.dsp.exec_cmd('%s'))" % script])

    def test_negative_false_keeps_the_portal_closed(self):
        proc, calls, _ = run_login("false")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, [])

    def test_negative_a_missing_value_keeps_the_portal_closed(self):
        proc, calls, _ = run_login("")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
