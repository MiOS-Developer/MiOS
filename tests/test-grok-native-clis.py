"""Pinned Grok/Cursor native payload and truthful catalog coverage."""
import ast
import hashlib
import io
import json
import os
import platform
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
TREE = ast.parse((ROOT / "usr/libexec/mios/mios-mcp-server").read_text())
FUNCTIONS = {f.name: f for f in TREE.body if isinstance(f, ast.FunctionDef)}
exec(compile(ast.Module([FUNCTIONS["_download_agent_asset"], FUNCTIONS["_install_release_cli"]], []), "native-release", "exec"), globals())


class GrokNativeTests(unittest.TestCase):
    def test_catalog(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        rows = {row["name"]: row for row in cfg["agent_cli"]["tools"]}
        for name in ("grok", "cursor-agent"):
            row = rows[name]
            self.assertEqual(row["kind"], "native")
            self.assertTrue(row["mcp"])
            self.assertNotIn("worker", row["launch_template"])
            self.assertEqual(row["required_credentials"], [])
            release = cfg["agent_cli"]["native_assets"][name]
            for arch in ("x86_64", "aarch64"):
                self.assertRegex(release[arch]["sha256"], r"^[0-9a-f]{64}$")
                self.assertTrue(release[arch]["url"].startswith("https://"))
            self.assertEqual(cfg["ide"]["agents"]["recipes"][name]["method"], "image")
            self.assertIn(name, {e["agent"] for e in cfg["ide"]["extensions"]["terminal_only"]})
            self.assertEqual(cfg["mcp"]["tmux"]["workspace"]["head"]["prompt_args"][name], ["{prompt}"])

    def payload(self, base, kind, bad_root=False):
        cache = base / "cache"
        cache.mkdir()
        data = b"vendor payload"
        if kind == "tar.gz":
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode="w:gz") as tar:
                info = tarfile.TarInfo(("unexpected" if bad_root else "dist-package") + "/cli")
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
            data = archive.getvalue()
        digest = hashlib.sha256(data).hexdigest()
        (cache / digest).write_bytes(data)
        return dict(linux_prefix=str(base / "prefix"), native_assets={"cli": {
            "version": "2.0.25", "format": kind, platform.machine(): {
                "url": "https://vendor.invalid/asset", "sha256": digest}}}), cache

    def test_install_binary_and_archive(self):
        for kind in ("binary", "tar.gz"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as temporary:
                cfg, cache = self.payload(Path(temporary), kind)
                with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout="cli 2.0.25\n")) as probe:
                    _install_release_cli(cfg, "cli", cache)
                    _install_release_cli(cfg, "cli", cache)
                    self.assertEqual(probe.call_count, 1)
                native = Path(cfg["linux_prefix"]) / "native"
                self.assertEqual((native / "cli").resolve(), native / "cli-2.0.25" / "cli")
                self.assertEqual((native / "cli").read_bytes(), b"vendor payload")

    def test_wrong_archive_layout_fails_closed(self):
        with tempfile.TemporaryDirectory() as temporary:
            cfg, cache = self.payload(Path(temporary), "tar.gz", bad_root=True)
            with self.assertRaisesRegex(RuntimeError, "archive root"):
                _install_release_cli(cfg, "cli", cache)
            self.assertFalse((Path(cfg["linux_prefix"]) / "native/cli").exists())

    def test_checksum_or_version_mismatch_fails_closed(self):
        for mismatch in ("checksum", "version"):
            with self.subTest(mismatch=mismatch), tempfile.TemporaryDirectory() as temporary:
                cfg, cache = self.payload(Path(temporary), "binary")
                if mismatch == "checksum":
                    next(cache.iterdir()).write_bytes(b"tampered")
                with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout="cli 1.0.0\n")):
                    with self.assertRaises((RuntimeError, ValueError)):
                        _install_release_cli(cfg, "cli", cache)
                self.assertFalse((Path(cfg["linux_prefix"]) / "native/cli").exists())


if __name__ == "__main__":
    unittest.main()
