#!/usr/bin/env python3
# AI-hint: Deterministic static and behavioral two-sided regression tests for shell pipefail masking (task_2436 / task_00000002C3S8RMCX4ZK46NW30V): ensures fixed automation/test pipelines propagate upstream command failures instead of masking them via grep/awk/|| true while preserving intentional grep-miss semantics.
# AI-related: automation/24-cpu-affinity.sh, automation/61-flatpak-bake.sh, automation/70-bake-wayvnc-upstream.sh, automation/lint-python.sh, tests/test-profile-packages.sh
"""Static and behavioral tests enforcing shell pipeline upstream-status discipline."""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

FIXED_FILES = (
    "automation/24-cpu-affinity.sh",
    "automation/61-flatpak-bake.sh",
    "automation/70-bake-wayvnc-upstream.sh",
    "automation/lint-python.sh",
    "tests/test-profile-packages.sh",
)

# Forbidden masked-upstream pipeline patterns fixed in task_2436.
MASKED_PIPELINE_PATTERNS = (
    (
        "if_cmd_pipe_grep",
        re.compile(
            r"^\s*if\s+!?\s*(?:findmnt|ldd|flatpak\s+remote-list|\"\$\{TARGET_ROOT\}/usr/libexec/mios/mios-core-sched\")[^#\n]*\|\s*grep\b"
        ),
    ),
    (
        "test_cmdsub_flatpak_pipe_awk",
        re.compile(r"\[\[\s*\"\$\(flatpak\s+remote-list[^)]*\|\s*awk\b"),
    ),
    (
        "pyflakes_pipe_grep_or_true",
        re.compile(r"PYFLAKES[^#\n]*\|\s*grep[^#\n]*\|\|\s*true\b"),
    ),
    (
        "probe_pipe_grep_or_true",
        re.compile(r"bash\s+\"\$probe\"[^#\n]*\|\s*grep[^#\n]*\|\|\s*true\b"),
    ),
)


def scan_masked_pipelines(text: str) -> list[tuple[int, str, str]]:
    """Return (lineno, rule_name, line) for any forbidden masked pipeline."""
    hits: list[tuple[int, str, str]] = []
    for lineno, raw in enumerate(text.splitlines(), 1):
        stripped = raw.strip()
        if not stripped or stripped.startswith("#"):
            continue
        for rule_name, pattern in MASKED_PIPELINE_PATTERNS:
            if pattern.search(raw):
                hits.append((lineno, rule_name, stripped))
    return hits


