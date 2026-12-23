"""Ensure the image installs every Python CLI before projecting its wrapper."""
import ast
import hashlib
import tempfile
from pathlib import Path
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
tree = ast.parse((ROOT / "usr/libexec/mios/mios-mcp-server").read_text())
functions = {f.name:f for f in tree.body if isinstance(f, ast.FunctionDef)}
namespace = {}
exec(compile(ast.Module([functions["_python_agent_packages"]], []), "agent-clis", "exec"), namespace)
packages = namespace["_python_agent_packages"]
namespace.update(hashlib=hashlib)
exec(compile(ast.Module([functions["_verify_native_font_archive"]], []), "font-asset", "exec"), namespace)
verify_font = namespace["_verify_native_font_archive"]




class PayloadTests(unittest.TestCase):
    def test_registry(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["agent_cli"]
        self.assertTrue({cfg["aider_package"], cfg["vibe_package"]}.issubset(packages(cfg)))
        body = ast.unparse(functions["_install_agent_clis"])
        self.assertLess(body.index("_python_agent_packages(cfg)"), body.index("_project_agent_wrappers(cfg)"))

    def test_native_font_integrity_reports_exact_evidence_and_rejects(self):
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary)
            archive = source / "font.zip"
            trusted = b"authentic asset"
            expected = hashlib.sha256(trusted).hexdigest()
            font = dict(native_archive=archive.name, native_sha256=expected)
            archive.write_bytes(trusted)
            self.assertEqual(verify_font(source, font), archive)
            corrupt = b"changed asset"
            archive.write_bytes(corrupt)
            observed = hashlib.sha256(corrupt).hexdigest()
            with self.assertRaises(ValueError) as failure:
                verify_font(source, font)
            self.assertIn("MiOS terminal font asset checksum mismatch", str(failure.exception))
            self.assertIn(str(archive), str(failure.exception))
            self.assertIn(expected, str(failure.exception))
            self.assertIn(observed, str(failure.exception))
            self.assertNotIn(corrupt.decode(), str(failure.exception))
            self.assertEqual(archive.read_bytes(), corrupt)

    def test_native_font_outside_source_rejected_before_read(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent = Path(temporary)
            source = parent / "source"
            source.mkdir()
            outside = parent / "outside.zip"
            # Missing outside file proves the path rejection precedes any read.
            (source / "font.zip").symlink_to(outside)
            with self.assertRaisesRegex(ValueError, "outside source root"):
                verify_font(source, dict(native_archive="font.zip", native_sha256="a" * 64))
            body = ast.unparse(functions["_install_native"])
            self.assertLess(body.index("_verify_native_font_archive"), body.index("binary.parent.mkdir"))

    def test_scope_and_duplicates(self):
        row = dict(name="example", kind="python", package="example")
        self.assertEqual(packages(dict(tools=[row,row,dict(row,kind="cloud",package="other"),
                         dict(row,system_owned=True,package="host")])),["example"])

    def test_invalid(self):
        for value in (None, "", "--help"):
            with self.assertRaises(ValueError):
                packages(dict(tools=[dict(name="missing", kind="python", package=value)]))


if __name__ == "__main__":
    unittest.main()
