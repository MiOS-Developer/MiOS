# AI-hint: Fail-closed handoff primitives for a single Antigravity ACP conversation. No tool exposes these primitives. A future native broker must source the two witnesses itself, retain the writer reservation, and own the ACP transport.
"""Fail-closed handoff primitives for a single Antigravity ACP conversation.

No tool exposes these primitives. A future native broker must source the two
witnesses itself, retain the writer reservation, and own the ACP transport.
"""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import uuid


class HandoffBlocked(ValueError):
    pass


def _same_live_process(pid, start_ticks):
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except FileNotFoundError:
        return False
    except OSError as exc:
        raise HandoffBlocked("old_owner_unverifiable") from exc
    fields = text.rsplit(")", 1)[-1].split()
    if len(fields) <= 19 or not fields[19].isdigit():
        raise HandoffBlocked("old_owner_unverifiable")
    return int(fields[19]) == start_ticks


def _owned_directory(path, uid, *, private):
    raw = Path(path)
    canonical = raw.resolve(strict=True)
    info = raw.lstat()
    if raw != canonical or info.st_uid != uid or not stat.S_ISDIR(info.st_mode):
        raise HandoffBlocked("handoff_directory_binding_changed")
    if info.st_mode & (0o077 if private else 0o022):
        raise HandoffBlocked("handoff_directory_not_private")
    return canonical


def reserve_handoff(journal, binding, provider, *, same_live_process=_same_live_process):
    """Reserve exactly one loader before any provider call; never resume a retry.

    'binding' is the native broker's verified old worker and exit record;
    'provider' is independent metadata from the authenticated provider's
    saved conversation. Neither may be sourced from worker/caller prose.
    """
    uid = os.getuid()
    try:
        try:
            conversation = uuid.UUID(binding["conversation_id"])
        except (ValueError, AttributeError, TypeError) as exc:
            raise HandoffBlocked("invalid_conversation_id") from exc
        if str(conversation) != binding["conversation_id"]:
            raise HandoffBlocked("invalid_conversation_id")
        if (binding["harness"] != "agy" or binding["role"] != "worker"
                or not re.fullmatch(r"[0-9a-f]{64}", binding["launch_id"])
                or not re.fullmatch(r"[0-9a-f]{64}", binding["generation"])
                or type(binding["pid"]) is not int or binding["pid"] <= 1
                or type(binding["start_ticks"]) is not int or binding["start_ticks"] <= 0
                or binding["uid"] != uid or binding["exit_witnessed"] is not True):
            raise HandoffBlocked("old_owner_unverifiable")
        worktree = _owned_directory(binding["worktree"], uid, private=False)
        root = _owned_directory(journal, uid, private=True)
        if (provider["conversation_id"] != str(conversation)
                or provider["worktree"] != str(worktree)
                or provider["uid"] != uid or provider["state"] != "idle"
                or provider["root_session"] is not True or provider["writer_absent"] is not True):
            raise HandoffBlocked("provider_binding_unverified")
        if same_live_process(binding["pid"], binding["start_ticks"]):
            raise HandoffBlocked("old_owner_live")
    except (KeyError, TypeError, OSError) as exc:
        raise HandoffBlocked("handoff_witness_unavailable") from exc

    # Key by conversation (not generation) to stop a second generation from
    # claiming the same saved writer. Do not retain raw ID or account data.
    key = hashlib.sha256(conversation.bytes).hexdigest()
    path = root / (key + ".jsonl")
    data = dict(event="load_intent", generation=binding["generation"],
                launch_id=binding["launch_id"], old_pid=binding["pid"],
                old_start_ticks=binding["start_ticks"])
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    except FileExistsError as exc:
        raise HandoffBlocked("handoff_outcome_requires_reconciliation") from exc
    with os.fdopen(fd, "w", encoding="utf-8") as stream:
        stream.write(json.dumps(data, sort_keys=True) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    dirfd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(dirfd)
    finally:
        os.close(dirfd)
    return path


def witness_load(receipt, *, response, request_id, history_ids, expected_id):
    """Persist a redacted terminal load observation; never release a writer."""
    try:
        expected = uuid.UUID(expected_id)
    except (ValueError, AttributeError, TypeError) as exc:
        raise HandoffBlocked("provider_load_unverified") from exc
    if Path(receipt).name != hashlib.sha256(expected.bytes).hexdigest() + ".jsonl":
        raise HandoffBlocked("provider_load_unverified")
    if (response.get("jsonrpc") != "2.0" or type(response.get("id")) is not int
            or response["id"] != request_id or "method" in response
            or "error" in response or not isinstance(response.get("result"), dict)
            or not history_ids or any(value != expected_id for value in history_ids)):
        raise HandoffBlocked("provider_load_unverified")
    fd = os.open(receipt, os.O_RDWR | os.O_NOFOLLOW)
    with os.fdopen(fd, "r+", encoding="utf-8") as stream:
        fcntl.flock(stream, fcntl.LOCK_EX)
        events = stream.readlines(4096)
        if len(events) != 1 or json.loads(events[0]).get("event") != "load_intent":
            raise HandoffBlocked("handoff_outcome_requires_reconciliation")
        stream.seek(0, os.SEEK_END)
        stream.write(json.dumps(dict(event="load_confirmed", replay_frames=len(history_ids))) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
