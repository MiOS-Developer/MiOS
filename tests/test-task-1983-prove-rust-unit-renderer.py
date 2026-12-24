#!/usr/bin/env python3
# AI-hint: task 1983 gate: the Python unit oracle renders the contract and the Rust proptest differential suite is wired to it.
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ORACLE = ROOT / "tools" / "mios-unit-oracle.py"
CRATE = ROOT / "tools" / "native" / "mios-unit-gen"
UNIT_GEN_BIN = next(
    (
        str(p)
        for p in (
            ROOT / "tools" / "native" / "target" / "release" / "mios-unit-gen",
            Path("/usr/libexec/mios/mios-unit-gen"),
            Path("/usr/bin/mios-unit-gen"),
        )
        if os.access(p, os.X_OK)
    ),
    None,
)


def assert_lf_only(raw: bytes, label: str) -> None:
    """Assert raw rendered bytes use LF only without forgiving CRLF via normalization."""
    if not isinstance(raw, (bytes, bytearray)):
        raise AssertionError(f"{label}: expected raw bytes, got {type(raw).__name__}")
    if b"\r" in raw:
        raise AssertionError(f"{label}: emitted carriage return (\\r) byte(s)")
    if b"\n" not in raw or not raw.endswith(b"\n"):
        raise AssertionError(f"{label}: expected LF-terminated output")


def render(doc):
    return subprocess.run([sys.executable, "-I", str(ORACLE)], input=doc.encode(),
                          capture_output=True, check=True).stdout.decode()


DOC = '''
[units."a.service"]
comment = "# hi"
[units."a.service".Install]
WantedBy = "multi-user.target"
[units."a.service".Service]
ExecStart = "/bin/true"
Environment = ["A=1", "B=", 7]
"Environment#2" = "C=3"
comment_1 = "# note"
Remain = true
Count = 3
Skip = 1.5
[units."empty.timer"]
'''


class OracleContract(unittest.TestCase):
    def test_renders_contract(self):
        out = json.loads(render(DOC))
        self.assertEqual(list(out), ["a.service"])
        self.assertEqual(out["a.service"],
            "# hi\n\n[Service]\nExecStart=/bin/true\nEnvironment=A=1\nEnvironment=B=\n"
            "Environment=C=3\n# note\nRemain=yes\nCount=3\n\n[Install]\nWantedBy=multi-user.target\n")

    def test_negative_malformed_toml_fails(self):
        with self.assertRaises(subprocess.CalledProcessError):
            render("[units\n")

    def test_negative_no_units_is_empty(self):
        self.assertEqual(json.loads(render('[other]\nx = 1\n')), {})


class DifferentialWiring(unittest.TestCase):
    def test_proptest_dev_dependency(self):
        self.assertRegex((CRATE / "Cargo.toml").read_text(), r'(?m)^proptest\s*=')

    def test_suite_diffs_rust_against_oracle(self):
        src = (CRATE / "tests" / "differential.rs").read_text()
        for needle in ("proptest!", "render_units(", "mios-unit-oracle.py", "prop_assert_eq!"):
            self.assertIn(needle, src)

    def test_negative_wiring_requires_both_sides(self):
        src = (CRATE / "tests" / "differential.rs").read_text()
        self.assertNotIn("render_units(&doc).unwrap_or_default", src)
        self.assertTrue(ORACLE.is_file())


CRLF_FIXTURE_TOML = (
    '[units."line-ending.service"]\n'
    'comment = """# line 1\n# line 2"""\n'
    '[units."line-ending.service".Unit]\n'
    'Description = "System LF fixture"\n'
    '[units."line-ending.service".Service]\n'
    'ExecStart = "/usr/bin/true"\n\n'
    '[user_units."user-line-ending.service".Unit]\n'
    'Description = "User LF fixture"\n'
    '[user_units."user-line-ending.service".Service]\n'
    'ExecStart = "/usr/bin/true"\n'
)


