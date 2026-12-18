#!/usr/bin/env python3
# AI-hint: Golden-master trycmd fixtures for mios-hardcode-lint: replays every case against the frozen reference and, when present, the native binary.
# AI-related: tools/native/mios-hardcode-lint/tests/cli/README.md, tests/test_hardcode_lint_parity.py, tools/native/mios-hardcode-lint/src/main.rs
"""Verify (default) or re-capture (`--capture`) the mios-hardcode-lint trycmd corpus.

Each case is `<case>.toml` (trycmd cmd format: args, status.code, stdout, stderr,
optional env) beside `<case>.in/`, the scan root. Input files carry a `.fixture`
suffix so the repository's own lint never scans them; they are copied to a
scratch directory with the suffix stripped before every run. Expected output was
produced by the frozen Python reference (the oracle embedded in
tests/test_hardcode_lint_parity.py), never by the native binary.
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CLI = ROOT / "tools" / "native" / "mios-hardcode-lint" / "tests" / "cli"
PARITY = ROOT / "tests" / "test_hardcode_lint_parity.py"
REQUIRED = {
    "pass": "PASS: ",
    "date-in-comment-py": "DATE-IN-COMMENT",
    "date-in-comment-sh": "DATE-IN-COMMENT",
    "date-in-string-py": "DATE-IN-STRING",
    "header-bom-ps1": "HEADER: UTF-8 BOM",
    "header-shebang-sh": "HEADER: shebang",
    "port-py": "HARDCODED-PORT/IP",
    "port-ip-generic": "HARDCODED-PORT/IP",
    "chpasswd-ventoy": "PLAINTEXT-CHPASSWD",
    "soft": "advisory, exit 0",
}
# case name -> (args, extra env, scan root exists)
SPECIAL = {"missing-root": ["./no-such-root"], "empty-root": ["./empty"]}


def _parity():
    spec = importlib.util.spec_from_file_location("hcl_parity", PARITY)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def materialize(case: str, dest: Path) -> Path:
    src = CLI / f"{case}.in"
    for f in src.rglob("*.fixture"):
        out = dest / f.relative_to(src).with_suffix("")
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(f, out)
    (dest / "empty").mkdir(exist_ok=True)
    return dest


def load(case: str) -> dict:
    return tomllib.loads((CLI / f"{case}.toml").read_text(encoding="utf-8"))


def cases() -> list[str]:
    return sorted(p.stem for p in CLI.glob("*.toml"))


def run(case: str, spec: dict, runner) -> tuple[int, str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_HARDCODE_LINT")}
    env.update(spec.get("env", {}).get("add", {}))
    with tempfile.TemporaryDirectory(prefix="mios-hcl-") as tmp:
        cwd = materialize(case, Path(tmp))
        r = runner(spec["args"], cwd, env)
    return r.returncode, r.stdout, r.stderr


def oracle_runner(args, cwd, env):
    cmd = _parity().oracle_command(list(args))
    return subprocess.run(cmd, capture_output=True, text=True, cwd=cwd, env=env)


def native_bin() -> str | None:
    p = os.environ.get("MIOS_HARDCODE_LINT_BIN", "")
    return p if p and os.access(p, os.X_OK) else None


def native_runner(args, cwd, env):
    return subprocess.run([native_bin(), *args], capture_output=True, text=True, cwd=cwd, env=env)


def q(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def capture() -> None:
    for case in sorted(p.name[:-3] for p in CLI.glob("*.in")):
        args = SPECIAL.get(case, ["."])
        spec = {"args": args}
        if case == "soft":
            spec["env"] = {"add": {"MIOS_HARDCODE_LINT_SOFT": "1"}}
        code, out, err = run(case, spec, oracle_runner)
        body = ["# Captured from the frozen Python reference; see README.md.",
                'bin.name = "mios-hardcode-lint"',
                "args = [" + ", ".join(q(a) for a in args) + "]",
                f"status.code = {code}",
                f"stdout = {q(out)}",
                f"stderr = {q(err)}"]
        if "env" in spec:
            body += ["", "[env.add]", 'MIOS_HARDCODE_LINT_SOFT = "1"']
        (CLI / f"{case}.toml").write_text("\n".join(body) + "\n", encoding="utf-8")


class GoldenMaster(unittest.TestCase):
    def test_corpus_covers_every_class(self):
        have = set(cases())
        self.assertTrue(CLI.is_dir(), f"missing {CLI}")
        self.assertTrue((CLI / "README.md").is_file())
        for name, needle in REQUIRED.items():
            self.assertIn(name, have)
            spec = load(name)
            self.assertIn(needle, spec["stdout"] + spec["stderr"], name)
        self.assertEqual(load("pass")["status"]["code"], 0)
        self.assertEqual(load("soft")["status"]["code"], 0)
        self.assertEqual(load("date-in-comment-py")["status"]["code"], 1)
        self.assertEqual(load("soft")["env"]["add"]["MIOS_HARDCODE_LINT_SOFT"], "1")

    def test_oracle_reproduces_every_fixture(self):
        names = cases()
        self.assertGreaterEqual(len(names), len(REQUIRED))
        for case in names:
            spec = load(case)
            with self.subTest(case=case):
                code, out, err = run(case, spec, oracle_runner)
                self.assertEqual((code, out, err),
                                 (spec["status"]["code"], spec["stdout"], spec["stderr"]))

    def test_inputs_are_inert_to_the_repo_lint(self):
        for f in CLI.rglob("*"):
            if f.is_file() and f.suffix not in (".toml", ".md", ".fixture"):
                self.fail(f"scannable file in corpus: {f}")

    @unittest.skipUnless(native_bin(), "set MIOS_HARDCODE_LINT_BIN to also replay the native binary")
    def test_native_binary_matches(self):
        for case in cases():
            spec = load(case)
            with self.subTest(case=case):
                code, out, err = run(case, spec, native_runner)
                self.assertEqual((code, out, err),
                                 (spec["status"]["code"], spec["stdout"], spec["stderr"]))

    def test_negative_a_changed_expectation_is_detected(self):
        spec = load("date-in-comment-py")
        code, out, err = run("date-in-comment-py", spec, oracle_runner)
        self.assertNotEqual(err.replace("DATE-IN-COMMENT", "DATE-IN-STRING"), err)
        self.assertNotEqual((code, out, err.replace("FAIL: 1", "FAIL: 2")), (code, out, err))
        clean = load("pass")
        c, o, e = run("date-in-comment-py", clean, oracle_runner)
        self.assertNotEqual((c, o, e), (clean["status"]["code"], clean["stdout"], clean["stderr"]))

    def test_negative_soft_env_changes_exit_code(self):
        spec = load("soft")
        hard = {"args": spec["args"]}
        self.assertEqual(run("soft", hard, oracle_runner)[0], 1)
        self.assertEqual(run("soft", spec, oracle_runner)[0], 0)


if __name__ == "__main__":
    if "--capture" in sys.argv:
        capture()
        sys.argv.remove("--capture")
        sys.exit(0)
    unittest.main()
