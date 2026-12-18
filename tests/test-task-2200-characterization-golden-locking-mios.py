#!/usr/bin/env python3
# AI-hint: Locks the mios-env-snapshot --normalize contract: over a fixed vendor mios.toml the snapshot, built under two different tree paths, equals one inline golden with the tree path written @ROOT@; a leaked runner path, PID, ISO timestamp or current-epoch value fails with exit 3.
# AI-related: usr/libexec/mios/mios-env-snapshot, tools/native/mios-gen/src/env_snapshot.rs, usr/share/mios/reference/env-baseline.txt, automation/98-drift-checks.sh (check_resolved_env_lossless)
# AI-functions: build_tree, snapshot, TestEnvSnapshotNormalize
# MIOS_GEN_BIN selects the mios-gen under test (default: tree build, else installed).
import os, shutil, subprocess, tempfile, time, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ADAPTER = ROOT / "usr/libexec/mios/mios-env-snapshot"

GOLDEN = """MIOS_DEMO_HOME=@ROOT@/usr/share/demo
MIOS_DEMO_LIST=a,b
MIOS_DEMO_NAME=alpha
MIOS_DEMO_PORT=8080
MIOS_PG_BIND_ADDR=127.0.0.1
"""


def gen_bin():
    for c in (os.environ.get("MIOS_GEN_BIN"),
              ROOT / "tools/native/target/release/mios-gen",
              ROOT / "tools/native/target/debug/mios-gen",
              "/usr/libexec/mios/mios-gen", "/usr/bin/mios-gen"):
        if c and os.access(c, os.X_OK):
            return str(c)
    return None


def build_tree(base, extra=""):
    tree = Path(base)
    (tree / "usr/share/mios").mkdir(parents=True)
    (tree / "usr/libexec/mios").mkdir(parents=True)
    shutil.copy(ADAPTER, tree / "usr/libexec/mios/mios-env-snapshot")
    (tree / "usr/share/mios/mios.toml").write_text(
        '[demo]\nname = "alpha"\nport = 8080\nlist = ["a", "b"]\n'
        f'home = "{tree}/usr/share/demo"\n{extra}')
    return tree


def snapshot(tree):
    env = {"PATH": "/usr/bin:/bin", "MIOS_GEN_BIN": gen_bin()}
    return subprocess.run(
        ["bash", str(tree / "usr/libexec/mios/mios-env-snapshot"), "--normalize"],
        env=env, capture_output=True, text=True)


def fixture_lines(out):
    return "".join(l + "\n" for l in out.splitlines()
                   if l.startswith(("MIOS_DEMO_", "MIOS_PG_BIND_ADDR=")))


@unittest.skipUnless(gen_bin(), "no mios-gen binary (set MIOS_GEN_BIN)")
class TestEnvSnapshotNormalize(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="envsnap-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def tree(self, name, extra=""):
        return build_tree(Path(self.tmp) / name / "deep", extra)

    def test_golden_and_two_runner_paths_agree(self):
        a, b = self.tree("runner-a"), self.tree("srv/other-runner-b")
        ra, rb = snapshot(a), snapshot(b)
        self.assertEqual(ra.returncode, 0, ra.stderr)
        self.assertEqual(rb.returncode, 0, rb.stderr)
        self.assertEqual(fixture_lines(ra.stdout), GOLDEN)
        self.assertEqual(ra.stdout, rb.stdout)
        self.assertNotIn(str(a), ra.stdout)
        self.assertNotIn(str(b), rb.stdout)

    def test_leaks_fail(self):
        now = int(time.time())
        cases = {
            "runner temp path": 'tmpdir = "/tmp/tmp.AbCdEf1234/work"',
            "pid token": 'who = "pid=4242"',
            "proc path": 'who = "/proc/31337/fd"',
            "timestamp": 'stamp = "2026-12-17T10:11:12Z"',
            "current epoch": f"stamp = {now}",
        }
        for label, line in cases.items():
            with self.subTest(label):
                r = snapshot(self.tree(label.replace(" ", "-"), f"[leak]\n{line}\n"))
                self.assertEqual(r.returncode, 3, r.stdout[-200:])
                self.assertIn("runner-bound", r.stderr)
                self.assertEqual(r.stdout, "")

    def test_pinned_constants_pass(self):
        r = snapshot(self.tree("pinned", "[pin]\nepoch = 1796337697\ndir = \"/var/tmp/mios-bake-cache\"\n"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("MIOS_PIN_EPOCH=1796337697", r.stdout)


if __name__ == "__main__":
    unittest.main()