def _write_exec(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8", newline="\n")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class TestPipefailDisciplineStatic(unittest.TestCase):
    def test_fixed_scripts_contain_no_masked_pipelines(self) -> None:
        for rel in FIXED_FILES:
            text = (ROOT / rel).read_text(encoding="utf-8")
            self.assertEqual(
                scan_masked_pipelines(text),
                [],
                f"{rel} still contains a masked upstream pipeline",
            )

    def test_negative_static_scanner_catches_planted_masked_pipelines(self) -> None:
        planted = "\n".join(
            [
                "#!/usr/bin/env bash",
                "set -euo pipefail",
                "if findmnt -T /proc/sys/user -n -o VFS-OPTIONS | grep -Eq '(^|,)ro(,|$)'; then :; fi",
                'if ! flatpak remote-list --system --columns=name | grep -Fxq -- "$remote"; then :; fi',
                "if ldd ./build/wayvnc | grep -Eq 'libneatvnc|not found'; then :; fi",
                'if [[ "$(flatpak remote-list --columns=name,url | awk \'{print $2}\')" == oci+* ]]; then :; fi',
                'hits="$("${PYFLAKES[@]}" "$f" 2>/dev/null | grep -E \'undefined name\' || true)"',
                'out="$(bash "$probe" 2>&1 | grep "^PHASES=" || true)"',
            ]
        )
        found = scan_masked_pipelines(planted)
        rules = {rule for _, rule, _ in found}
        self.assertEqual(len(found), 6, f"expected 6 planted findings, got {found}")
        self.assertEqual(
            rules,
            {
                "if_cmd_pipe_grep",
                "test_cmdsub_flatpak_pipe_awk",
                "pyflakes_pipe_grep_or_true",
                "probe_pipe_grep_or_true",
            },
        )


class TestPipefailDisciplineBehavioral(unittest.TestCase):
    def _run_flatpak_bake(
        self,
        td: Path,
        *,
        findmnt_rc: int = 0,
        remote_list_rc: int = 0,
        remotes: str = "flathub\thttps://example.invalid/flathub\n",
        flatpak_list: str = "flathub:org.example.App",
        runtime_preseed: str = "",
    ) -> tuple[subprocess.CompletedProcess[str], Path]:
        stubs = td / "bin"
        usr_dir = td / "usr_dir"
        share_dir = td / "share_dir"
        auto_dir = td / "automation"
        log_file = td / "flatpak.log"
        stubs.mkdir(parents=True, exist_ok=True)
        usr_dir.mkdir(parents=True, exist_ok=True)
        share_dir.mkdir(parents=True, exist_ok=True)
        (auto_dir / "lib").mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / "automation/61-flatpak-bake.sh", auto_dir / "61-flatpak-bake.sh")
        (auto_dir / "lib/common.sh").write_text(
            "mios_log() { printf '[log] %s\\n' \"$*\"; }\n"
            "mios_ok() { printf '[ok] %s\\n' \"$*\"; }\n"
            "mios_warn() { printf '[warn] %s\\n' \"$*\" >&2; }\n"
            "mios_err() { printf '[err] %s\\n' \"$*\" >&2; }\n"
            "mios_skip() { printf '[skip] %s\\n' \"$*\"; }\n",
            encoding="utf-8",
            newline="\n",
        )

        _write_exec(
            stubs / "findmnt",
            f"#!/bin/sh\necho rw,nosuid\nexit {findmnt_rc}\n",
        )
        _write_exec(
            stubs / "flatpak",
            "#!/usr/bin/env bash\n"
            f'printf "%s\\n" "$*" >> "{log_file}"\n'
            'case "$1" in\n'
            "  remote-list)\n"
            f'    if [[ "{remote_list_rc}" != "0" ]]; then echo "remote-list failed" >&2; exit {remote_list_rc}; fi\n'
            '    if [[ "$*" == *"--columns=name,url"* ]]; then\n'
            f'      printf "%b" "{remotes}"\n'
            "    else\n"
            f'      printf "%b" "{remotes}" | awk \'{{print $1}}\'\n'
            "    fi\n"
            "    exit 0 ;;\n"
            "  remote-add|remote-modify|install)\n"
            "    exit 0 ;;\n"
            "  *)\n"
            "    exit 1 ;;\n"
            "esac\n",
        )
        env = {
            "PATH": f"{stubs}:/usr/bin:/bin",
            "HOME": str(td),
            "MIOS_DESKTOP_FLATPAKS": flatpak_list,
            "MIOS_DESKTOP_RUNTIME_PRESEED": runtime_preseed,
            "MIOS_USR_DIR": str(usr_dir),
            "MIOS_SHARE_DIR": str(share_dir),
        }
        proc = subprocess.run(
            ["bash", str(auto_dir / "61-flatpak-bake.sh"), "--mios-flatpak-session"],
            env=env,
            capture_output=True,
            text=True,
        )
        return proc, log_file

    def test_flatpak_bake_fails_when_findmnt_or_remote_list_fails_and_preserves_grep_miss(
        self,
    ) -> None:
        # Negative 1: failing findmnt is no longer masked by `if findmnt | grep`.
        with tempfile.TemporaryDirectory(prefix="pf-fp-findmnt-") as td:
            proc, _ = self._run_flatpak_bake(Path(td), findmnt_rc=1)
            self.assertNotEqual(proc.returncode, 0, "failing findmnt was masked as success")

        # Negative 2: failing flatpak remote-list is no longer inverted into remote-add.
        with tempfile.TemporaryDirectory(prefix="pf-fp-rlist-") as td:
            proc, log_file = self._run_flatpak_bake(Path(td), remote_list_rc=1)
            self.assertNotEqual(proc.returncode, 0, "failing flatpak remote-list was masked")
            logged = log_file.read_text(encoding="utf-8") if log_file.exists() else ""
            self.assertNotIn("remote-add", logged)

        # Negative 3: failing flatpak remote-list during runtime preseed is no longer masked by [[ $(...) ]].
        with tempfile.TemporaryDirectory(prefix="pf-fp-preseed-") as td:
            proc, _ = self._run_flatpak_bake(
                Path(td),
                remote_list_rc=1,
                runtime_preseed="fedora:org.fedoraproject.Platform",
            )
            self.assertNotEqual(proc.returncode, 0, "failing preseed remote-list was masked")

        # Positive: intentional grep-miss (remote absent from healthy remote-list) still triggers remote-add.
        with tempfile.TemporaryDirectory(prefix="pf-fp-ok-") as td:
            proc, log_file = self._run_flatpak_bake(
                Path(td),
                remotes="fedora\\toci+https://example.invalid/fedora\\n",
                flatpak_list="flathub:org.example.App",
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            logged = log_file.read_text(encoding="utf-8")
            self.assertIn("remote-add --system --if-not-exists flathub", logged)
            self.assertIn("install --system --noninteractive --assumeyes --or-update flathub org.example.App", logged)

    def test_lint_python_fails_when_pyflakes_crashes_but_preserves_unused_import_grep_miss(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory(prefix="pf-lint-py-") as td:
            td_path = Path(td)
            repo = td_path / "repo"
            (repo / "automation").mkdir(parents=True)
            shutil.copy2(ROOT / "automation/lint-python.sh", repo / "automation/lint-python.sh")
            (repo / "sample.py").write_text("import os\nx = 1\n", encoding="utf-8")

            git_env = {
                "PATH": "/usr/bin:/bin",
                "HOME": str(td_path),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_NAME": "MiOS Test",
                "GIT_AUTHOR_EMAIL": "test@mios.local",
                "GIT_COMMITTER_NAME": "MiOS Test",
                "GIT_COMMITTER_EMAIL": "test@mios.local",
            }
            subprocess.run(["git", "-C", str(repo), "init", "-q"], env=git_env, check=True)
            subprocess.run(["git", "-C", str(repo), "add", "sample.py"], env=git_env, check=True)
            subprocess.run(
                ["git", "-C", str(repo), "commit", "-q", "-m", "seed"],
                env=git_env,
                check=True,
            )

            stubs = td_path / "bin"
            # Positive: pyflakes exits 1 with only an unused-import notice (no undefined name) -> PASS.
            _write_exec(
                stubs / "pyflakes",
                "#!/bin/sh\necho \"$1:1:1 'os' imported but unused\"\nexit 1\n",
            )
            # Shadow ruff with a non-executable absence by keeping PATH minimal (stubs + /usr/bin:/bin, ruff omitted if absent; force python3 via /usr/bin).
            pos = subprocess.run(
                ["bash", str(repo / "automation/lint-python.sh")],
                env={"PATH": f"{stubs}:/usr/bin:/bin", "HOME": str(td_path)},
                capture_output=True,
                text=True,
            )
            self.assertEqual(pos.returncode, 0, pos.stdout + pos.stderr)
            self.assertIn("PASS: no undefined names", pos.stdout)

            # Negative: pyflakes crashes with exit 2 -> must FAIL loudly instead of silently passing.
            _write_exec(
                stubs / "pyflakes",
                "#!/bin/sh\necho 'pyflakes internal failure' >&2\nexit 2\n",
            )
            neg = subprocess.run(
                ["bash", str(repo / "automation/lint-python.sh")],
                env={"PATH": f"{stubs}:/usr/bin:/bin", "HOME": str(td_path)},
                capture_output=True,
                text=True,
            )
            self.assertEqual(neg.returncode, 1, neg.stdout + neg.stderr)
            self.assertIn("pyflakes failed", neg.stderr)

    def test_cpu_affinity_handles_multiline_enabled_and_warns_on_failing_core_sched(self) -> None:
        with tempfile.TemporaryDirectory(prefix="pf-cpu-") as td:
            td_path = Path(td)
            # Positive: multi-line ENABLED output without SIGPIPE under pipefail.
            root_ok = td_path / "ok"
            (root_ok / "tmp").mkdir(parents=True)
            (root_ok / "tmp/mios-kver").write_text("0.0.0-nonexistent-fixture\n", encoding="utf-8")
            _write_exec(
                root_ok / "usr/libexec/mios/mios-core-sched",
                "#!/usr/bin/env bash\n"
                "echo 'Core Scheduling (PR_SCHED_CORE): ENABLED'\n"
                "for i in $(seq 1 400); do echo \"detail line $i\"; done\n"
                "exit 0\n",
            )
            pos = subprocess.run(
                ["bash", str(ROOT / "automation/24-cpu-affinity.sh")],
                env={
                    "PATH": "/usr/bin:/bin",
                    "HOME": str(td_path),
                    "CPU_AFFINITY_TARGET_ROOT": str(root_ok),
                },
                capture_output=True,
                text=True,
            )
            self.assertEqual(pos.returncode, 0, pos.stdout + pos.stderr)
            topo_ok = json.loads((root_ok / "var/lib/mios/cpu-topology.json").read_text(encoding="utf-8"))
            self.assertTrue(topo_ok["sched_core_enabled"])

            # Negative: failing mios-core-sched status (even if it printed ENABLED before failing)
            # must warn and NOT mark sched_core_enabled=true.
            root_bad = td_path / "bad"
            (root_bad / "tmp").mkdir(parents=True)
            (root_bad / "tmp/mios-kver").write_text("0.0.0-nonexistent-fixture\n", encoding="utf-8")
            _write_exec(
                root_bad / "usr/libexec/mios/mios-core-sched",
                "#!/bin/sh\necho 'Core Scheduling (PR_SCHED_CORE): ENABLED'\nexit 1\n",
            )
            neg = subprocess.run(
                ["bash", str(ROOT / "automation/24-cpu-affinity.sh")],
                env={
                    "PATH": "/usr/bin:/bin",
                    "HOME": str(td_path),
                    "CPU_AFFINITY_TARGET_ROOT": str(root_bad),
                },
                capture_output=True,
                text=True,
            )
            self.assertEqual(neg.returncode, 0, neg.stdout + neg.stderr)
            self.assertIn("mios-core-sched status failed", neg.stdout + neg.stderr)
            topo_bad = json.loads((root_bad / "var/lib/mios/cpu-topology.json").read_text(encoding="utf-8"))
            self.assertFalse(topo_bad["sched_core_enabled"])

    def test_wayvnc_ldd_guard_fails_when_ldd_fails(self) -> None:
        src = (ROOT / "automation/70-bake-wayvnc-upstream.sh").read_text(encoding="utf-8")
        marker = '_ldd_out="$(ldd ./build/wayvnc)"'
        self.assertIn(marker, src)
        start = src.index(marker)
        end = src.index("\nfi", start) + 3
        snippet = "set -euo pipefail\ndie() { echo \"$*\" >&2; exit 1; }\n" + src[start:end] + "\n"

        with tempfile.TemporaryDirectory(prefix="pf-ldd-") as td:
            stubs = Path(td) / "bin"
            # Positive: clean ldd succeeds.
            _write_exec(stubs / "ldd", "#!/bin/sh\necho 'libc.so.6 => /lib64/libc.so.6'\nexit 0\n")
            ok = subprocess.run(
                ["bash", "-c", snippet],
                env={"PATH": f"{stubs}:/usr/bin:/bin"},
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)

            # Negative 1: failing ldd must fail the script instead of bypassing die.
            _write_exec(stubs / "ldd", "#!/bin/sh\necho 'not a dynamic executable' >&2\nexit 1\n")
            bad_ldd = subprocess.run(
                ["bash", "-c", snippet],
                env={"PATH": f"{stubs}:/usr/bin:/bin"},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(bad_ldd.returncode, 0, "failing ldd was masked as passing")

            # Negative 2: forbidden dynamic dependency still triggers die.
            _write_exec(stubs / "ldd", "#!/bin/sh\necho 'libneatvnc.so.0 => /lib64/libneatvnc.so.0'\nexit 0\n")
            bad_dep = subprocess.run(
                ["bash", "-c", snippet],
                env={"PATH": f"{stubs}:/usr/bin:/bin"},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(bad_dep.returncode, 0)
            self.assertIn("libneatvnc", bad_dep.stderr)


if __name__ == "__main__":
    unittest.main()
