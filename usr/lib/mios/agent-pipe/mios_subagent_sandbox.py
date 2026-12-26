#!/usr/bin/env python3
# AI-hint: Ephemeral Bubblewrap subagent isolation engine with scoped bind-mounts and systemd cgroups.
# AI-related: tests/test-subagent-cgroups.py
# AI-functions: SubagentSandbox, validate_workspace_path, build_sandbox_command, main
"""
WS-AI (task_495): Ephemeral Bubblewrap Subagent Isolation Engine with Scoped Bind-Mounts.
Wraps subagent tool executions inside an ephemeral bwrap + systemd-run container scope.
Enforces read-only host mounts (/usr, /etc, /bin, /lib), isolated proc/dev/tmp namespaces,
designated workspace read-write sandboxes, and strict cgroup resource constraints
(MemoryMax=4G, CPUQuota=200%, TasksMax=256).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

_AGENT_PIPE_DIR = os.path.dirname(os.path.abspath(__file__))
if _AGENT_PIPE_DIR not in sys.path:
    sys.path.insert(0, _AGENT_PIPE_DIR)

from mios_pipe.access.sandbox import (  # noqa: E402
    argv_contains_secret,
    credential_fd_handoff,
    enforce_cloexec_boundary,
    is_cloexec,
    redact_secret_text,
    sanitize_child_env,
)

DEFAULT_MEMORY_MAX = "4G"
DEFAULT_CPU_QUOTA = "200%"
DEFAULT_TASKS_MAX = 256
DEFAULT_TIMEOUT_SECS = 120
DEFAULT_SUBAGENT_BASE_DIR = "/var/lib/mios/subagents"
_FORBIDDEN_SYSTEM_PREFIXES = (
    "/etc",
    "/usr",
    "/boot",
    "/sys",
    "/proc",
    "/root",
    "C:\\Windows",
    "C:\\Program Files",
)


def _is_forbidden_system_path(norm_path: str) -> bool:
    for forbidden in _FORBIDDEN_SYSTEM_PREFIXES:
        abs_forbidden = os.path.abspath(forbidden)
        if norm_path == abs_forbidden or norm_path.startswith(abs_forbidden + os.sep):
            return True
    return False


def validate_workspace_path(path: str, workspace_root: str) -> Tuple[bool, str]:
    """
    Validate that a given path resides strictly within the designated workspace root.
    Guards against directory traversal (../), absolute escapes, and dangerous symlinks.
    """
    norm_ws = os.path.abspath(os.path.normpath(workspace_root))
    norm_path = os.path.abspath(os.path.normpath(path))
    real_ws = os.path.realpath(norm_ws)
    real_path = os.path.realpath(norm_path)

    if _is_forbidden_system_path(norm_ws) or _is_forbidden_system_path(real_ws):
        return False, f"Direct write to system path forbidden: '{norm_ws}'"

    # Check both lexical and symlink-resolved containment.
    for ws_ref, target_ref in ((norm_ws, norm_path), (real_ws, real_path)):
        try:
            common = os.path.commonpath([ws_ref, target_ref])
            if common != ws_ref:
                return False, f"Path traversal escape detected: '{path}' outside workspace '{workspace_root}'"
        except ValueError:
            # e.g. different drive letters on Windows
            return False, f"Path resides on a different volume than workspace: '{path}'"

    # Check for disallowed absolute system targets
    if _is_forbidden_system_path(norm_path) or _is_forbidden_system_path(real_path):
        return False, f"Direct write to system path forbidden: '{real_path}'"

    return True, "Path within permitted workspace boundary"

class SubagentSandbox:
    """Sandbox orchestrator combining Bubblewrap (bwrap) namespaces and systemd cgroups."""

    def __init__(
        self,
        workspace_dir: Optional[str] = None,
        memory_max: str = DEFAULT_MEMORY_MAX,
        cpu_quota: str = DEFAULT_CPU_QUOTA,
        tasks_max: int = DEFAULT_TASKS_MAX,
        timeout_secs: int = DEFAULT_TIMEOUT_SECS,
        share_net: bool = True,
        mock: bool = False,
        dry_run: bool = False,
        verbose: bool = False,
    ) -> None:
        self.workspace_dir = workspace_dir or tempfile.mkdtemp(prefix="mios-subagent-ws-")
        self.memory_max = memory_max
        self.cpu_quota = cpu_quota
        self.tasks_max = tasks_max
        self.timeout_secs = timeout_secs
        self.share_net = share_net
        self.mock = mock
        self.dry_run = dry_run
        self.verbose = verbose

    def build_bwrap_args(self, command: List[str]) -> List[str]:
        """Construct Bubblewrap (bwrap) isolation argument list."""
        bwrap_bin = shutil.which("bwrap") or "/usr/bin/bwrap"
        args = [
            bwrap_bin,
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--cap-drop", "ALL",
            "--proc", "/proc",
            "--dev", "/dev",
            "--tmpfs", "/tmp",
            "--ro-bind", "/usr", "/usr",
            "--ro-bind", "/etc", "/etc",
        ]

        # Standard Linux lib and bin bindings if present
        for p in ["/lib", "/lib64", "/bin", "/sbin"]:
            if os.path.exists(p) and not os.path.islink(p):
                args.extend(["--ro-bind", p, p])

        if self.share_net:
            args.append("--share-net")

        # Designated Workspace is read-write bound
        if self.workspace_dir and os.path.exists(self.workspace_dir):
            args.extend(["--bind", self.workspace_dir, self.workspace_dir])
            args.extend(["--chdir", self.workspace_dir])

        args.append("--")
        args.extend(command)
        return args

    def build_systemd_run_args(self, bwrap_cmd: List[str], unit_name: Optional[str] = None) -> List[str]:
        """Construct systemd-run user scope command wrapping the bwrap execution."""
        systemd_run_bin = shutil.which("systemd-run") or "/usr/bin/systemd-run"
        u_name = unit_name or f"mios-subagent-{int(time.time() * 1000)}"
        args = [
            systemd_run_bin,
            "--user",
            "--scope",
            f"--unit={u_name}",
            f"-pMemoryMax={self.memory_max}",
            f"-pCPUQuota={self.cpu_quota}",
            f"-pTasksMax={self.tasks_max}",
            "-pIOWeight=100",
            "--",
        ]
        args.extend(bwrap_cmd)
        return args

    def execute(
        self,
        command: List[str] | str,
        env_vars: Optional[Dict[str, str]] = None,
        *,
        credential_payload: Optional[bytes | str] = None,
        credential_fd_env: str = "MIOS_CREDENTIAL_FD",
        allow_env_keys: Sequence[str] = (),
        pass_fds: Sequence[int] = (),
        force_direct: bool = False,
    ) -> Dict[str, Any]:
        """Execute a subagent command within the cgroup-governed Bubblewrap sandbox.

        Enforces workspace-path validation, strips ambient secret environment
        variables, rejects key material on argv, enforces FD_CLOEXEC across
        non-passed descriptors, hands off optional credentials strictly via an
        unlinked pass_fds descriptor, and scrubs secrets from returned outputs.
        """
        cmd_list = [command] if isinstance(command, str) else list(command)
        if not cmd_list:
            return {
                "success": False,
                "status": "empty_command",
                "error": "No command provided for sandbox execution",
            }

        ws_ok, ws_msg = validate_workspace_path(self.workspace_dir, self.workspace_dir)
        if not ws_ok:
            return {
                "success": False,
                "status": "path_denied",
                "exit_code": 126,
                "stdout": "",
                "stderr": ws_msg,
                "workspace": self.workspace_dir,
            }

        secrets: List[str] = []
        if credential_payload is not None:
            sec_str = (
                credential_payload.decode("utf-8", errors="ignore")
                if isinstance(credential_payload, (bytes, bytearray))
                else str(credential_payload)
            )
            if sec_str:
                secrets.append(sec_str)

        if argv_contains_secret(cmd_list, secrets):
            return {
                "success": False,
                "status": "credential_argv_denied",
                "exit_code": 126,
                "stdout": "",
                "stderr": "Credential material is forbidden on child command lines; use credential_payload FD handoff",
                "workspace": self.workspace_dir,
            }

        # Build command pipeline
        bwrap_args = self.build_bwrap_args(cmd_list)
        full_cmd = self.build_systemd_run_args(bwrap_args)

        if self.dry_run:
            return {
                "success": True,
                "status": "dry_run",
                "command": full_cmd,
                "workspace": self.workspace_dir,
                "cgroups": {
                    "MemoryMax": self.memory_max,
                    "CPUQuota": self.cpu_quota,
                    "TasksMax": self.tasks_max,
                },
            }

        if self.mock:
            # Deterministic mock execution
            cmd_str = " ".join(cmd_list)
            if "fail" in cmd_str.lower() or "error" in cmd_str.lower():
                return {
                    "success": False,
                    "status": "execution_failed",
                    "exit_code": 1,
                    "stdout": "",
                    "stderr": "Mock subagent intentional execution failure",
                    "workspace": self.workspace_dir,
                }
            elif "oom" in cmd_str.lower():
                return {
                    "success": False,
                    "status": "oom_killed",
                    "exit_code": 137,
                    "stdout": "",
                    "stderr": "cgroup: memory.max limit exceeded (OOM killed)",
                    "workspace": self.workspace_dir,
                }
            return {
                "success": True,
                "status": "completed",
                "exit_code": 0,
                "stdout": f"[mock-sandbox] Command executed successfully: {cmd_str}\n",
                "stderr": "",
                "workspace": self.workspace_dir,
                "duration_ms": 12.5,
            }

        # Real Linux environment execution
        try:
            start_time = time.time()
            exec_env = sanitize_child_env(
                os.environ,
                extra=env_vars,
                allow_keys=allow_env_keys,
                scrub_extra=True,
            )

            def _run_with_fds(effective_pass_fds: Tuple[int, ...]) -> Dict[str, Any]:
                enforce_cloexec_boundary(pass_fds=effective_pass_fds)

                # Check if bwrap and systemd-run are available; when pass_fds is
                # active, skip systemd-run D-Bus wrapping so explicit FDs reach
                # the child deterministically.
                has_bwrap = (not force_direct) and bool(shutil.which("bwrap"))
                has_systemd_run = (
                    (not force_direct)
                    and not effective_pass_fds
                    and bool(shutil.which("systemd-run"))
                )

                if has_bwrap and has_systemd_run:
                    target_cmd = full_cmd
                elif has_bwrap:
                    target_cmd = bwrap_args
                else:
                    target_cmd = cmd_list

                proc = subprocess.run(
                    target_cmd,
                    cwd=self.workspace_dir if os.path.exists(self.workspace_dir) else None,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    timeout=self.timeout_secs,
                    env=exec_env,
                    close_fds=True,
                    pass_fds=effective_pass_fds,
                )
                duration_ms = (time.time() - start_time) * 1000.0
                return {
                    "success": proc.returncode == 0,
                    "status": "completed" if proc.returncode == 0 else "failed",
                    "exit_code": proc.returncode,
                    "stdout": redact_secret_text(proc.stdout, secrets),
                    "stderr": redact_secret_text(proc.stderr, secrets),
                    "workspace": self.workspace_dir,
                    "duration_ms": round(duration_ms, 2),
                }

            if credential_payload is not None:
                with credential_fd_handoff(credential_payload) as cred_fd:
                    if not is_cloexec(cred_fd):
                        raise RuntimeError("Credential descriptor missing FD_CLOEXEC in parent")
                    exec_env[credential_fd_env] = str(cred_fd)
                    effective = tuple(sorted({int(fd) for fd in pass_fds} | {cred_fd}))
                    return _run_with_fds(effective)
            effective = tuple(sorted({int(fd) for fd in pass_fds}))
            return _run_with_fds(effective)
        except subprocess.TimeoutExpired:
            return {
                "success": False,
                "status": "timeout",
                "exit_code": 124,
                "stdout": "",
                "stderr": f"Subagent execution timed out after {self.timeout_secs}s",
                "workspace": self.workspace_dir,
            }
        except Exception as exc:
            return {
                "success": False,
                "status": "error",
                "exit_code": -1,
                "stdout": "",
                "stderr": redact_secret_text(str(exc), secrets),
                "workspace": self.workspace_dir,
            }

    def cleanup(self) -> None:
        """Remove ephemeral workspace directory if managed."""
        if self.workspace_dir and os.path.exists(self.workspace_dir):
            try:
                shutil.rmtree(self.workspace_dir, ignore_errors=True)
            except Exception:
                pass

def main() -> int:
    parser = argparse.ArgumentParser(
        description="MiOS Ephemeral Bubblewrap Subagent Sandbox (task_495)"
    )
    parser.add_argument("--run", nargs=argparse.REMAINDER, help="Command and arguments to execute inside sandbox")
    parser.add_argument("--workspace", metavar="DIR", help="Subagent workspace directory path")
    parser.add_argument("--memory-max", default=DEFAULT_MEMORY_MAX, help="Cgroup MemoryMax limit (e.g. 4G)")
    parser.add_argument("--cpu-quota", default=DEFAULT_CPU_QUOTA, help="Cgroup CPUQuota limit (e.g. 200%%)")
    parser.add_argument("--tasks-max", type=int, default=DEFAULT_TASKS_MAX, help="Cgroup TasksMax limit (e.g. 256)")
    parser.add_argument("--timeout", type=int, default=DEFAULT_TIMEOUT_SECS, help="Timeout in seconds")
    parser.add_argument("--dry-run", action="store_true", help="Print constructed sandbox commands without executing")
    parser.add_argument("--mock", action="store_true", help="Run in mock mode")
    parser.add_argument("--json", action="store_true", help="Output results in JSON format")
    parser.add_argument("--verbose", action="store_true", help="Enable verbose logging")

    args = parser.parse_args()

    sandbox = SubagentSandbox(
        workspace_dir=args.workspace,
        memory_max=args.memory_max,
        cpu_quota=args.cpu_quota,
        tasks_max=args.tasks_max,
        timeout_secs=args.timeout,
        mock=args.mock,
        dry_run=args.dry_run,
        verbose=args.verbose,
    )

    cmd = args.run or ["echo", "Subagent sandbox operational"]
    result = sandbox.execute(cmd)

    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print(f"Status: {result.get('status')} (exit code: {result.get('exit_code', 0)})")
        if result.get("stdout"):
            print(f"Output:\n{result['stdout']}")
        if result.get("stderr"):
            sys.stderr.write(f"Error:\n{result['stderr']}\n")

    return 0 if result.get("success") else 1

if __name__ == "__main__":
    sys.exit(main())
