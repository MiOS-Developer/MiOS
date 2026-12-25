#!/usr/bin/env python3
# AI-hint: Disposable two-sided unit tests for usr/libexec/mios/mios-sync-to-root (task_3690 / task_01M4V2NZTT5EHR2YND6YMPFVN6): proves root projection sync copies only owned tracked paths, excludes untracked host/installed artifacts under vendor-whitelisted paths from both DEST and generated AI source metadata, and fails closed on non-MiOS roots or corrupt indexes.
# AI-related: usr/libexec/mios/mios-sync-to-root, usr/libexec/mios/mios-ai-metadata.py, tests/test-task-1700-port-root-git-tree.py
"""Two-sided regression tests for mios-sync-to-root tracked-only projection scope."""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent.parent
SYNC_BIN = HERE / "mios-sync-to-root"
METADATA_BIN = os.environ.get("MIOS_GEN_BIN") or next(
    (str(p) for p in (ROOT / "tools/native/target/release/mios-gen", Path("/usr/bin/mios-gen")) if os.access(p, os.X_OK)),
    shutil.which("mios-gen"))


def _git(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(repo),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "MiOS Test",
        "GIT_AUTHOR_EMAIL": "test@mios.local",
        "GIT_COMMITTER_NAME": "MiOS Test",
        "GIT_COMMITTER_EMAIL": "test@mios.local",
    }
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )


def _write(base: Path, rel: str, body: str) -> Path:
    target = base / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(body, encoding="utf-8", newline="\n")
    return target


def _make_disposable_pair(td: Path) -> tuple[Path, Path]:
    src = td / "src"
    dest = td / "dest"
    src.mkdir()
    dest.mkdir()
    _git(src, "init", "-q")

    # Vendor-whitelisted .gitignore mimicking MiOS root overlay: ignores root
    # clutter while explicitly whitelisting usr/ and etc/.
    _write(src, ".gitignore", "/*\n!/.gitignore\n!/usr/\n!/usr/**\n!/etc/\n!/etc/**\n")
    _write(
        src,
        "usr/share/mios/tracked.sh",
        "#!/usr/bin/env bash\n# AI-hint: Tracked fixture script.\necho tracked\n",
    )
    _write(src, "etc/mios/tracked.conf", "tracked=1\n")
    _write(src, "etc/usbguard/rules.conf", "allow with-interface equals { 08:*:* }\n")
    _git(
        src,
        "add",
        ".gitignore",
        "usr/share/mios/tracked.sh",
        "etc/mios/tracked.conf",
        "etc/usbguard/rules.conf",
    )
    _git(src, "commit", "-q", "-m", "seed tracked fixture")

    _write(dest, "usr/lib/os-release", 'NAME="MiOS"\nVARIANT_ID=mios\n')
    return src, dest


def _run_sync(src: Path, dest: Path, mode: str = "apply") -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(src.parent),
        "MIOS_FRONTIER_WORKSPACE": str(src),
        "MIOS_SYNC_ROOT_DEST": str(dest),
        "MIOS_SYNC_ROOT_PRUNE": "0",
    }
    return subprocess.run(
        ["bash", str(SYNC_BIN), mode],
        env=env,
        capture_output=True,
        text=True,
    )


