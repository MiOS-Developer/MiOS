#!/usr/bin/env python3
# AI-hint: Runs mios-keyring-autounlock on a private session bus and checks that programs can save secrets without a password prompt.
# AI-related: /usr/libexec/mios/mios-keyring-autounlock
import os, pathlib, shutil, subprocess, tempfile, unittest

HELPER = pathlib.Path(__file__).resolve().parents[1] / "usr/libexec/mios/mios-keyring-autounlock"
NEEDS = ("gnome-keyring-daemon", "secret-tool", "busctl")
SAVE = '''(printf ok | timeout 8 secret-tool store --label=t a b) 2>/dev/null; echo "saved=$(timeout 5 secret-tool lookup a b)"'''
OLD = 'printf old | gnome-keyring-daemon --replace --unlock --components=secrets --daemonize >/dev/null 2>&1; sleep 1; '


@unittest.skipUnless(all(map(shutil.which, NEEDS)) and shutil.which("dbus-run-session"), "keyring programs are not installed")
class KeyringTests(unittest.TestCase):
    def run_session(self, script):
        with tempfile.TemporaryDirectory() as root:
            env = {"PATH": os.environ["PATH"], "HOME": root, "XDG_RUNTIME_DIR": root + "/run", "XDG_DATA_HOME": root + "/data",
                   "HELPER": str(HELPER), "LANG": "C.UTF-8"}
            for name in ("run", "data"):
                os.mkdir(f"{root}/{name}", 0o700)
            return subprocess.run(["dbus-run-session", "--", "bash", "-c", script], env=env, text=True,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=90).stdout

    def test_first_start_creates_an_open_keyring(self):
        self.assertIn("saved=ok", self.run_session(f'"$HELPER" >/dev/null 2>&1; {SAVE}'))

    def test_program_that_asks_after_a_crash_gets_an_open_keyring(self):
        out = self.run_session('"$HELPER" >/dev/null 2>&1; kill -9 $(busctl --user status org.freedesktop.secrets | '
                               f'sed -n "s/^PID=//p"); sleep 1; {SAVE}')
        self.assertIn("saved=ok", out)

    def test_empty_keyring_with_another_password_is_set_aside(self):
        out = self.run_session(f'{OLD}"$HELPER" >/dev/null 2>&1; {SAVE}; ls "$XDG_DATA_HOME/keyrings"')
        self.assertIn("saved=ok", out)
        self.assertIn("login.keyring.old-", out)

    def test_keyring_with_secrets_is_never_moved(self):
        out = self.run_session(f'{OLD}{SAVE}; "$HELPER" >/dev/null 2>&1; ls "$XDG_DATA_HOME/keyrings"')
        self.assertIn("saved=ok", out)
        self.assertNotIn(".old-", out)


if __name__ == "__main__":
    unittest.main()
