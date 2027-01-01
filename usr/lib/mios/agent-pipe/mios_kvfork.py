# AI-hint: Names of saved KV-cache files and the restore/save plan that forks one conversation's model state into another.
# AI-related: mios_pipe/routing/agent_call.py, mios_pipe/kernel/daemons.py, test_mios_kvfork.py
# AI-functions: conv_token, kv_filename, validate_fork, plan_fork, fork_outcome
"""mios_kvfork.py -- pure planning for forking llama.cpp KV-cache slots (task_284).

agent_call.py sends the planned steps to the /slots endpoint; daemons.py expires old files."""
from __future__ import annotations

import re
from typing import Any

_FILE_PREFIX = "mios-kv-"
_FILE_SUFFIX = ".bin"

def conv_token(conv: Any) -> str:
    safe = re.sub(r"[^A-Za-z0-9_.-]", "_", str(conv or "default"))[:120]
    return safe or "default"

def kv_filename(conv: Any) -> str:
    return f"mios-kv-{conv_token(conv)}.bin"

def validate_fork(src: Any, dst: Any) -> tuple[bool, str]:
    if src is None or not str(src).strip():
        return False, "source conversation identifier cannot be empty"
    if dst is None or not str(dst).strip():
        return False, "destination conversation identifier cannot be empty"
    s_tok = conv_token(src)
    d_tok = conv_token(dst)
    if src == dst or s_tok == d_tok:
        return False, "source and destination resolve to the same KV file"
    return True, ""

def plan_fork(src: Any, dst: Any) -> list[tuple[str, str, str]]:
    s_tok = conv_token(src)
    d_tok = conv_token(dst)
    return [
        ("restore", s_tok, kv_filename(src)),
        ("save", d_tok, kv_filename(dst)),
    ]

def fork_outcome(restore_ok: bool, save_ok: bool) -> tuple[bool, str]:
    if restore_ok and save_ok:
        return True, "forked from parent prefix successfully"
    if not restore_ok and save_ok:
        return True, "WARNING: parent restore failed but child slot saved"
    if restore_ok and not save_ok:
        return False, "could not save child slot"
    return False, "could not save child slot; parent restore also failed"
