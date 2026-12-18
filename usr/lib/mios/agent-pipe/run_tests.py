# AI-hint: Name-stable Agent Pipe test runner shim: pytest + coverage XML + coverage-floor gate; legacy assert-script loop when pytest is absent.
# AI-doc: usr/share/doc/mios/manual/ch83-task-failover-resilience.md

import argparse
import importlib.util
import os
from pathlib import Path
import subprocess
import sys


TEST_ROOT = Path(__file__).resolve().parent
COVERAGE_PACKAGE = "mios_pipe"
COVERAGE_XML = "coverage.xml"


def has_module(name: str) -> bool:
    return importlib.util.find_spec(name) is not None


def scrubbed_env(environ=None) -> dict:
    """The environment with every MIOS_* variable removed (hermetic tests)."""
    source = os.environ if environ is None else environ
    return {key: value for key, value in source.items() if not key.startswith("MIOS_")}


def build_pytest_command(test_files, floor=None, xml_path=COVERAGE_XML):
    """pytest argv: -q, coverage XML for mios_pipe when pytest-cov exists, -n auto when xdist exists."""
    cmd = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider"]
    if has_module("pytest_cov"):
        cmd += [f"--cov={COVERAGE_PACKAGE}", f"--cov-report=xml:{xml_path}"]
        if floor is not None:
            cmd.append(f"--cov-fail-under={floor}")
    if has_module("xdist"):
        cmd += ["-n", "auto"]
    cmd += [str(t) for t in test_files] if test_files else [str(TEST_ROOT)]
    return cmd


def is_pytest_native(test_file: Path) -> bool:
    """True for files written for pytest/unittest; bespoke check() assert-scripts stay on the loop."""
    text = test_file.read_text(encoding="utf-8", errors="replace")
    return "import pytest" in text or "import unittest" in text or "from unittest" in text


def run_legacy(test_files, env) -> int:
    """Strangler fallback: run each assert-script as its own process."""
    fails = []
    for test_file in test_files:
        print("Running", test_file.name)
        res = subprocess.run(
            [sys.executable, str(test_file)],
            cwd=TEST_ROOT, env=env, capture_output=True, text=True,
        )
        if res.returncode != 0:
            print("FAILED:", test_file.name)
            print(res.stderr)
            fails.append(test_file.name)
    if fails:
        print("Failures:", fails)
        return 1
    print("All passed")
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description="Run selected Agent Pipe test files (pytest, legacy loop if pytest is absent)."
    )
    parser.add_argument(
        "test_files",
        nargs="*",
        help="test files under this runner's directory (default: all test_mios_*.py)",
    )
    parser.add_argument(
        "--cov-fail-under", type=float, default=None, metavar="PCT",
        help="fail when mios_pipe coverage is below PCT (degrades open without pytest-cov)",
    )
    args = parser.parse_args(argv)

    test_files = (
        [(TEST_ROOT / name).resolve() for name in args.test_files]
        if args.test_files else sorted(TEST_ROOT.glob("test_mios_*.py"))
    )
    for test_file in test_files:
        if test_file.parent != TEST_ROOT or not test_file.match("test_mios_*.py") or not test_file.is_file():
            parser.error(f"expected an Agent Pipe test file in {TEST_ROOT}: {test_file}")

    env = scrubbed_env()
    if args.cov_fail_under is not None and not (has_module("pytest") and has_module("pytest_cov")):
        print("WARNING: pytest/pytest-cov missing, coverage floor not enforced", file=sys.stderr)
        return 0
    if not has_module("pytest"):
        return run_legacy(test_files, env)
    native = [t for t in test_files if is_pytest_native(t)]
    scripts = [t for t in test_files if t not in native]
    rc = run_legacy(scripts, env) if scripts else 0
    if not native:
        return rc
    test_files = native
    # No conftest.py yet: put the runner dir (mios_*.py, mios_pipe) on sys.path like the script loop did.
    env["PYTHONPATH"] = os.pathsep.join(p for p in (str(TEST_ROOT), env.get("PYTHONPATH", "")) if p)
    cmd = build_pytest_command(test_files, args.cov_fail_under)
    return subprocess.run(cmd, cwd=TEST_ROOT, env=env).returncode or rc


if __name__ == "__main__":
    sys.exit(main())
