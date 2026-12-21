#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for the systemd pre-shutdown diff-snapshot hook (mios-diff-snapshot and mios-diff-snapshot.service), verifying atomic 0700/0600 snapshots, secret exclusion/redaction, bounded size/rotation, and fail-open negative controls (task_3211).
# AI-doc: usr/share/doc/mios/manual/tests.md
# AI-related: usr/libexec/mios/mios-diff-snapshot, usr/lib/systemd/system/mios-diff-snapshot.service
"""Two-sided test suite for mios-diff-snapshot and mios-diff-snapshot.service."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "usr" / "libexec" / "mios" / "mios-diff-snapshot"
UNIT = ROOT / "usr" / "lib" / "systemd" / "system" / "mios-diff-snapshot.service"


def _run_hook(env_overrides: dict[str, str]) -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", "/tmp"),
        "MIOS_DIFF_SNAPSHOT_SKIP_SYSTEM": "1",
        **env_overrides,
    }
    return subprocess.run(
        ["bash", str(SCRIPT)],
        env=env,
        capture_output=True,
        text=True,
        timeout=20,
    )


class TestMiosDiffSnapshot(unittest.TestCase):
    def test_script_syntax_and_shellcheck(self) -> None:
        self.assertTrue(SCRIPT.is_file(), f"missing {SCRIPT}")
        self.assertTrue(os.access(SCRIPT, os.X_OK), f"{SCRIPT} must be executable")
        r_bash = subprocess.run(["bash", "-n", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(r_bash.returncode, 0, r_bash.stderr)
        if shutil.which("shellcheck"):
            r_sc = subprocess.run(["shellcheck", str(SCRIPT)], capture_output=True, text=True)
            self.assertEqual(r_sc.returncode, 0, r_sc.stdout + r_sc.stderr)

    def test_systemd_unit_wiring_and_hardening(self) -> None:
        self.assertTrue(UNIT.is_file(), f"missing {UNIT}")
        text = UNIT.read_text(encoding="utf-8")
        for required in (
            "DefaultDependencies=no",
            "Before=shutdown.target reboot.target halt.target poweroff.target",
            "Type=oneshot",
            "ExecStart=/usr/libexec/mios/mios-diff-snapshot",
            "MIOS_DIFF_SNAPSHOT_DIR=/var/lib/mios/snapshots/boot-diffs",
            "UMask=0077",
            "StateDirectoryMode=0700",
            "TimeoutStartSec=",
            "NoNewPrivileges=true",
            "ProtectSystem=strict",
            "PrivateTmp=true",
            "SystemCallFilter=@system-service",
            "WantedBy=halt.target reboot.target poweroff.target shutdown.target",
        ):
            self.assertIn(required, text, f"unit missing {required!r}")

    def test_positive_snapshot_permissions_diffs_and_secret_redaction(self) -> None:
        sec_env = "portal-pw-sentinel-" + "9a8b7c6d"
        sec_gitcred = "gitcred-sentinel-" + "1f2e3d4c"
        sec_pem = "pembody-sentinel-" + "55667788"
        sec_inline_tok = "inline-tok-sentinel-" + "aabbccdd"
        sec_bearer = "bearer-sentinel-" + "eeff0011"
        sec_url_pw = "urlpw-sentinel-" + "22334455"
        sec_git_pw = "gitdiff-pw-sentinel-" + "66778899"

        with tempfile.TemporaryDirectory(prefix="mios-diff-snap-pos-") as td:
            base = Path(td)
            snap_dir = base / "snapshots" / "boot-diffs"
            etc_dir = base / "etc-mios"
            vendor_dir = base / "vendor-mios"
            git_dir = base / "repo"
            etc_dir.mkdir(parents=True)
            vendor_dir.mkdir(parents=True)
            git_dir.mkdir(parents=True)

            # Vendor vs host non-secret config diff
            (vendor_dir / "profile.toml").write_text("[ui]\ntheme = \"dark\"\n", encoding="utf-8")
            (etc_dir / "profile.toml").write_text("[ui]\ntheme = \"high-contrast\"\n", encoding="utf-8")

            # Non-secret config with inline secret lines that MUST be redacted
            (etc_dir / "custom.conf").write_text(
                f"SAFE_FLAG=enabled\n"
                f"API_TOKEN={sec_inline_tok}\n"
                f"HEADER=Bearer {sec_bearer}\n"
                f"DB=postgresql://mios:{sec_url_pw}@127.0.0.1:5432/mios\n",
                encoding="utf-8",
            )

            # Secret files that MUST NEVER be read or leaked
            (etc_dir / "secrets.env").write_text(f"MIOS_PORTAL_PASSWORD={sec_env}\n", encoding="utf-8")
            (etc_dir / ".git-credentials").write_text(f"https://mios:{sec_gitcred}@forge.local\n", encoding="utf-8")
            (etc_dir / "node.key").write_text(
                f"-----BEGIN PRIVATE KEY-----\n{sec_pem}\n-----END PRIVATE KEY-----\n",
                encoding="utf-8",
            )

            # Temp git repo with both benign diff and secret-bearing diff
            subprocess.run(["git", "-C", str(git_dir), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(git_dir), "config", "user.email", "test@localhost"], check=True)
            subprocess.run(["git", "-C", str(git_dir), "config", "user.name", "Test"], check=True)
            (git_dir / "tracked.conf").write_text("mode=baseline\nPASSWORD=oldval\n", encoding="utf-8")
            (git_dir / "secrets.env").write_text("MIOS_SECRET=before\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(git_dir), "add", "tracked.conf", "secrets.env"], check=True)
            subprocess.run(["git", "-C", str(git_dir), "commit", "-q", "-m", "init"], check=True)
            (git_dir / "tracked.conf").write_text(f"mode=updated\nPASSWORD={sec_git_pw}\n", encoding="utf-8")
            (git_dir / "secrets.env").write_text(f"MIOS_SECRET={sec_env}\n", encoding="utf-8")

            res = _run_hook({
                "MIOS_DIFF_SNAPSHOT_DIR": str(snap_dir),
                "MIOS_DIFF_SNAPSHOT_ETC_DIR": str(etc_dir),
                "MIOS_DIFF_SNAPSHOT_VENDOR_ETC_DIR": str(vendor_dir),
                "MIOS_DIFF_SNAPSHOT_GIT_ROOT": str(git_dir),
                "MIOS_DIFF_SNAPSHOT_STAMP": "20261220T010203Z",
            })
            self.assertEqual(res.returncode, 0, res.stderr)

            # Verify 0700 dir and 0600 snapshot file with zero leftover temp files
            dir_mode = stat.S_IMODE(snap_dir.stat().st_mode)
            self.assertEqual(dir_mode, 0o700, oct(dir_mode))
            entries = sorted(p.name for p in snap_dir.iterdir())
            self.assertEqual(entries, ["boot-diff-20261220T010203Z.txt"], entries)
            snap_file = snap_dir / entries[0]
            file_mode = stat.S_IMODE(snap_file.stat().st_mode)
            self.assertEqual(file_mode, 0o600, oct(file_mode))

            body = snap_file.read_text(encoding="utf-8")
            self.assertIn("schema=mios-boot-diff-v1", body)
            self.assertIn('+theme = "high-contrast"', body)
            self.assertIn("SAFE_FLAG=enabled", body)
            self.assertIn("+mode=updated", body)
            self.assertIn("[REDACTED-SECRET-FILE: secrets.env]", body)
            self.assertIn("[REDACTED-SECRET-FILE: .git-credentials]", body)
            self.assertIn("[REDACTED-SECRET-FILE: node.key]", body)
            self.assertIn("[REDACTED]", body)

            # Zero secret leakage in snapshot, stdout, or stderr
            combined = body + "\n" + res.stdout + "\n" + res.stderr
            for sentinel in (
                sec_env,
                sec_gitcred,
                sec_pem,
                sec_inline_tok,
                sec_bearer,
                sec_url_pw,
                sec_git_pw,
            ):
                self.assertNotIn(sentinel, combined, f"secret leaked: {sentinel}")

    def test_bounded_size_truncation_and_rotation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-diff-snap-rot-") as td:
            base = Path(td)
            snap_dir = base / "snaps"
            etc_dir = base / "etc"
            etc_dir.mkdir()
            (etc_dir / "big.conf").write_text("line=value-padding-0123456789\n" * 400, encoding="utf-8")

            stamps = [
                "20261220T000001Z",
                "20261220T000002Z",
                "20261220T000003Z",
                "20261220T000004Z",
                "20261220T000005Z",
            ]
            for st in stamps:
                res = _run_hook({
                    "MIOS_DIFF_SNAPSHOT_DIR": str(snap_dir),
                    "MIOS_DIFF_SNAPSHOT_ETC_DIR": str(etc_dir),
                    "MIOS_DIFF_SNAPSHOT_VENDOR_ETC_DIR": str(base / "no-vendor"),
                    "MIOS_DIFF_SNAPSHOT_GIT_ROOT": str(base / "no-git"),
                    "MIOS_DIFF_SNAPSHOT_MAX_BYTES": "2048",
                    "MIOS_DIFF_SNAPSHOT_KEEP": "3",
                    "MIOS_DIFF_SNAPSHOT_STAMP": st,
                })
                self.assertEqual(res.returncode, 0, res.stderr)

            remaining = sorted(p.name for p in snap_dir.iterdir())
            self.assertEqual(
                remaining,
                [
                    "boot-diff-20261220T000003Z.txt",
                    "boot-diff-20261220T000004Z.txt",
                    "boot-diff-20261220T000005Z.txt",
                ],
                remaining,
            )
            latest = snap_dir / remaining[-1]
            self.assertLessEqual(latest.stat().st_size, 2048)
            self.assertIn("[TRUNCATED: exceeded MAX_BYTES=2048]", latest.read_text(encoding="utf-8"))

    def test_negative_missing_and_unreadable_sources_fail_open(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-diff-snap-neg-") as td:
            base = Path(td)
            snap_dir = base / "snaps"
            etc_dir = base / "etc"
            etc_dir.mkdir()
            (etc_dir / "readable.conf").write_text("ok=1\n", encoding="utf-8")
            unreadable = etc_dir / "locked.conf"
            unreadable.write_text("cannot-read\n", encoding="utf-8")
            os.chmod(unreadable, 0o000)
            try:
                res = _run_hook({
                    "MIOS_DIFF_SNAPSHOT_DIR": str(snap_dir),
                    "MIOS_DIFF_SNAPSHOT_ETC_DIR": str(etc_dir),
                    "MIOS_DIFF_SNAPSHOT_VENDOR_ETC_DIR": str(base / "missing-vendor"),
                    "MIOS_DIFF_SNAPSHOT_GIT_ROOT": str(base / "missing-git"),
                    "MIOS_DIFF_SNAPSHOT_STAMP": "20261220T111111Z",
                })
            finally:
                os.chmod(unreadable, 0o600)

            self.assertEqual(res.returncode, 0, res.stderr)
            snap_file = snap_dir / "boot-diff-20261220T111111Z.txt"
            self.assertTrue(snap_file.is_file())
            body = snap_file.read_text(encoding="utf-8")
            self.assertIn("ok=1", body)
            self.assertIn("status=no-git-repo", body)
            if os.geteuid() != 0:
                self.assertIn("[UNREADABLE", body)
                self.assertNotIn("cannot-read", body)

            # Missing optional etc dir altogether still succeeds cleanly
            res2 = _run_hook({
                "MIOS_DIFF_SNAPSHOT_DIR": str(snap_dir),
                "MIOS_DIFF_SNAPSHOT_ETC_DIR": str(base / "absent-etc"),
                "MIOS_DIFF_SNAPSHOT_VENDOR_ETC_DIR": str(base / "absent-vendor"),
                "MIOS_DIFF_SNAPSHOT_GIT_ROOT": str(base / "absent-git"),
                "MIOS_DIFF_SNAPSHOT_STAMP": "20261220T222222Z",
            })
            self.assertEqual(res2.returncode, 0, res2.stderr)
            body2 = (snap_dir / "boot-diff-20261220T222222Z.txt").read_text(encoding="utf-8")
            self.assertIn("status=missing", body2)
            self.assertIn("status=no-git-repo", body2)

    def test_negative_readonly_target_fails_open_with_no_partial_files(self) -> None:
        if os.geteuid() == 0:
            self.skipTest("root bypasses DAC read-only directory mode")
        with tempfile.TemporaryDirectory(prefix="mios-diff-snap-ro-") as td:
            base = Path(td)
            ro_dir = base / "readonly-snaps"
            ro_dir.mkdir(mode=0o500)
            os.chmod(ro_dir, 0o500)
            try:
                res = _run_hook({
                    "MIOS_DIFF_SNAPSHOT_DIR": str(ro_dir),
                    "MIOS_DIFF_SNAPSHOT_ETC_DIR": str(base / "absent-etc"),
                    "MIOS_DIFF_SNAPSHOT_GIT_ROOT": str(base / "absent-git"),
                    "MIOS_DIFF_SNAPSHOT_STAMP": "20261220T333333Z",
                })
                entries = list(ro_dir.iterdir())
            finally:
                os.chmod(ro_dir, 0o700)

            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(entries, [], f"unexpected files left in read-only dir: {entries}")
            self.assertIn("failing open", res.stderr.lower())

    def test_disabled_env_is_noop(self) -> None:
        with tempfile.TemporaryDirectory(prefix="mios-diff-snap-off-") as td:
            snap_dir = Path(td) / "snaps"
            res = _run_hook({
                "MIOS_DIFF_SNAPSHOT_ENABLE": "false",
                "MIOS_DIFF_SNAPSHOT_DIR": str(snap_dir),
            })
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertFalse(snap_dir.exists())
            self.assertIn("disabled", res.stderr.lower())


if __name__ == "__main__":
    unittest.main()
