# AI-hint: Headless QEMU microVM boot + Greenboot health-receipt verifier (task_445). Fail-closed; pure functions, injectable process runner.
# AI-related: automation/78-greenboot.sh, tests/test-task-445-qemu-greenboot-runner.py
"""Headless QEMU (KVM, TCG fallback) boot and Greenboot receipt verifier."""
import os
import re
import subprocess
import time

GREEN_RE = re.compile(r"Boot Status is GREEN", re.I)
RED_RE = re.compile(r"Boot Status is RED|greenboot.*(fail|rollback)", re.I)
LOGIN_RE = re.compile(r"^\S+ login:\s*$", re.M)
_SAFE_ARG = re.compile(r"^[A-Za-z0-9_@%+=:,./-]+$")


class RunnerError(Exception):
    pass


def safe_arg(value):
    s = str(value)
    if not s or not _SAFE_ARG.match(s):
        raise RunnerError("unsafe argument: %r" % (s,))
    return s


def select_accel(kvm_path="/dev/kvm"):
    ok = os.path.exists(kvm_path) and os.access(kvm_path, os.R_OK | os.W_OK)
    return "kvm" if ok else "tcg"


def build_command(image, kernel=None, accel=None, memory_mb=1024, cpus=2, qemu="qemu-system-x86_64"):
    for label, p in (("image", image), ("kernel", kernel)):
        if p is None and label == "kernel":
            continue
        if not p or not os.path.isfile(p):
            raise RunnerError("missing %s: %r" % (label, p))
    accel = accel or select_accel()
    if accel not in ("kvm", "tcg"):
        raise RunnerError("bad accel: %r" % (accel,))
    cmd = [safe_arg(qemu), "-nodisplay", "-serial", "stdio", "-no-reboot",
           "-machine", "q35,accel=" + accel, "-m", str(int(memory_mb)),
           "-smp", str(int(cpus)), "-drive", "file=%s,if=virtio,format=qcow2" % safe_arg(image)]
    if kernel:
        cmd += ["-kernel", safe_arg(kernel), "-append", "console=ttyS0"]
    return cmd


def parse_greenboot(serial_text):
    """Return 'green', 'red' or 'unknown'. Red wins over green."""
    if RED_RE.search(serial_text):
        return "red"
    if GREEN_RE.search(serial_text):
        return "green"
    return "unknown"


def console_ready(serial_text):
    return bool(LOGIN_RE.search(serial_text))


def verify_serial(serial_text, elapsed_s=0.0, timeout_s=300.0):
    """Fail-closed receipt: ok only if console ready and greenboot green."""
    state = parse_greenboot(serial_text)
    ready = console_ready(serial_text)
    if state == "red":
        return {"ok": False, "reason": "greenboot-red", "greenboot": state, "console": ready}
    if state == "green" and ready:
        return {"ok": True, "reason": "green", "greenboot": state, "console": ready}
    reason = "boot-timeout" if elapsed_s >= timeout_s else "incomplete"
    return {"ok": False, "reason": reason, "greenboot": state, "console": ready}


def run_boot(cmd, timeout_s=300.0, popen=subprocess.Popen, clock=time.monotonic):
    """Run QEMU, collect serial output until verdict or timeout."""
    start = clock()
    proc = popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        out, _ = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, _ = proc.communicate()
        return verify_serial(out or "", elapsed_s=timeout_s, timeout_s=timeout_s)
    return verify_serial(out or "", elapsed_s=clock() - start, timeout_s=timeout_s)
