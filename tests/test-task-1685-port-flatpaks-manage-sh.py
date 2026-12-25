#!/usr/bin/env python3
# AI-hint: golden test: Rust mios-flatpaks must issue the same flatpak argv as the original flatpaks-manage.sh body (task 1685).
import os, shutil, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHIM = ROOT / "usr/libexec/mios/flatpaks-manage.sh"
RUST_PATH = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1685/target"))

def base_bash():
    r = subprocess.run(["git", "-C", str(ROOT), "show", "4417bdf52:usr/libexec/mios/flatpaks-manage.sh"],
                       capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None

def native_bin():
    cands = [TARGET / "x86_64-unknown-linux-musl/release/mios-flatpaks", TARGET / "release/mios-flatpaks"]
    b = next((c for c in cands if c.exists()), cands[0])
    if not b.exists():
        env = dict(os.environ, PATH=RUST_PATH + ":" + os.environ["PATH"], CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=str(TARGET))
        subprocess.run(["cargo", "build", "--release", "-p", "mios-flatpaks", "--offline"],
                       cwd=ROOT / "tools/native", env=env, check=True, capture_output=True)
        b = next((c for c in cands if c.exists()), cands[0])
    return b

class Golden(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="t1685-"))
        cls.addClassCleanup(shutil.rmtree, cls.tmp, True)
        stubs = cls.tmp / "bin"; stubs.mkdir()
        cls.log = cls.tmp / "log"
        def stub(name, body):
            p = stubs / name; p.write_text("#!/bin/sh\n" + body); p.chmod(0o755)
        stub("flatpak", 'if [ "$1" = remotes ]; then echo flathub; echo extra; exit 0; fi\n'
                        'for a in "$@"; do printf "%s\\n" "$a"; done >> "$FPLOG"; echo -- >> "$FPLOG"\n[ -n "$FPFAIL" ] && [ "$1" = "$FPFAIL" ] && exit 3; exit 0\n')
        stub("sudo", 'shift; exec "$@"\n')   # drops -E, runs the script as-is (not root)
        stub("id", 'echo 0\n')               # bash `id -u` -> root; skips nothing else
        cls.stubs = stubs
        old = base_bash()
        cls.old = None
        if old:
            cls.old = cls.tmp / "old.sh"; cls.old.write_text(old); cls.old.chmod(0o755)
        cls.new = native_bin()

    def run_one(self, cmd, args, fail=""):
        self.log.write_text("")
        env = {"PATH": f"{self.stubs}:/usr/bin:/bin", "FPLOG": str(self.log), "FPFAIL": fail,
               "MIOS_FLATPAKS_SUDO": str(self.stubs / "sudo"), "HOME": str(self.tmp)}
        r = subprocess.run(["unshare", "-Ur"] + cmd + args, env=env, capture_output=True, text=True)
        return r.returncode, self.log.read_text()

    def both(self, args, fail=""):
        new = self.run_one([str(self.new)], args, fail)
        if self.old:
            old = self.run_one(["bash", str(self.old)], args, fail)
            return new, old
        return new, None

    def test_list_search_argv_match(self):
        for a in (["list"], ["ls", "--columns=name"], [], ["search", "firefox", "x y"]):
            new, old = self.both(a)
            self.assertEqual(new[0], 0)
            if old: self.assertEqual(new, old, a)
        self.assertIn("--columns=application,version,branch,origin", self.run_one([str(self.new)], [])[1])

    def test_root_verbs_argv_match(self):
        cases = [["add", "flathub:org.a.B"], ["add", "flathub", "org.a.B", "org.c.D"],
                 ["add", "extra:x", "y:z"], ["install", "unknown", "org.a.B"][:2] + ["r:q"],
                 ["remove", "flathub:org.a.B", "org.c.D"], ["rm", "org.x"],
                 ["update"], ["upgrade", "--appstream"]]
        for a in cases:
            new, old = self.both(a)
            self.assertEqual(new[0], 0, a)
            if old: self.assertEqual(new, old, a)
        log = self.run_one([str(self.new)], ["add", "flathub", "a.b", "c.d"])[1].split("\n")
        self.assertEqual(log[:7], ["install", "--system", "--noninteractive", "--assumeyes", "flathub", "a.b", "c.d"])

    def test_shim_is_thin(self):
        self.assertLess(len(SHIM.read_text().splitlines()), 15)
        self.assertIn("mios-flatpaks", SHIM.read_text())

    def test_negative_usage_and_unknown(self):
        self.assertEqual(self.run_one([str(self.new)], ["add"])[0], 2)
        self.assertEqual(self.run_one([str(self.new)], ["search"])[0], 2)
        self.assertEqual(self.run_one([str(self.new)], ["bogus"])[0], 2)

    def test_failure_status_propagates(self):
        self.assertEqual(self.run_one([str(self.new)], ["list"], fail="list")[0], 3)

if __name__ == "__main__":
    unittest.main()
