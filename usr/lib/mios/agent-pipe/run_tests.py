# AI-hint: Unit and regression test suite for run_tests functionality.

import argparse
import os
from pathlib import Path
import subprocess
import sys


TEST_ROOT = Path(__file__).resolve().parent


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run selected Agent Pipe test files."
    )
    parser.add_argument(
        "test_files",
        nargs="*",
        help="test files under this runner's directory (default: all test_mios_*.py)",
    )
    args = parser.parse_args()

    env = {key: value for key, value in os.environ.items() if not key.startswith("MIOS_")}
    test_files = (
        [(TEST_ROOT / name).resolve() for name in args.test_files]
        if args.test_files else sorted(TEST_ROOT.glob("test_mios_*.py"))
    )
    for test_file in test_files:
        if test_file.parent != TEST_ROOT or not test_file.match("test_mios_*.py") or not test_file.is_file():
            parser.error(f"expected an Agent Pipe test file in {TEST_ROOT}: {test_file}")

    fails = []
    for test_file in test_files:
        print("Running", test_file.name)
        res = subprocess.run(
            [sys.executable, str(test_file)],
            cwd=TEST_ROOT,
            env=env,
            capture_output=True,
            text=True,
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


if __name__ == "__main__":
    sys.exit(main())
