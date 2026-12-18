#!/usr/bin/env python3
"""task_2163: fast cargo-audit RustSec gate, driven by [ci.rust_audit]."""
import os, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "mios-rust-audit.sh"


def run(env_extra, *args, toml=None):
    env = dict(os.environ, **env_extra)
    if toml:
        env["MIOS_RUST_AUDIT_TOML"] = str(toml)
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

    def _stub(self, tmp, exit_code):
        stub = Path(tmp) / "cargo"
        stub.write_text(
            '#!/bin/sh\necho "$@" >> "$STUBLOG"\n'
            'if [ "$2" = "--version" ]; then echo "cargo-audit-audit 0.22.0"; exit 0; fi\n'
            f'[ "$1" = audit ] && exit {exit_code}\nexit 0\n')
        stub.chmod(0o755)
        return stub

    def test_advisory_fails_gate_and_clean_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "log"
            env = {"STUBLOG": str(log)}
            bad = run({**env, "MIOS_CARGO": str(self._stub(tmp, 1))})
            self.assertNotEqual(bad.returncode, 0)
            self.assertEqual(log.read_text().count("audit --deny warnings"), len(self.cfg()["lockfiles"]))
            self._stub(tmp, 0)
            self.assertEqual(run({**env, "MIOS_CARGO": str(Path(tmp) / "cargo")}).returncode, 0)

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
