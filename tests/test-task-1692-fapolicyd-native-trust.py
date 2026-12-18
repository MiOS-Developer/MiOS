#!/usr/bin/env python3
# AI-hint: task_1692 -- stage 40 enrols every native /usr/libexec/mios ELF in the fapolicyd trust manifest and the drift check fails on an unlisted one.
# AI-related: automation/40-fapolicyd-trust.sh, automation/98-drift-checks.sh, usr/lib/fapolicyd/mios-native-trust-check.sh
"""Runs stage 40 against a scratch root with stub miosd/fapolicyd-cli/systemctl; never touches the host."""
import os, pathlib, stat, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
ELF = b"\x7fELF" + b"\0" * 60

# Every stub refuses to run unless it is handed a root inside the test's own temp dir.
STUB_MIOSD = """#!/usr/bin/env bash
echo "miosd $*" >> "$STUB_LOG"
root=; while [ $# -gt 0 ]; do [ "$1" = --root ] && root="$2"; shift; done
case "$root" in "$STUB_SCRATCH"/*) ;; *) echo "stub miosd: refusing root='$root' (outside scratch $STUB_SCRATCH)" >&2; exit 97;; esac
mkdir -p "$root/etc/fapolicyd/trust.d"; : > "$root/etc/fapolicyd/trust.d/mios-native"
for f in "$root"/usr/libexec/mios/*; do
  [ -n "$STUB_SKIP" ] && [ "$(basename "$f")" = "$STUB_SKIP" ] && continue
  [ "$(head -c4 "$f")" = "$(printf '\\177ELF')" ] && echo "${f#$root} $(stat -c %s "$f") deadbeef" >> "$root/etc/fapolicyd/trust.d/mios-native"
done
exit 0
"""


class Native(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-t1692-")
        self.addCleanup(self.tmp.cleanup)
        t = pathlib.Path(self.tmp.name)
        self.root, self.bin = t / "root", t / "bin"
        (self.root / "usr/libexec/mios").mkdir(parents=True)
        self.bin.mkdir()
        for n in ("alpha", "beta"):
            self.mk(n, ELF)
        self.mk("script.sh", b"#!/bin/sh\n")
        self.stub("miosd", STUB_MIOSD)
        self.stub("fapolicyd-cli", 'echo "cli $*" >> "$STUB_LOG"\necho "stub fapolicyd-cli: refusing, no scratch root is passable" >&2\nexit 97\n')
        self.stub("systemctl", 'echo "systemctl $*" >> "$STUB_LOG"\n[ "$1" = is-enabled ] && echo masked\nexit 0\n')
        self.log = t / "log"
        self.log.touch()

    def mk(self, name, data, mode=0o755):
        p = self.root / "usr/libexec/mios" / name
        p.write_bytes(data)
        p.chmod(mode)

    def stub(self, name, body):
        p = self.bin / name
        p.write_text(body if body.startswith("#!") else "#!/usr/bin/env bash\n" + body)
        p.chmod(0o755)

    def env(self, **kw):
        e = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", STUB_LOG=str(self.log),
                 STUB_SKIP="", STUB_SCRATCH=self.tmp.name, MIOS_FAPOLICYD_ROOT=str(self.root),
                 MIOS_MIOSD_BIN=str(self.bin / "miosd"))
        e.update(kw)
        return e

    def stage(self, **kw):
        return subprocess.run(["bash", str(ROOT / "automation/40-fapolicyd-trust.sh")],
                              env=self.env(**kw), capture_output=True, text=True, timeout=20)

    def drift(self, **kw):
        for rel in ("usr/share/mios/mios.toml", "usr/lib/fapolicyd/mios-native-trust-check.sh"):
            dst = self.root / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            if not dst.exists():
                dst.symlink_to(ROOT / rel)
        kw.setdefault("MIOS_DRIFT_CHECK_ROOT", str(self.root))
        return subprocess.run(["bash", str(ROOT / "automation/98-drift-checks.sh"), "check_fapolicyd_native_trust"],
                              env=self.env(MIOS_FAPOLICYD_MANIFEST=str(self.root / "etc/fapolicyd/trust.d/mios-native"), **kw),
                              capture_output=True, text=True, timeout=20)

    def test_stage_enrols_every_binary(self):
        r = self.stage()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("--refresh-trust", self.log.read_text())
        m = (self.root / "etc/fapolicyd/trust.d/mios-native").read_text()
        self.assertIn("/usr/libexec/mios/alpha ", m)
        self.assertIn("/usr/libexec/mios/beta ", m)
        self.assertNotIn("script.sh", m)

    def test_stage_fails_when_a_binary_is_not_enrolled(self):
        r = self.stage(STUB_SKIP="beta")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("/usr/libexec/mios/beta", r.stdout + r.stderr)

    def test_drift_check_passes_then_fails_on_new_or_changed_binary(self):
        self.assertEqual(self.stage().returncode, 0)
        r = self.drift()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.mk("gamma", ELF)
        r = self.drift()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("/usr/libexec/mios/gamma", r.stdout + r.stderr)
        self.mk("gamma", ELF + b"x")  # enrolled size no longer matches
        self.mk("alpha", ELF + b"grown")
        r = self.drift()
        self.assertIn("/usr/libexec/mios/alpha", r.stdout + r.stderr)

    def test_checker_ignores_symlinks_and_writable_files(self):
        self.assertEqual(self.stage().returncode, 0)
        os.symlink("alpha", self.root / "usr/libexec/mios/link")
        self.mk("writable", ELF, 0o777)
        c = subprocess.run([str(ROOT / "usr/lib/fapolicyd/mios-native-trust-check.sh"), str(self.root)],
                           env=self.env(), capture_output=True, text=True, timeout=20)
        self.assertEqual(c.returncode, 0, c.stdout + c.stderr)


if __name__ == "__main__":
    unittest.main()
