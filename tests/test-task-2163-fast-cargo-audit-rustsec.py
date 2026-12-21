#!/usr/bin/env python3
"""task_2163: fast cargo-audit RustSec gate, driven by [ci.rust_audit]."""
import os, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "mios-rust-audit.sh"


def run(env_extra, *args, toml=None, root=None):
    env = dict(os.environ, **env_extra)
    if toml:
        env["MIOS_RUST_AUDIT_TOML"] = str(toml)
    if root:
        env["MIOS_RUST_AUDIT_ROOT"] = str(root)
    return subprocess.run(["bash", str(SCRIPT), *args], env=env, capture_output=True, text=True)


class FastAudit(unittest.TestCase):
    def cfg(self):
        return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["ci"]["rust_audit"]

    def test_ssot_table(self):
        c = self.cfg()
        self.assertRegex(c["tool_version"], r"^\d+\.\d+\.\d+$")
        self.assertEqual(c["args"], ["--deny", "warnings"])
        for lock in c["lockfiles"]:
            self.assertTrue((ROOT / lock).is_file(), lock)

    def test_print_lists_every_lockfile(self):
        r = run({}, "--print")
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        self.assertEqual(len(lines), len(self.cfg()["lockfiles"]))
        for l in lines:
            self.assertIn("audit --deny warnings --file", l)

    def _fixture(self, tmp):
        root = Path(tmp) / "root"
        for lock in ("tools/native/Cargo.lock", "src/mios-rs/Cargo.lock"):
            path = root / lock
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("version = 4\n\n", encoding="utf-8")
        toml = Path(tmp) / "rust-audit.toml"
        toml.write_text(
            '[ci.rust_audit]\ntool_version="0.22.0"\nargs=["--deny","warnings"]\n'
            'lockfiles=["tools/native/Cargo.lock","src/mios-rs/Cargo.lock"]\n',
            encoding="utf-8",
        )
        return root, toml

    def _stub(self, tmp):
        stub = Path(tmp) / "cargo"
        stub.write_text(
            '#!/bin/sh\nprintf "%s\\n" "$*" >> "$STUBLOG"\n'
            'if [ "$1" = audit ] && [ "$2" = --version ]; then echo "cargo-audit-audit 0.22.0"; exit 0; fi\n'
            'if [ "$1" != audit ]; then exit 0; fi\n'
            'if [ "${STUB_AUDIT_MODE:-clean}" = db-fetch-failure ]; then\n'
            '  echo "error: failed to fetch advisory database: network unavailable" >&2\n  exit 1\nfi\n'
            'lock=\nwhile [ "$#" -gt 0 ]; do\n'
            '  if [ "$1" = --file ]; then lock=$2; shift 2; else shift; fi\ndone\n'
            'if grep -q \'name = "vulnerable-fixture"\' "$lock"; then\n'
            '  echo "error: RUSTSEC-2026-0001 vulnerable-fixture is vulnerable" >&2\n  exit 1\nfi\n'
            'exit 0\n',
            encoding="utf-8",
        )
        stub.chmod(0o755)
        return stub

    def test_clean_lockfiles_pass_and_both_are_scanned(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, toml = self._fixture(tmp)
            log = Path(tmp) / "log"
            result = run(
                {"STUBLOG": str(log), "MIOS_CARGO": str(self._stub(tmp))},
                toml=toml,
                root=root,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            calls = log.read_text(encoding="utf-8").splitlines()
            audit_calls = [call for call in calls if call.startswith("audit ") and "--file" in call]
            self.assertEqual(len(audit_calls), 2, calls)
            self.assertTrue(all("--deny warnings --file" in call for call in audit_calls), calls)
            self.assertTrue(any("tools/native/Cargo.lock" in call for call in audit_calls), calls)
            self.assertTrue(any("src/mios-rs/Cargo.lock" in call for call in audit_calls), calls)

    def test_planted_vulnerable_lock_entry_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, toml = self._fixture(tmp)
            lock = root / "tools/native/Cargo.lock"
            lock.write_text(
                lock.read_text(encoding="utf-8")
                + '[[package]]\nname = "vulnerable-fixture"\nversion = "0.1.0"\n',
                encoding="utf-8",
            )
            log = Path(tmp) / "log"
            result = run(
                {"STUBLOG": str(log), "MIOS_CARGO": str(self._stub(tmp))},
                toml=toml,
                root=root,
            )
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("RUSTSEC-2026-0001", result.stderr)
            self.assertEqual(
                len([x for x in log.read_text().splitlines() if x.startswith("audit ") and "--file" in x]),
                2,
            )

    def test_advisory_database_fetch_failure_warns_and_degrades_open(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, toml = self._fixture(tmp)
            log = Path(tmp) / "log"
            result = run(
                {
                    "STUBLOG": str(log),
                    "STUB_AUDIT_MODE": "db-fetch-failure",
                    "MIOS_CARGO": str(self._stub(tmp)),
                },
                toml=toml,
                root=root,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(result.stderr.count("WARNING: advisory database fetch failed"), 2)
            self.assertEqual(
                len([x for x in log.read_text().splitlines() if x.startswith("audit ") and "--file" in x]),
                2,
            )

    def test_missing_lockfile_is_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp) / "m.toml"
            t.write_text('[ci.rust_audit]\ntool_version="0.22.0"\nargs=["--deny","warnings"]\n'
                         'lockfiles=["no/such/Cargo.lock"]\n')
            r = run({}, "--print", toml=t)
            self.assertEqual(r.returncode, 2)
            self.assertIn("missing", r.stderr)


if __name__ == "__main__":
    unittest.main()
