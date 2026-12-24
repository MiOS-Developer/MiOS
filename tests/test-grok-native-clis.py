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
exec(compile(ast.Module([FUNCTIONS["_download_agent_asset"], FUNCTIONS["_install_release_cli"], FUNCTIONS["_prepare_grok_runtime"], FUNCTIONS["_normalize_grok_unpack_receipt"], FUNCTIONS["_grok_baked_runtime"], FUNCTIONS["_runtime_dir_is_executable"], FUNCTIONS["_writable_grok_runtime_dir"], FUNCTIONS["_make_staged_runtime_usable"], FUNCTIONS["_stage_writable_grok_runtime"]], []), "native-release", "exec"), globals())


class GrokNativeTests(unittest.TestCase):
    def test_reconcile_native_releases_on_reused_core(self):
        namespace = dict(os=os)
        exec(compile(ast.Module([FUNCTIONS["_ensure_native_agent_releases"]], []), "reconcile", "exec"), namespace)
        config = {"tools": [{"name": "codex", "kind": "npm"},
                            {"name": "zcode", "kind": "native"},
                            {"name": "vibe", "kind": "python"},
                            {"name": "grok", "kind": "native"},
                            {"name": "cursor-agent", "kind": "native"}],
                  "native_assets": {"grok": {}, "cursor-agent": {}}}
        from unittest.mock import Mock
        install, wrappers = Mock(), Mock()
        namespace.update(_install_release_cli=install, _project_agent_wrappers=wrappers)
        with patch.object(os, "geteuid", return_value=0):
            namespace["_ensure_native_agent_releases"](config)
        self.assertEqual([call.args[1] for call in install.call_args_list], ["grok", "cursor-agent"])
        self.assertEqual([row["name"] for row in wrappers.call_args.args[0]["tools"]], ["grok", "cursor-agent"])
        shell = (ROOT / "usr/libexec/mios/mios-dev-agents").read_text()
        self.assertIn("--agent-cli --install\nelse", shell)
        self.assertIn("--agent-cli --ensure-native-releases", shell)

    def test_catalog(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        rows = {row["name"]: row for row in cfg["agent_cli"]["tools"]}
        self.assertEqual(rows["grok"]["env"]["GROK_DISABLE_AUTOUPDATER"], "1")
        self.assertEqual(rows["grok"]["env"]["GROK_AGENT_HOST_RUNTIME_DIR"], cfg["agent_cli"]["linux_prefix"] + "/native/grok-" + cfg["agent_cli"]["native_assets"]["grok"]["version"] + "/runtime")
        self.assertIn("_stage_writable_grok_runtime", (ROOT / "usr/libexec/mios/mios-mcp-server").read_text())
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

    def test_grok_runtime_extracts_only_protected_vendor_tree(self):
        for escapes in (False, True):
            with self.subTest(escapes=escapes), tempfile.TemporaryDirectory() as temporary:
                stage = Path(temporary)
                content = stage / "payload"
                content.mkdir()
                def vendor_start(args, *, env, **kwargs):
                    self.assertEqual(set(env), {"HOME", "GROK_HOME", "PATH", "GROK_DISABLE_AUTOUPDATER", "GROK_AGENT_HOST_RUNTIME_DIR"})
                    self.assertEqual(env["GROK_DISABLE_AUTOUPDATER"], "1")
                    root = Path(env["GROK_AGENT_HOST_RUNTIME_DIR"]) / ("a" * 64)
                    (root / "node/bin").mkdir(parents=True)
                    node = root / "node/bin/node"
                    node.write_bytes(b"vendor node")
                    node.chmod(0o755)
                    for index in range(100):
                        (root / f"entry-{index}").write_text("vendor content")
                    receipt = []
                    checksums = []
                    for path in sorted(p for p in root.rglob("*") if p.is_file()):
                        name = str(path.relative_to(root))
                        os.utime(path, ns=(1_700_000_000_123_456_789, 1_700_000_000_123_456_789))
                        receipt.append(f"{path.stat().st_size} {path.stat().st_mtime_ns} {name}")
                        checksums.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  ./{name}")
                    (root / ".unpacked").write_text("\n".join(receipt) + "\n")
                    (root / "SHA256SUMS").write_text("\n".join(checksums) + "\n")
                    (root.parent / (".lock-" + root.name)).touch()
                    (root.parent / (".host-" + root.name + "@disposable")).touch()
                    if escapes:
                        (root / "escape").symlink_to("/etc/passwd")
                    return subprocess.CompletedProcess(args, 1, stdout="", stderr="Error: Not signed in.")
                with patch("subprocess.run", side_effect=vendor_start):
                    if escapes:
                        with self.assertRaisesRegex(RuntimeError, "escapes"):
                            _prepare_grok_runtime(content / "grok", content, stage)
                    else:
                        _prepare_grok_runtime(content / "grok", content, stage)
                        self.assertTrue((content / "official-runtime-manifest.tsv").is_file())
                        self.assertEqual(len(list((content / "runtime").iterdir())), 2)
                        node = content / "runtime" / ("a" * 64) / "node/bin/node"
                        self.assertEqual(node.stat().st_mode & 0o777, 0o555)

    def test_grok_receipt_survives_second_precision_tar_and_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "runtime"
            root.mkdir()
            payload = root / "node"
            payload.write_bytes(b"vendor bytes")
            ns = 1_700_000_000_123_456_789
            os.utime(payload, ns=(ns, ns))
            digest = hashlib.sha256(payload.read_bytes()).hexdigest()
            (root / "SHA256SUMS").write_text(f"{digest}  ./node\n")
            (root / ".unpacked").write_text(f"{payload.stat().st_size} {ns} node\n")
            # Reject tampering before adjusting any timestamps.
            (root / "SHA256SUMS").write_text(f"{'0' * 64}  ./node\n")
            with self.assertRaisesRegex(RuntimeError, "checksum"):
                _normalize_grok_unpack_receipt(root)
            self.assertEqual(payload.stat().st_mtime_ns, ns)
            (root / "SHA256SUMS").write_text(f"{digest}  ./node\n")
            _normalize_grok_unpack_receipt(root)
            normalized = 1_700_000_000_000_000_000
            self.assertEqual(payload.stat().st_mtime_ns, normalized)
            self.assertIn(f" {normalized} node", (root / ".unpacked").read_text())
            archive = Path(tmp) / "root.tar"
            with tarfile.open(archive, "w", format=tarfile.GNU_FORMAT) as tar:
                tar.add(root, arcname="runtime")
            reimport = Path(tmp) / "reimport"
            reimport.mkdir()
            with tarfile.open(archive) as tar:
                tar.extractall(reimport, filter="data")
            self.assertEqual((reimport / "runtime/node").stat().st_mtime_ns, normalized)
            self.assertEqual((reimport / "runtime/node").read_bytes(), b"vendor bytes")

    def test_grok_receipt_rejects_traversal_and_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "runtime"
            root.mkdir()
            outside = Path(tmp) / "outside"
            outside.write_text("untouched")
            (root / "link").symlink_to(outside)
            ns = outside.stat().st_mtime_ns
            digest = hashlib.sha256(outside.read_bytes()).hexdigest()
            for name in ("../outside", "link"):
                (root / "SHA256SUMS").write_text(f"{digest}  ./{name}\n")
                (root / ".unpacked").write_text(f"{outside.stat().st_size} {ns} {name}\n")
                with self.assertRaisesRegex(RuntimeError, "path"):
                    _normalize_grok_unpack_receipt(root)
                self.assertEqual(outside.stat().st_mtime_ns, ns)

    def test_grok_runtime_requires_unauthenticated_gate(self):
        with tempfile.TemporaryDirectory() as temporary:
            stage = Path(temporary)
            content = stage / "payload"
            content.mkdir()
            with patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout="", stderr="")):
                with self.assertRaisesRegex(RuntimeError, "unauthenticated gate"):
                    _prepare_grok_runtime(content / "grok", content, stage)

    def test_launch_stages_a_writable_runtime_copy(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            baked = base / "prefix/native/grok-2.0.25/runtime"
            digest = baked / ("a" * 64)
            digest.mkdir(parents=True)
            node = digest / "node"
            node.write_bytes(b"vendor")
            node.chmod(0o555)
            baked.chmod(0o555)
            cache = base / "cache"
            cache.mkdir()
            share = base / "home/.local/share/mios"
            share.mkdir(parents=True)
            cfg = {"linux_prefix": str(base / "prefix"),
                   "native_assets": {"grok": {"version": "2.0.25"}},
                   "ide_agents_prefix": str(share)}
            row = {"env": {"GROK_AGENT_HOST_RUNTIME_DIR": str(baked)}}
            env = {"XDG_CACHE_HOME": str(cache), "HOME": str(base / "home")}
            with patch.dict(os.environ, env, clear=False):
                os.environ.pop("XDG_RUNTIME_DIR", None)
                os.environ.pop("GROK_AGENT_HOST_RUNTIME_DIR", None)
                dest = _stage_writable_grok_runtime(cfg, row)
                self.assertTrue(dest.is_dir())
                self.assertTrue(os.access(dest, os.W_OK))
                staged = dest / ("a" * 64) / "node"
                self.assertEqual(staged.read_bytes(), b"vendor")
                self.assertTrue(os.access(staged, os.X_OK))
                self.assertTrue(os.access(staged, os.W_OK))
                self.assertEqual(os.environ["GROK_AGENT_HOST_RUNTIME_DIR"], str(dest))
                self.assertNotEqual(dest.resolve(), baked.resolve())
                self.assertFalse(str(dest.resolve()).startswith(str((base / "prefix").resolve())))
                self.assertTrue(str(dest.resolve()).startswith(str(share.resolve()))
                                or str(dest.resolve()).startswith(str(cache.resolve())))
            baked.chmod(0o755)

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