class RenderLfDiscipline(unittest.TestCase):
    """Task 2428: --render output emits LF-only bytes and catches planted CR regressions."""

    def _run_render_bytes(self, root: Path, unit: str, user: bool = False) -> bytes:
        assert UNIT_GEN_BIN is not None
        cmd = [UNIT_GEN_BIN, "--root", str(root), "--render", unit]
        if user:
            cmd.append("--user")
        proc = subprocess.run(cmd, env={"PATH": "/usr/bin:/bin"}, capture_output=True)
        self.assertEqual(
            proc.returncode,
            0,
            f"{cmd} failed: {proc.stderr.decode('utf-8', errors='replace')}",
        )
        return proc.stdout

    @unittest.skipUnless(UNIT_GEN_BIN, "mios-unit-gen binary not installed on this host")
    def test_render_cli_emits_lf_only_from_crlf_fixture_and_shipped_units(self):
        with tempfile.TemporaryDirectory(prefix="mios-render-lf-") as td:
            root = Path(td)
            ssot_path = root / "usr" / "share" / "mios" / "mios.toml"
            ssot_path.parent.mkdir(parents=True, exist_ok=True)
            ssot_path.write_bytes(CRLF_FIXTURE_TOML.replace("\n", "\r\n").encode("utf-8"))

            sys_bytes = self._run_render_bytes(root, "line-ending.service")
            assert_lf_only(sys_bytes, "crlf-fixture system --render")
            self.assertIn(b"# line 1\n# line 2\n", sys_bytes)

            usr_bytes = self._run_render_bytes(root, "user-line-ending.service", user=True)
            assert_lf_only(usr_bytes, "crlf-fixture user --render")
            self.assertIn(b"ExecStart=/usr/bin/true\n", usr_bytes)

        shipped_sys = self._run_render_bytes(ROOT, "mios-podman-gc.timer")
        assert_lf_only(shipped_sys, "shipped system --render mios-podman-gc.timer")

        shipped_usr = self._run_render_bytes(ROOT, "mios-appmenu.service", user=True)
        assert_lf_only(shipped_usr, "shipped user --render mios-appmenu.service")

    def test_python_oracle_emits_lf_only_from_crlf_toml(self):
        crlf_doc = DOC.replace("\n", "\r\n").encode("utf-8")
        proc = subprocess.run(
            [sys.executable, "-I", str(ORACLE)],
            input=crlf_doc,
            capture_output=True,
            check=True,
        )
        self.assertNotIn(b"\r", proc.stdout, "oracle stdout emitted raw CR bytes")
        out = json.loads(proc.stdout.decode("utf-8"))
        self.assertTrue(out, "oracle returned no units")
        for name, body in out.items():
            assert_lf_only(body.encode("utf-8"), f"oracle unit {name}")

    def test_rust_projection_suite_enforces_render_lf_without_normalize(self):
        src = (CRATE / "tests" / "projection.rs").read_text(encoding="utf-8")
        marker = "fn render_cli_emits_lf_only_from_crlf_ssot_fixture()"
        self.assertIn(marker, src)
        body = src[src.index(marker):]
        self.assertIn("!rendered.stdout.contains(&b'\\r')", body)
        self.assertNotIn("normalize(", body)

    def test_negative_planted_cr_fails_lf_discipline(self):
        if UNIT_GEN_BIN:
            clean = self._run_render_bytes(ROOT, "mios-podman-gc.timer")
        else:
            clean = json.loads(render(DOC))["a.service"].encode("utf-8")
        assert_lf_only(clean, "clean baseline")
        planted = clean.replace(b"\n", b"\r\n", 1)
        self.assertNotEqual(planted, clean)
        with self.assertRaisesRegex(AssertionError, r"carriage return"):
            assert_lf_only(planted, "planted CRLF regression")


if __name__ == "__main__":
    unittest.main()
