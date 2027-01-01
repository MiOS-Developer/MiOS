# AI-hint: Code Mode decisions for agent-pipe: whether it is on, the degrade-closed sandbox gate and the no-eval lint; mios-coderun-codemode runs the code.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md

from __future__ import annotations

import ast
import shutil
from typing import Callable, Optional

def _truthy(v) -> bool:
    if isinstance(v, bool):
        return v
    if isinstance(v, (int, float)):
        return v != 0
    return str(v).strip().lower() in ("true", "1", "yes", "on")

def is_enabled(cfg: dict) -> bool:
    if not isinstance(cfg, dict):
        return False
    return _truthy(cfg.get("enable", False))

DYNAMIC_EXEC_NAMES = ("eval", "exec", "compile", "__import__")


def sandbox_required(migration: Optional[dict] = None) -> bool:
    """[migration].codemode_require_sandbox (default True). Only an explicit
    false-like value turns the degrade-closed gate off; junk stays closed."""
    if not isinstance(migration, dict) or "codemode_require_sandbox" not in migration:
        return True
    v = migration["codemode_require_sandbox"]
    if isinstance(v, bool):
        return v
    return str(v).strip().lower() not in ("false", "0", "no", "off")


def sandbox_gate(migration: Optional[dict] = None, podman: str = "podman",
                 which: Callable[[str], Optional[str]] = shutil.which) -> tuple[bool, str]:
    """Degrade-CLOSED precondition for any code_mode execution: (True, "") only
    when the podman sandbox runtime is resolvable. Otherwise (False, reason) and
    the caller must refuse -- never run unsandboxed."""
    if not sandbox_required(migration):
        return True, ""
    if not which(podman):
        return False, f"{podman} not on PATH -- sandbox unavailable; refusing to run model code"
    return True, ""


def find_dynamic_exec(source: str) -> list[tuple[int, str]]:
    """Targeted lint: (lineno, name) of every call to eval/exec/compile/__import__
    (bare or via builtins.) in `source`. Used by the drift gate to assert model
    output is never evaluated in-process."""
    hits: list[tuple[int, str]] = []
    for node in ast.walk(ast.parse(source)):
        if not isinstance(node, ast.Call):
            continue
        f = node.func
        name = f.id if isinstance(f, ast.Name) else (
            f.attr if isinstance(f, ast.Attribute) and isinstance(f.value, ast.Name)
            and f.value.id == "builtins" else "")
        if name in DYNAMIC_EXEC_NAMES:
            hits.append((node.lineno, name))
    return hits