class TestMiosSyncToRootScope(unittest.TestCase):
    def test_positive_syncs_tracked_files_and_respects_dry_run_and_private_mode(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-sync-pos-") as td:
            src, dest = _make_disposable_pair(Path(td))

            preview = _run_sync(src, dest, mode="dry-run")
            self.assertEqual(preview.returncode, 0, preview.stdout + preview.stderr)
            self.assertFalse((dest / "usr/share/mios/tracked.sh").exists())

            applied = _run_sync(src, dest, mode="apply")
            self.assertEqual(applied.returncode, 0, applied.stdout + applied.stderr)
            self.assertEqual(
                (dest / "usr/share/mios/tracked.sh").read_text(encoding="utf-8"),
                (src / "usr/share/mios/tracked.sh").read_text(encoding="utf-8"),
            )
            self.assertEqual(
                (dest / "etc/mios/tracked.conf").read_text(encoding="utf-8"),
                "tracked=1\n",
            )
            usbguard = dest / "etc/usbguard/rules.conf"
            self.assertTrue(usbguard.is_file())
            self.assertEqual(stat.S_IMODE(usbguard.stat().st_mode), 0o600)

    def test_negative_planted_untracked_host_artifacts_excluded_from_sync_index_and_metadata(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-sync-neg-") as td:
            td_path = Path(td)
            src, dest = _make_disposable_pair(td_path)

            planted = [
                "usr/bin/host-installed-untracked",
                "usr/share/mios/host-untracked-artifact.py",
                "etc/mios/host-local-untracked.conf",
                "usr/lib/systemd/system/host-untracked.service",
            ]
            _write(src, planted[0], "#!/bin/sh\necho host-binary\n")
            _write(
                src,
                planted[1],
                "#!/usr/bin/env python3\n# AI-hint: Untracked host artifact must not enter metadata.\n",
            )
            _write(src, planted[2], "host_only=true\n")
            _write(
                src,
                planted[3],
                "[Service]\nExecStart=/usr/bin/true ${MIOS_PORTS_AGENT_PIPE}\n",
            )

            # Prove the planted files truly sit under vendor-whitelisted paths:
            # the legacy `-c -o --exclude-standard` listing WOULD have swept all 4 in.
            legacy = set(
                _git(src, "ls-files", "-c", "-o", "--exclude-standard").stdout.splitlines()
            )
            tracked_before = set(_git(src, "ls-files", "--cached").stdout.splitlines())
            self.assertEqual(sorted(legacy - tracked_before), sorted(planted))

            applied = _run_sync(src, dest, mode="apply")
            self.assertEqual(applied.returncode, 0, applied.stdout + applied.stderr)

            # Tracked paths synced; planted untracked host artifacts absent from DEST.
            self.assertTrue((dest / "usr/share/mios/tracked.sh").is_file())
            for rel in planted:
                self.assertFalse(
                    (dest / rel).exists(),
                    f"untracked host artifact leaked into DEST: {rel}",
                )

            # Git index remains unchanged (planted files stay untracked).
            tracked_after = set(_git(src, "ls-files", "--cached").stdout.splitlines())
            self.assertEqual(tracked_after, tracked_before)
            for rel in planted:
                self.assertNotIn(rel, tracked_after)

            # Generated AI source metadata excludes planted untracked files.
            meta_out = td_path / "metadata.json"
            meta_proc = subprocess.run(
                [METADATA_BIN, "ai-metadata", "--root", str(src), "--export", str(meta_out)],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(meta_proc.returncode, 0, meta_proc.stderr)
            catalog = json.loads(meta_out.read_text(encoding="utf-8"))
            indexed_paths = {entry["path"] for entry in catalog.get("entries", [])}
            self.assertIn("usr/share/mios/tracked.sh", indexed_paths)
            for rel in planted:
                self.assertNotIn(rel, indexed_paths)

    def test_negative_static_guard_forbids_ls_files_others_flag(self) -> None:
        code_lines = [
            line
            for line in SYNC_BIN.read_text(encoding="utf-8").splitlines()
            if not line.lstrip().startswith("#")
        ]
        code = "\n".join(code_lines)
        self.assertIn("ls-files -z --cached", code)
        self.assertIsNone(
            re.search(r"ls-files[^\n]*(?:\s-o\b|--others\b)", code),
            "mios-sync-to-root must never pass -o/--others to git ls-files",
        )

    def test_negative_refuses_non_mios_dest_and_corrupt_index(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-sync-fail-") as td:
            td_path = Path(td)
            src, dest = _make_disposable_pair(td_path)

            # Non-MiOS root is refused.
            _write(dest, "usr/lib/os-release", 'NAME="Generic"\nVARIANT_ID=generic\n')
            bad_dest = _run_sync(src, dest, mode="apply")
            self.assertEqual(bad_dest.returncode, 2)
            self.assertIn("not a MiOS deploy", bad_dest.stderr)

            # Restore valid MiOS os-release, corrupt git index -> fail closed.
            _write(dest, "usr/lib/os-release", 'NAME="MiOS"\nVARIANT_ID=mios\n')
            (src / ".git" / "index").write_bytes(b"corrupt-index-bytes")
            bad_idx = _run_sync(src, dest, mode="apply")
            self.assertEqual(bad_idx.returncode, 2)
            self.assertIn("Git ls-files failed", bad_idx.stderr)
            self.assertFalse((dest / "usr/share/mios/tracked.sh").exists())


if __name__ == "__main__":
    unittest.main()
