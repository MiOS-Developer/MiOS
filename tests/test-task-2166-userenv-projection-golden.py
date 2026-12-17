#!/usr/bin/env python3
# AI-hint: Golden test for task_2166 -- the sorted MIOS_* projection that tools/lib/userenv.sh builds from the vendor mios.toml must equal tests/golden/userenv-projection.snap byte for byte; the future Rust resolver must reproduce that snapshot.
# AI-related: tools/lib/userenv.sh, usr/lib/mios/userenv.sh, tests/golden/userenv-projection.snap, tools/check-runtime.py
"""Run `python3 tests/test-task-2166-userenv-projection-golden.py`.

Regenerate the golden under review with MIOS_UPDATE_GOLDEN=1 (the python twin of
`cargo insta accept`). The snapshot uses insta's .snap layout so a Rust test can
`include_str!` it, strip the header and compare.
"""
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SNAP = os.path.join(ROOT, "tests", "golden", "userenv-projection.snap")
SNAP_HEAD = ("---\nsource: tests/test-task-2166-userenv-projection-golden.py\n"
             "expression: userenv_projection\n---\n")


def project(vendor=None, user_toml=None, extra_env=None):
    """Source userenv.sh in a clean env and return {KEY: VALUE} for MIOS_*."""
    vendor = vendor or os.path.join(ROOT, "usr/share/mios/mios.toml")
    with tempfile.TemporaryDirectory(prefix="mios-userenv-golden-") as scratch:
        env = {
            "PATH": "/usr/bin:/bin", "HOME": os.path.join(scratch, "home"),
            "MIOS_VENDOR_TOML": vendor,
            "MIOS_HOST_TOML": os.path.join(scratch, "absent-host.toml"),
            "MIOS_USER_TOML": user_toml or os.path.join(scratch, "absent-user.toml"),
            "MIOS_ROOT": ROOT,
            # Pin the pure-shell/Python tier: hermetic, independent of any installed binary.
            "MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL": "false",
            "MIOS_RESOLVER_NATIVE": "0",
        }
        env.update(extra_env or {})
        os.makedirs(env["HOME"])
        out = subprocess.run(
            ["bash", "-c", 'cd "$1" && source tools/lib/userenv.sh && env -0', "_", ROOT],
            env=env, capture_output=True, check=True, timeout=300).stdout.decode()
        sub = {ROOT: "<ROOT>", scratch: "<SCRATCH>"}
        proj = {}
        for item in out.split("\0"):
            k, sep, v = item.partition("=")
            if sep and k.startswith("MIOS_"):
                for a, b in sub.items():
                    v = v.replace(a, b)
                proj[k] = v
        return proj


def render(proj):
    def esc(v):
        return v.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r")
    return SNAP_HEAD + "".join(f"{k}={esc(proj[k])}\n" for k in sorted(proj))


def diff_keys(expected, actual):
    e = dict(l.split("=", 1) for l in expected.splitlines()[5:] if "=" in l)
    a = dict(l.split("=", 1) for l in actual.splitlines()[5:] if "=" in l)
    return sorted(k for k in set(e) | set(a) if e.get(k) != a.get(k))


class UserenvProjectionGolden(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.proj = project()
        cls.text = render(cls.proj)

    def test_projection_matches_committed_golden(self):
        if os.environ.get("MIOS_UPDATE_GOLDEN") == "1":
            with open(SNAP, "w", encoding="utf-8", newline="\n") as f:
                f.write(self.text)
        self.assertTrue(os.path.isfile(SNAP), f"golden missing: {SNAP}")
        with open(SNAP, encoding="utf-8", newline="") as f:
            golden = f.read()
        changed = diff_keys(golden, self.text)
        self.assertEqual([], changed[:20], f"{len(changed)} MIOS_* keys differ from the golden; "
                         "review then rerun with MIOS_UPDATE_GOLDEN=1")
        self.assertEqual(golden, self.text)

    def test_projection_is_substantial_sorted_and_path_neutral(self):
        self.assertGreater(len(self.proj), 1000)
        for k in ("MIOS_IDENTITY_USERNAME", "MIOS_PG_BIND_ADDR", "MIOS_VENDOR_TOML"):
            self.assertIn(k, self.proj)
        self.assertNotIn(ROOT, self.text)
        self.assertNotIn("/var/tmp/mios-lane", self.text)
        self.assertEqual(self.text, render(project()))  # deterministic

    def test_negative_value_change_is_detected(self):
        with tempfile.TemporaryDirectory(prefix="mios-userenv-golden-") as d:
            user = os.path.join(d, "mios.toml")
            with open(user, "w") as f:
                f.write('[identity]\nusername = "goldenprobe"\n')
            changed = project(user_toml=user)
        self.assertEqual("goldenprobe", changed.get("MIOS_IDENTITY_USERNAME"))
        self.assertIn("MIOS_IDENTITY_USERNAME", diff_keys(self.text, render(changed)))

    def test_negative_ambient_env_and_dropped_key_are_not_masked(self):
        # an ambient MIOS_* var must not leak into a projection (env -i discipline)
        os.environ["MIOS_GOLDEN_AMBIENT_PROBE"] = "1"
        try:
            self.assertNotIn("MIOS_GOLDEN_AMBIENT_PROBE", project())
        finally:
            del os.environ["MIOS_GOLDEN_AMBIENT_PROBE"]
        fewer = dict(self.proj)
        fewer.pop("MIOS_PG_BIND_ADDR")
        self.assertEqual(["MIOS_PG_BIND_ADDR"], diff_keys(self.text, render(fewer)))


if __name__ == "__main__":
    unittest.main()
