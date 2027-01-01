# AI-hint: Syscall denylist floor behind child_confinement_posture (sandbox.py); the filter itself is built by miosd mios-seccomp-filter.
# AI-doc: usr/share/doc/mios/manual/access.md
"""The baseline of denied syscalls for the dispatch sandbox (task_210)."""

from __future__ import annotations

from typing import Iterable

# Kernel ABI, per architecture. Only architectures whose numbers are VERIFIED
# appear here; see the sibling test, which re-derives them from asm/unistd.
SYSCALLS = {
    "x86_64": {
        "mount": 165, "umount2": 166, "pivot_root": 155, "chroot": 161,
        "ptrace": 101, "process_vm_readv": 310, "process_vm_writev": 311,
        "kexec_load": 246, "kexec_file_load": 320,
        "init_module": 175, "finit_module": 313, "delete_module": 176,
        "bpf": 321, "perf_event_open": 298,
        "add_key": 248, "keyctl": 250, "request_key": 249,
        "swapon": 167, "swapoff": 168, "reboot": 169,
        "settimeofday": 164, "clock_settime": 227,
        "setns": 308, "userfaultfd": 323,
        "open_by_handle_at": 304, "name_to_handle_at": 303,
    },
}

# The floor. An operator may extend the SSOT list; they cannot shrink below this.
BASELINE_DENY = (
    "mount", "umount2", "pivot_root", "chroot", "ptrace",
    "init_module", "finit_module", "delete_module",
    "kexec_load", "kexec_file_load", "bpf", "perf_event_open",
    "add_key", "keyctl", "request_key", "setns", "userfaultfd",
    "open_by_handle_at", "name_to_handle_at",
)

class SeccompUnsupported(Exception):
    """No verified syscall table for this architecture."""

def syscall_numbers(machine: str) -> dict:
    tbl = SYSCALLS.get(str(machine or ""))
    if not tbl:
        raise SeccompUnsupported(f"no verified seccomp table for {machine!r}")
    return dict(tbl)

def resolve_denylist(machine: str, extra: Iterable[str] = ()) -> "list[int]":
    """Sorted syscall numbers to deny: the baseline floor plus SSOT extras.

    An unknown name is dropped, never guessed. Manual ch62."""
    tbl = syscall_numbers(machine)
    names = set(BASELINE_DENY) | {str(e).strip() for e in (extra or ()) if str(e).strip()}
    nrs = sorted({tbl[n] for n in names if n in tbl})
    if not nrs:
        raise SeccompUnsupported("denylist resolved to nothing on this architecture")
    return nrs
