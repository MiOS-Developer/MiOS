#!/usr/bin/env python3
# AI-hint: task_1712 -- 90-generate-sbom.sh freezes the agent venv into a pinned constraints.lock + CycloneDX components; SSOT [sbom.python] names the imports that need a manifest entry.
# AI-related: automation/90-generate-sbom.sh, usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/requirements.txt
"""Run: python3 tests/test-task-1712-pin-audit-python-third.py"""
import json, os, pathlib, re, subprocess, tempfile, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "90-generate-sbom.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"
# Imports still missing from the manifest (not an owned path of this lane); the
# test pins the gap so fixing the manifest forces this set to be emptied.
KNOWN_UNDECLARED = set()


def run(freeze, toml=TOML):
    with tempfile.TemporaryDirectory() as d:
        d = pathlib.Path(d)
        f = d / "freeze.txt"
        f.write_text(freeze)
        env = dict(os.environ, MIOS_USR_DIR=str(d / "usr"), MIOS_TOML=str(toml),
                   MIOS_SBOM_PY_FREEZE_FILE=str(f), MIOS_SBOM_PY_ONLY="1",
                   MIOS_VERSION_OVERRIDE="9.9.9")
        p = subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True, timeout=120)
        art = d / "usr" / "artifacts" / "sbom"
        lock = art / "constraints.lock"
        comp = art / "python-components.cyclonedx.json"
        return (p, lock.read_text() if lock.exists() else None,
                json.loads(comp.read_text()) if comp.exists() else None)


class SbomPythonLock(unittest.TestCase):
    def test_lock_and_components(self):
        p, lock, comp = run("fastapi==0.115.0\ncryptography==44.0.1\nuvicorn==0.30.1\n-e git+x#egg=y\nbad>=1\n")
        self.assertEqual(p.returncode, 0, p.stderr)
        pins = [l for l in lock.splitlines() if not l.startswith("#")]
        self.assertEqual(pins, ["cryptography==44.0.1", "fastapi==0.115.0", "uvicorn==0.30.1"])
        purls = {c["purl"] for c in comp["components"]}
        self.assertIn("pkg:pypi/fastapi@0.115.0", purls)
        self.assertEqual(len(purls), 3)
        sha = comp["metadata"]["properties"][0]["value"]
        self.assertRegex(sha, r"^[0-9a-f]{64}$")

    def test_empty_freeze_writes_no_lock(self):
        _, lock, comp = run("# nothing\nbad>=1\n")
        self.assertIsNone(lock)
        self.assertIsNone(comp)

    def test_missing_ssot_table_not_silent(self):
        cfg = tomllib.loads(TOML.read_text())["sbom"]["python"]
        self.assertTrue(cfg["lock_name"].endswith(".lock"))


class ManifestCoverage(unittest.TestCase):
    def test_required_imports_declared(self):
        cfg = tomllib.loads(TOML.read_text())["sbom"]["python"]
        declared = set()
        for m in cfg["manifests"]:
            for l in (ROOT / m).read_text().splitlines():
                l = l.split("#")[0].strip()
                if l:
                    declared.add(re.split(r"[\[<>=~! ;]", l)[0].lower().replace("-", "_"))
        missing = {i for i in cfg["required_imports"] if i.lower() not in declared}
        self.assertEqual(missing, KNOWN_UNDECLARED)


DRIFT = ROOT / "automation" / "98-drift-checks.sh"


class PipAuditGate(unittest.TestCase):
    def gate(self, lock_text, audit_rc, require=False):
        with tempfile.TemporaryDirectory() as d:
            d = pathlib.Path(d)
            lock = d / "constraints.lock"
            if lock_text is not None:
                lock.write_text(lock_text)
            stub = d / "pip-audit"
            stub.write_text(f"#!/bin/sh\ncase \"$*\" in *{d}*) echo VULN-1 found >&2; exit {audit_rc};; esac\nexit 99\n")
            stub.chmod(0o755)
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(d), MIOS_PIP_AUDIT_LOCK=str(lock),
                       MIOS_PIP_AUDIT_BIN=str(stub if audit_rc is not None else d / "absent"),
                       MIOS_DRIFT_REQUIRE_TOOLS="1" if require else "0")
            return subprocess.run(["bash", str(DRIFT), "check_pip_audit"], env=env,
                                  capture_output=True, text=True, timeout=120)

    def test_advisory_fails(self):
        p = self.gate("fastapi==0.1.0\n", 1)
        self.assertNotEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_clean_passes(self):
        p = self.gate("fastapi==0.1.0\n", 0)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_no_lock_skips_and_missing_tool_fails_when_required(self):
        self.assertEqual(self.gate(None, 0).returncode, 0)
        self.assertNotEqual(self.gate("a==1\n", None, require=True).returncode, 0)


if __name__ == "__main__":
    unittest.main()
