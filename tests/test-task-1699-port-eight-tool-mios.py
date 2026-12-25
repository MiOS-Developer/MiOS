#!/usr/bin/env python3
# AI-hint: Task 1699 gate: native mios-flatpak crate is registered and its JSON envelopes match the bash CLI byte for byte.
# AI-related: tools/native/mios-flatpak, usr/libexec/mios/mios-flatpak, usr/share/mios/mios.toml
"""Run: python3 tests/test-task-1699-port-eight-tool-mios.py
Parity cases need the built binary: set MIOS_FLATPAK_NATIVE_BIN, or build
`cargo build -p mios-flatpak` into /var/tmp/mios-lane-x570-t1699/target."""
import os, shutil, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASH = ROOT / "usr/libexec/mios/mios-flatpak"
STUB = r'''#!/bin/bash
case "$1" in
  search)
    case "$*" in
      *spotify*) printf 'com.spotify.Client\tSpotify\tMusic "quoted" \xc3\xa9\t1.2\tstable\tflathub\nApplication\tx\tx\tx\tx\tx\n' ;;
      *) printf 'org.a.One\tFoo\td\t1\tstable\tflathub\norg.b.Two\tFoo Bar\td\t2\tstable\tflathub\n' ;;
    esac ;;
  remote-info) [ "$3" = "com.spotify.Client" ] && exit 0; exit 1 ;;
  install|update|uninstall|list|info|remotes) echo "ran $*"; echo "err \"x\"\\ $1" >&2; [[ "$*" == *fail* ]] && exit 3; exit 0 ;;
esac
'''

def native_bin():
    t = os.environ.get("CARGO_TARGET_DIR") or "/var/tmp/mios-lane-x570-t1699/target"
    c = [os.environ.get("MIOS_FLATPAK_NATIVE_BIN", ""),
         f"{t}/x86_64-unknown-linux-musl/debug/mios-flatpak",
         f"{t}/debug/mios-flatpak",
         f"{t}/release/mios-flatpak"]
    return next((p for p in c if p and os.access(p, os.X_OK)), None)

class Registration(unittest.TestCase):
    def test_crate_and_registration(self):
        self.assertTrue((ROOT / "tools/native/mios-flatpak/src/main.rs").is_file())
        self.assertIn('"mios-flatpak"', (ROOT / "tools/native/Cargo.toml").read_text())
        self.assertIn('"mios-flatpak"', (ROOT / "usr/share/mios/mios.toml").read_text())

    def test_bash_dispatches_native(self):
        self.assertIn("MIOS_FLATPAK_NATIVE", BASH.read_text())

    def test_negative_unregistered_name_absent(self):
        self.assertNotIn('"mios-flatpak-nope"', (ROOT / "tools/native/Cargo.toml").read_text())

class Parity(unittest.TestCase):
    def setUp(self):
        self.nb = native_bin()
        if not self.nb:
            self.fail("native mios-flatpak binary not built (set MIOS_FLATPAK_NATIVE_BIN)")
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d, True)
        stub = Path(self.d, "flatpak"); stub.write_text(STUB); stub.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{self.d}:/usr/bin:/bin", MIOS_FLATPAK_NATIVE="/nonexistent",
                        MIOS_FLATPAK_SSOT="/nonexistent", MIOS_FLATPAK_DEFAULT_SCOPE="user")

    def both(self, *a):
        b = subprocess.run(["bash", str(BASH), *a], capture_output=True, env=self.env)
        n = subprocess.run([self.nb, *a], capture_output=True, env=self.env)
        return b, n

    def check(self, *a):
        b, n = self.both(*a)
        self.assertEqual((b.stdout, b.returncode), (n.stdout, n.returncode), a)
        return n

    def test_search(self):  self.check("search", "spotify", "-n", "3")
    def test_list(self):    self.check("list")
    def test_show(self):    self.check("show", "com.spotify.Client")
    def test_remotes(self): self.check("remotes")
    def test_install_user(self): self.check("install", "com.spotify.Client", "user")
    def test_install_guess(self): self.check("install", "spotify", "--user")
    def test_install_ambiguous_error(self):
        n = self.check("install", "foo bar", "--user")
        self.assertEqual(n.returncode, 1); self.assertIn(b"did_you_mean", n.stdout)
    def test_upgrade_user(self): self.check("upgrade", "com.spotify.Client", "--user")
    def test_error_path(self):
        self.assertEqual(self.check("search").returncode, 2)
        self.assertEqual(self.check("bogus").returncode, 64)
        self.assertEqual(self.check("install").returncode, 2)
    def test_failing_exit_code_envelope(self):
        n = self.check("uninstall", "fail", "--user"); self.assertIn(b'"ok": false', n.stdout)
    def test_missing_flatpak(self):
        env = dict(self.env, PATH="/nonexistent")
        n = subprocess.run([self.nb, "list"], capture_output=True, env=env)
        self.assertEqual(n.stdout, b'{"ok":false,"verb":"list","error":"flatpak not on PATH"}\n')

if __name__ == "__main__":
    unittest.main()
