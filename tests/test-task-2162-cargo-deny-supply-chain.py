#!/usr/bin/env python3
# AI-hint: task 2162 - check_cargo_deny must execute cargo-deny against tools/native/deny.toml.
# AI-related: tools/native/deny.toml, automation/98-drift-checks.sh
import os, re, stat, subprocess, tempfile, unittest, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GATE = ROOT / "automation" / "98-drift-checks.sh"


def run_check(stub_body=None, env_extra=None, policy=True):
    """Run check_cargo_deny with a scratch PATH holding an optional cargo-deny stub."""
    with tempfile.TemporaryDirectory() as td:
        bindir = Path(td) / "bin"
        bindir.mkdir()
        for tool in ("bash", "dirname", "cat", "tail", "printf", "env", "date", "mktemp", "rm", "grep", "sed", "tr", "cut", "sort", "uniq", "head", "wc", "ls", "python3", "git", "cp", "mkdir", "basename", "readlink", "awk"):
            p = subprocess.run(["bash", "-c", f"command -v {tool}"], capture_output=True, text=True).stdout.strip()
            if p:
                (bindir / tool).symlink_to(p)
        log = Path(td) / "args.log"
        if stub_body is not None:
            stub = bindir / "cargo-deny"
            stub.write_text(f'#!/bin/bash\necho "$@" >> {log}\n{stub_body}\n')
            stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
            (bindir / "cargo").write_text(f'#!/bin/bash\nshift\nexec {stub} "$@"\n')
            (bindir / "cargo").chmod(0o755)
        env = {"PATH": str(bindir), "HOME": td, "MIOS_DRIFT_ROOT": str(ROOT), "MIOS_DRIFT_CHECK_ROOT": str(ROOT)}
        env.update(env_extra or {})
        r = subprocess.run(["bash", str(GATE), "check_cargo_deny"], capture_output=True, text=True, env=env, cwd=ROOT)
        return r, (log.read_text() if log.exists() else "")


class PolicyFile(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.p = tomllib.loads((ROOT / "tools/native/deny.toml").read_text())

    def test_licenses_permissive_only(self):
        allow = set(self.p["licenses"]["allow"])
        self.assertTrue({"MIT", "Apache-2.0", "BSD-3-Clause", "ISC", "Unicode-3.0"} <= allow)
        for lic in allow:
            self.assertNotRegex(lic, r"GPL|MPL|EUPL|CDDL")

    def test_bans_sources_advisories_deny(self):
        self.assertEqual(self.p["bans"]["multiple-versions"], "deny")
        self.assertEqual(self.p["sources"]["unknown-registry"], "deny")
        self.assertEqual(self.p["sources"]["unknown-git"], "deny")
        self.assertEqual(self.p["advisories"]["yanked"], "deny")
        self.assertEqual(self.p["sources"]["allow-git"], [])
        self.assertEqual(len(self.p["sources"]["allow-registry"]), 1)

    def test_skip_covers_every_current_duplicate(self):
        lock = (ROOT / "tools/native/Cargo.lock").read_text()
        seen = {}
        for n, v in re.findall(r'name = "([^"]+)"\nversion = "([^"]+)"', lock):
            seen.setdefault(n, set()).add(v)
        dups = {n for n, v in seen.items() if len(v) > 1}
        skipped = {s["crate"] for s in self.p["bans"]["skip"]}
        self.assertEqual(dups - skipped, set())
        self.assertEqual(skipped - dups, set(), "stale skip entries")


class GateExecutes(unittest.TestCase):
    def test_runs_cargo_deny_on_native_manifest(self):
        r, args = run_check("exit 0")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("tools/native/Cargo.toml", args)
        self.assertIn("check", args)

    def test_failing_cargo_deny_is_a_violation(self):
        r, _ = run_check('echo "error[rejected]: GPL-3.0 license" >&2; exit 1')
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_absent_tool_degrades_open_with_warning(self):
        r, _ = run_check(None)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("cargo-deny absent", r.stderr)

    def test_absent_tool_fails_when_tools_required(self):
        r, _ = run_check(None, {"MIOS_DRIFT_REQUIRE_TOOLS": "1"})
        self.assertNotEqual(r.returncode, 0)

    def test_registered_in_main(self):
        s = GATE.read_text()
        main = s[s.index("\nmain() {"):]
        self.assertRegex(main, r"\n\s+check_cargo_deny\n")


if __name__ == "__main__":
    unittest.main()
