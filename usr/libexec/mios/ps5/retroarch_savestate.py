#!/usr/bin/env python3
# AI-hint: Local-FIFO RetroArch rolling savestates for PS5; never enables the public network command interface.
# AI-related: usr/share/mios/mios.toml [ps5.retroarch.savestate], tests/test-retroarch-rolling-savestate.py
"""Capture verified, bounded RetroArch savestates without touching manual saves."""
from __future__ import annotations

import argparse
import fcntl
import json
import os
import re
import secrets
import select
import signal
import stat
import sys
import threading
import time
import tomllib
from pathlib import Path
from typing import Any

MEMORY_CARD_SUFFIXES = {".srm", ".mcr"}
MAX_FIFO_REPLY_BYTES = 64 * 1024
STOP_POLL_S = 0.25
MCP_PROTOCOL_VERSION = "2026-07-28"


class SnapshotError(RuntimeError):
    pass


class ContentInactive(SnapshotError):
    pass


class SnapshotCancelled(SnapshotError):
    pass


def _wait_or_cancel(stop_event: threading.Event, timeout_s: float) -> bool:
    deadline = time.monotonic() + timeout_s
    while not stop_event.is_set():
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        stop_event.wait(min(remaining, STOP_POLL_S))
    return True


class FifoClient:
    """Use source-pinned MCP stdio, or a declared trusted FIFO adapter.

    Native MCP calls use GET_STATUS and STATE(action=save, slot=N). Native
    GET_STATUS omits core/game/path fields needed for a snapshot, so it fails
    closed there. Enabled production use requires the SSOT's explicit trusted
    responder ID. That responder must already be running RetroArch with
    --mcp-stdio and echo the ID, a stable session_id, the command and the
    original upstream MCP JSON-RPC response. It must supply current status
    metadata from that session; it may not invent command success. This helper
    never launches RetroArch or an adapter.
    """

    def __init__(self, request_fifo: Path, response_fifo: Path, timeout_s: float = 12.0,
            stop_event: threading.Event | None = None, trusted_responder_id: str | None = None):
        self.request_fifo = request_fifo
        self.response_fifo = response_fifo
        self.timeout_s = timeout_s
        self.stop_event = stop_event
        self.trusted_responder_id = trusted_responder_id
        self._request_id = 0
        self._request_nonce = secrets.token_hex(16)
        self._poisoned = False
        self._responder_session_id: str | None = None

    def _next_id(self) -> str:
        self._request_id += 1
        return f"{self._request_nonce}-{self._request_id}"

    def _raise_if_cancelled(self) -> None:
        if self.stop_event is not None and self.stop_event.is_set():
            raise SnapshotCancelled("savestate watch cancelled")

    def _exchange(self, payload: bytes, command: str) -> dict[str, Any]:
        try:
            self._raise_if_cancelled()
            nofollow = getattr(os, "O_NOFOLLOW", 0)
            rfd = os.open(self.response_fifo, os.O_RDONLY | os.O_NONBLOCK | nofollow)
            try:
                response_mode = os.fstat(rfd)
                if not stat.S_ISFIFO(response_mode.st_mode):
                    raise SnapshotError(f"not a FIFO: {self.response_fifo}")
                if response_mode.st_uid != os.getuid() or response_mode.st_mode & 0o077:
                    raise SnapshotError("response FIFO is not private to the current user")
                self._raise_if_cancelled()
                wfd = os.open(self.request_fifo, os.O_WRONLY | os.O_NONBLOCK | nofollow)
                try:
                    request_mode = os.fstat(wfd)
                    if not stat.S_ISFIFO(request_mode.st_mode):
                        raise SnapshotError(f"not a FIFO: {self.request_fifo}")
                    if request_mode.st_uid != os.getuid() or request_mode.st_mode & 0o077:
                        raise SnapshotError("request FIFO is not private to the current user")
                    self._raise_if_cancelled()
                    wire = payload + b"\n"
                    # Once a request may have reached its responder, this
                    # client cannot safely reuse the channel after ambiguity.
                    self._poisoned = True
                    if os.write(wfd, wire) != len(wire):
                        raise SnapshotError("short write to RetroArch request FIFO")
                finally:
                    os.close(wfd)
                deadline = time.monotonic() + self.timeout_s
                data = bytearray()
                while time.monotonic() < deadline:
                    self._raise_if_cancelled()
                    remaining = deadline - time.monotonic()
                    ready, _, _ = select.select([rfd], [], [], min(remaining, STOP_POLL_S if self.stop_event else remaining))
                    if not ready:
                        if self.stop_event is not None:
                            continue
                        break
                    chunk = os.read(rfd, 65536)
                    if not chunk:
                        # A FIFO with no writer remains readable as EOF; back off
                        # briefly instead of spinning until the response timeout.
                        wait_s = min(0.01, max(0, deadline - time.monotonic()))
                        if self.stop_event is not None:
                            _wait_or_cancel(self.stop_event, wait_s)
                        else:
                            time.sleep(wait_s)
                        continue
                    data.extend(chunk)
                    if len(data) > MAX_FIFO_REPLY_BYTES:
                        raise SnapshotError("RetroArch FIFO reply exceeds the size limit")
                    if b"\n" in data:
                        line, trailing = bytes(data).split(b"\n", 1)
                        if trailing:
                            raise SnapshotError("RetroArch FIFO reply contains trailing data")
                        if not line:
                            raise SnapshotError("RetroArch FIFO reply is empty")
                        try:
                            reply = json.loads(line)
                        except (ValueError, RecursionError) as exc:
                            raise SnapshotError(f"RetroArch FIFO reply is malformed: {exc}") from exc
                        if not isinstance(reply, dict):
                            raise SnapshotError("RetroArch response is not a JSON object")
                        return reply
                    if len(data) >= MAX_FIFO_REPLY_BYTES:
                        raise SnapshotError("RetroArch FIFO reply is oversized or unterminated")
                if data:
                    raise SnapshotError(f"unterminated RetroArch FIFO reply for {command}")
                raise SnapshotError(f"timeout waiting for RetroArch response to {command}")
            finally:
                os.close(rfd)
        except (OSError, ValueError) as exc:
            if self.stop_event is not None and self.stop_event.is_set():
                raise SnapshotCancelled("savestate watch cancelled") from exc
            if isinstance(exc, SnapshotError):
                raise
            raise SnapshotError(f"local RetroArch command failed: {exc}") from exc

    @staticmethod
    def _mcp_result(reply: dict[str, Any], request_id: str) -> dict[str, Any]:
        if reply.get("jsonrpc") != "2.0" or reply.get("id") != request_id:
            raise SnapshotError("RetroArch MCP reply has a mismatched JSON-RPC identity")
        if "error" in reply:
            raise SnapshotError(f"RetroArch MCP request failed: {reply['error']}")
        result = reply.get("result")
        if not isinstance(result, dict) or type(result.get("isError")) is not bool:
            raise SnapshotError("RetroArch MCP reply is missing a typed tool result")
        return result

    def result_for(self, reply: dict[str, Any]) -> dict[str, Any]:
        if self.trusted_responder_id is not None:
            nested = reply.get("mcp_response")
            request_id = reply.get("request_id")
            if not isinstance(nested, dict) or not isinstance(request_id, str):
                raise SnapshotError("trusted responder omitted the upstream MCP response identity")
            return self._mcp_result(nested, request_id)
        request_id = reply.get("id")
        if not isinstance(request_id, str):
            raise SnapshotError("RetroArch MCP reply omitted its request ID")
        return self._mcp_result(reply, request_id)

    def request(self, command: str) -> dict[str, Any]:
        if self._poisoned:
            raise SnapshotError("RetroArch responder session is uncertain after a timed-out or invalid request; restart the client")
        request_id = self._next_id()
        if self.trusted_responder_id is not None:
            if (not isinstance(self.trusted_responder_id, str)
                    or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", self.trusted_responder_id)):
                raise SnapshotError("trusted responder ID is invalid")
            request = {
                "request_id": request_id,
                "responder_id": self.trusted_responder_id,
                "command": command,
            }
            reply = self._exchange(json.dumps(request, separators=(",", ":")).encode(), command)
            if reply.get("request_id") != request_id or reply.get("responder_id") != self.trusted_responder_id:
                raise SnapshotError("trusted responder identity or request ID mismatch")
            session_id = reply.get("session_id")
            if (not isinstance(session_id, str)
                    or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", session_id)):
                raise SnapshotError("trusted responder omitted its RetroArch session ID")
            if self._responder_session_id is None:
                self._responder_session_id = session_id
            elif session_id != self._responder_session_id:
                raise SnapshotError("trusted responder changed RetroArch session during capture")
            if reply.get("command") != command:
                raise SnapshotError("trusted responder reply is for another command")
            mcp_reply = reply.get("mcp_response")
            if not isinstance(mcp_reply, dict):
                raise SnapshotError("trusted responder omitted the upstream MCP response")
            self._mcp_result(mcp_reply, request_id)
            self._poisoned = False
            return reply

        if command == "GET_STATUS":
            name = "GET_STATUS"
            arguments: dict[str, Any] = {}
        else:
            match = re.fullmatch(r"STATE save ([0-9]{1,3})", command)
            if not match:
                raise SnapshotError(f"command is not supported by RetroArch MCP stdio: {command}")
            name = "STATE"
            arguments = {"action": "save", "slot": int(match.group(1))}
        request = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
                "_meta": {"io.modelcontextprotocol/protocolVersion": MCP_PROTOCOL_VERSION},
            },
        }
        reply = self._exchange(json.dumps(request, separators=(",", ":")).encode(), command)
        self._mcp_result(reply, request_id)
        self._poisoned = False
        return reply


def load_config(path: Path) -> dict[str, Any]:
    try:
        with path.open("rb") as stream:
            config = tomllib.load(stream)["ps5"]["retroarch"]["savestate"]
    except (OSError, KeyError, tomllib.TOMLDecodeError) as exc:
        raise SnapshotError(f"savestate SSOT is missing or invalid: {exc}") from exc
    required = ("enabled", "transport", "trusted_responder_id", "interval_s", "max_snapshots", "auto_slot", "snapshot_dir", "allow_network_cmd", "supported_cores", "stdin_fifo", "response_fifo", "operation_lock", "retroarch_config")
    if any(key not in config for key in required):
        raise SnapshotError("savestate SSOT has missing required settings")
    trusted_id = config.get("trusted_responder_id")
    if type(config["enabled"]) is not bool:
        raise SnapshotError("savestate enabled must be a boolean")
    if config["transport"] not in {"mcp-stdio", "trusted-fifo"}:
        raise SnapshotError("savestate transport must be mcp-stdio or trusted-fifo")
    if not isinstance(trusted_id, str):
        raise SnapshotError("trusted_responder_id must be a string")
    if config["transport"] == "trusted-fifo" and config["enabled"] and not trusted_id.strip():
        raise SnapshotError("enabled trusted-fifo transport requires trusted_responder_id")
    if config["transport"] == "mcp-stdio" and trusted_id.strip():
        raise SnapshotError("mcp-stdio transport cannot also name a trusted FIFO adapter")
    return config


def _validate_numeric_settings(config: dict[str, Any]) -> None:
    interval = config.get("interval_s")
    retention = config.get("max_snapshots")
    slot = config.get("auto_slot")
    if type(interval) is not int or not 30 <= interval <= 86400:
        raise SnapshotError("interval_s must be an integer from 30 through 86400")
    if type(retention) is not int or not 1 <= retention <= 64:
        raise SnapshotError("max_snapshots must be an integer from 1 through 64")
    if type(slot) is not int or not 0 <= slot <= 999:
        raise SnapshotError("auto_slot must be an integer from 0 through 999")


def reject_network_command(config_path: Path) -> None:
    try:
        text = config_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return
    except OSError as exc:
        raise SnapshotError(f"cannot inspect RetroArch configuration: {exc}") from exc
    for line in text.splitlines():
        active = line.split("#", 1)[0].strip()
        match = re.match(r"network_cmd_enable\s*=\s*['\"]?(true|yes|1|on)['\"]?\s*$", active, re.I)
        if match:
            raise SnapshotError("RetroArch network_cmd_enable=true is forbidden")


def _active_status(client: Any, config: dict[str, Any]) -> tuple[str, str, Path, str | None]:
    reply = client.request("GET_STATUS")
    session_id: str | None = None
    if isinstance(client, FifoClient):
        result = client.result_for(reply)
        content = result.get("content")
        text = content[0].get("text") if isinstance(content, list) and content and isinstance(content[0], dict) else ""
        if result["isError"] is not False:
            raise SnapshotError(f"RetroArch GET_STATUS failed: {text or 'MCP result isError was not false'}")
        structured = result.get("structuredContent")
        if not isinstance(structured, dict):
            raise SnapshotError("RetroArch MCP GET_STATUS omitted structured state/system/content identity")
        upstream_state = structured.get("state")
        upstream_system = structured.get("system")
        upstream_content = structured.get("content")
        if not isinstance(upstream_state, str) or not upstream_state:
            raise SnapshotError("RetroArch MCP GET_STATUS returned invalid state identity")
        if upstream_state.upper() != "PLAYING":
            raise ContentInactive(f"content is not active (RetroArch status is {upstream_state})")
        if not all(isinstance(value, str) and value for value in (upstream_system, upstream_content)):
            raise SnapshotError("RetroArch MCP GET_STATUS returned invalid system/content identity")
        content_rows = result.get("content")
        text = content_rows[0].get("text") if isinstance(content_rows, list) and content_rows and isinstance(content_rows[0], dict) else ""
        if text != f"GET_STATUS {upstream_state} {upstream_system},{upstream_content}":
            raise SnapshotError("RetroArch MCP status text and structured session identity disagree")
        if client.trusted_responder_id is None:
            raise SnapshotError("native MCP GET_STATUS omits core ID and state path; an explicit trusted responder is required")
        status = reply.get("status")
        if not isinstance(status, dict):
            raise SnapshotError("trusted responder omitted current core/game/state-path status")
        if (str(status.get("status", "")).upper() != upstream_state.upper()
                or status.get("system") != upstream_system
                or status.get("content") != upstream_content):
            raise SnapshotError("trusted responder status does not match the upstream MCP session")
        session_id = reply.get("session_id")
    else:
        status = reply
    if str(status.get("status", "")).upper() != "PLAYING":
        raise ContentInactive("content is not active (RetroArch status must be PLAYING)")
    core = str(status.get("core", "")).strip()
    supported = {str(item).lower() for item in config["supported_cores"]}
    if not core or core.lower() not in supported:
        raise SnapshotError(f"core lacks declared save-state support: {core or '(unknown)'}")
    game_id = str(status.get("game_id", ""))
    if game_id in {".", ".."} or not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,159}", game_id):
        raise SnapshotError("RetroArch game_id is missing or unsafe")
    state_path = Path(str(status.get("state_path", "")))
    if not state_path.is_absolute() or state_path.suffix.lower() in MEMORY_CARD_SUFFIXES:
        raise SnapshotError("RetroArch state_path is invalid or points at a memory card")
    if status.get("operation") not in (None, "", "idle"):
        raise SnapshotError("RetroArch reports an active operation")
    if Path(config["operation_lock"]).exists():
        raise SnapshotError("RetroArch operation lock is active")
    return game_id, core, state_path, session_id


def _require_command_success(reply: dict[str, Any], command: str) -> None:
    if not isinstance(reply, dict):
        raise SnapshotError(f"RetroArch did not confirm {command}: non-object reply")
    response = reply.get("mcp_response", reply)
    request_id = reply.get("request_id", reply.get("id"))
    if not isinstance(response, dict) or not isinstance(request_id, str):
        raise SnapshotError(f"RetroArch did not provide an upstream MCP receipt for {command}")
    result = FifoClient._mcp_result(response, request_id)
    content = result.get("content")
    text = content[0].get("text") if isinstance(content, list) and content and isinstance(content[0], dict) else ""
    if result["isError"] is not False or text != command:
        raise SnapshotError(f"RetroArch rejected or did not confirm {command}: {text or 'invalid MCP result'}")


def _durable_publish_at(source: Path, directory_fd: int, target_name: str) -> None:
    try:
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(source, flags)
        try:
            before = os.fstat(fd)
            if not stat.S_ISREG(before.st_mode) or before.st_size <= 0:
                raise SnapshotError("RetroArch produced an empty or non-regular state")
            if before.st_uid != os.getuid():
                raise SnapshotError("RetroArch state is not owned by the current account")
            chunks = []
            while True:
                chunk = os.read(fd, 1024 * 1024)
                if not chunk:
                    break
                chunks.append(chunk)
            payload = b"".join(chunks)
            after = os.fstat(fd)
            current = source.lstat()
            if (before.st_dev, before.st_ino) != (current.st_dev, current.st_ino) or not stat.S_ISREG(current.st_mode):
                raise SnapshotError("state file was replaced during verification")
        finally:
            os.close(fd)
        if (after.st_uid != os.getuid() or current.st_uid != os.getuid()
                or before.st_size != after.st_size or before.st_mtime_ns != after.st_mtime_ns
                or before.st_ctime_ns != after.st_ctime_ns or before.st_ino != after.st_ino
                or len(payload) != after.st_size or not payload):
            raise SnapshotError("state file changed during verification")
        try:
            os.stat(target_name, dir_fd=directory_fd, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            raise SnapshotError("snapshot timestamp already exists; refusing to replace it")
        tmp_name = ""
        fd = -1
        for _ in range(100):
            candidate = f".snapshot-{secrets.token_hex(12)}.tmp"
            try:
                fd = os.open(candidate, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600, dir_fd=directory_fd)
                tmp_name = candidate
                break
            except FileExistsError:
                continue
        if fd < 0:
            raise SnapshotError("could not allocate a unique staging file")
        try:
            with os.fdopen(fd, "wb") as stream:
                stream.write(payload)
                stream.flush()
                os.fsync(stream.fileno())
            verify_fd = os.open(tmp_name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=directory_fd)
            try:
                metadata = os.fstat(verify_fd)
                staged = bytearray()
                while True:
                    chunk = os.read(verify_fd, 1024 * 1024)
                    if not chunk:
                        break
                    staged.extend(chunk)
            finally:
                os.close(verify_fd)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != len(payload) or bytes(staged) != payload:
                raise SnapshotError("staged state failed read-back verification")
            # link() publishes atomically without replacing a concurrently created target.
            os.link(tmp_name, target_name, src_dir_fd=directory_fd, dst_dir_fd=directory_fd, follow_symlinks=False)
            os.unlink(tmp_name, dir_fd=directory_fd)
            tmp_name = ""
            os.fsync(directory_fd)
        finally:
            if tmp_name:
                os.unlink(tmp_name, dir_fd=directory_fd)
    except OSError as exc:
        raise SnapshotError(f"atomic state publication failed: {exc}") from exc


def _retain_at(directory_fd: int, max_snapshots: int, target_name: str) -> None:
    old = []
    try:
        with os.scandir(directory_fd) as entries:
            for entry in entries:
                if entry.name == target_name or not re.fullmatch(r"snap-[0-9]+\.state", entry.name):
                    continue
                try:
                    metadata = entry.stat(follow_symlinks=False)
                except OSError as exc:
                    raise SnapshotError(f"cannot validate rolling snapshot {entry.name}: {exc}") from exc
                if not stat.S_ISREG(metadata.st_mode):
                    continue
                if metadata.st_uid != os.getuid():
                    raise SnapshotError(f"rolling snapshot belongs to another account: {entry.name}")
                old.append((metadata.st_mtime_ns, entry.name))
    except OSError as exc:
        raise SnapshotError(f"cannot enumerate rolling snapshots: {exc}") from exc
    old.sort(reverse=True)
    for _, name in old[max_snapshots - 1:]:
        try:
            os.unlink(name, dir_fd=directory_fd)
        except OSError as exc:
            raise SnapshotError(f"cannot remove expired rolling snapshot {name}: {exc}") from exc
    os.fsync(directory_fd)


def _ensure_state_store_separate(source: Path, snapshot_root: Path) -> None:
    try:
        root_real = snapshot_root.resolve(strict=True)
        source_parent = source.parent.resolve(strict=True)
    except OSError as exc:
        raise SnapshotError(f"cannot verify RetroArch state-store boundary: {exc}") from exc
    if source_parent == root_real or root_real in source_parent.parents:
        raise SnapshotError("RetroArch manual state store overlaps the rolling snapshot directory")


def capture(config: dict[str, Any], client: Any, now: int | None = None) -> Path:
    if type(config.get("enabled")) is not bool:
        raise SnapshotError("savestate enabled must be an explicit boolean")
    if not config["enabled"]:
        raise SnapshotError("savestate capture is disabled by SSOT")
    transport = config.get("transport")
    if transport not in {"mcp-stdio", "trusted-fifo"}:
        raise SnapshotError("savestate transport must be mcp-stdio or trusted-fifo")
    trusted_id = config.get("trusted_responder_id")
    if not isinstance(trusted_id, str):
        raise SnapshotError("trusted_responder_id must be a string")
    if transport == "trusted-fifo" and not trusted_id.strip():
        raise SnapshotError("trusted-fifo transport requires trusted_responder_id")
    if transport == "mcp-stdio" and trusted_id.strip():
        raise SnapshotError("mcp-stdio transport cannot also name a trusted FIFO adapter")
    if isinstance(client, FifoClient):
        expected_id = trusted_id if transport == "trusted-fifo" else None
        if client.trusted_responder_id != expected_id:
            raise SnapshotError("FifoClient does not match the selected SSOT transport")
    _validate_numeric_settings(config)
    if config["allow_network_cmd"] is not False:
        raise SnapshotError("network command interface is forbidden")
    reject_network_command(Path(config["retroarch_config"]))
    root = Path(config["snapshot_dir"])
    try:
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        root_fd = os.open(root, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0))
    except OSError as exc:
        raise SnapshotError(f"snapshot directory is unavailable or unsafe: {exc}") from exc
    try:
        root_stat = os.fstat(root_fd)
        if (not stat.S_ISDIR(root_stat.st_mode) or root_stat.st_uid != os.getuid()
                or root_stat.st_mode & 0o077):
            raise SnapshotError("snapshot root must be a private directory owned by the current account")
        lock_fd = os.open(".snapshot.lock", os.O_RDWR | os.O_CREAT | os.O_NONBLOCK | getattr(os, "O_NOFOLLOW", 0), 0o600, dir_fd=root_fd)
        try:
            lock_stat = os.fstat(lock_fd)
            if not stat.S_ISREG(lock_stat.st_mode) or lock_stat.st_uid != os.getuid() or lock_stat.st_mode & 0o077:
                raise SnapshotError("snapshot operation lock is not a regular file")
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as exc:
                raise SnapshotError("snapshot operation already in progress") from exc
            game_id, core, source, session_id = _active_status(client, config)
            _ensure_state_store_separate(source, root)
            ready_game, ready_core, ready_source, ready_session = _active_status(client, config)
            if (ready_game != game_id or ready_core.lower() != core.lower() or ready_source != source
                    or (session_id is not None and ready_session != session_id)):
                raise SnapshotError("content or trusted session changed before state save")
            try:
                previous = source.lstat()
            except FileNotFoundError:
                previous = None
            if previous is not None and (not stat.S_ISREG(previous.st_mode) or previous.st_uid != os.getuid()):
                raise SnapshotError("RetroArch state path is not a regular file owned by the current account")
            save_command = f"STATE save {config['auto_slot']}"
            _require_command_success(client.request(save_command), save_command)
            # Re-query after the save so the core did not switch during serialization.
            after_game, after_core, after_source, after_session = _active_status(client, config)
            if (after_game != game_id or after_core.lower() != core.lower() or after_source != source
                    or (session_id is not None and after_session != session_id)):
                raise SnapshotError("content changed during save-state operation")
            try:
                current = source.lstat()
            except OSError as exc:
                raise SnapshotError(f"fresh state file is unavailable: {exc}") from exc
            if (not stat.S_ISREG(current.st_mode) or current.st_uid != os.getuid() or (previous is not None and
                    (previous.st_dev, previous.st_ino, previous.st_size, previous.st_mtime_ns) ==
                    (current.st_dev, current.st_ino, current.st_size, current.st_mtime_ns))):
                raise SnapshotError("RetroArch state file is stale after save-state command")
            if isinstance(client, FifoClient):
                client._raise_if_cancelled()
            timestamp = int(time.time()) if now is None else int(now)
            target_name = f"snap-{timestamp}.state"
            try:
                os.mkdir(game_id, 0o700, dir_fd=root_fd)
            except FileExistsError:
                pass
            try:
                game_fd = os.open(game_id, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0), dir_fd=root_fd)
            except OSError as exc:
                raise SnapshotError(f"game snapshot directory is unsafe: {exc}") from exc
            try:
                game_stat = os.fstat(game_fd)
                if (not stat.S_ISDIR(game_stat.st_mode) or game_stat.st_uid != os.getuid()
                        or game_stat.st_mode & 0o077):
                    raise SnapshotError("game snapshot directory must be private to the current account")
                _durable_publish_at(source, game_fd, target_name)
                _retain_at(game_fd, config["max_snapshots"], target_name)
            finally:
                os.close(game_fd)
            return root / game_id / target_name
        except OSError as exc:
            raise SnapshotError(f"snapshot operation failed: {exc}") from exc
        finally:
            os.close(lock_fd)
    finally:
        os.close(root_fd)


def main() -> int:
    parser = argparse.ArgumentParser(description="RetroArch rolling savestate snapshot")
    parser.add_argument("--config", default="/usr/share/mios/mios.toml")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--once", action="store_true", help="capture one snapshot; caller schedules interval_s")
    mode.add_argument("--watch", action="store_true", help="snapshot every interval_s while content remains active")
    args = parser.parse_args()
    stop_event = threading.Event()

    def request_stop(_signum: int, _frame: Any) -> None:
        stop_event.set()

    old_handlers = {signum: signal.getsignal(signum) for signum in (signal.SIGINT, signal.SIGTERM)}
    for signum in old_handlers:
        signal.signal(signum, request_stop)
    try:
        config = load_config(Path(args.config))
        if not config["enabled"]:
            print("retroarch-savestate: disabled by SSOT", file=sys.stderr)
            return 0
        client = FifoClient(
            Path(config["stdin_fifo"]),
            Path(config["response_fifo"]),
            stop_event=stop_event,
                trusted_responder_id=(config["trusted_responder_id"]
                        if config["transport"] == "trusted-fifo" else None),
        )
        while not stop_event.is_set():
            try:
                path = capture(config, client)
            except SnapshotCancelled:
                return 0
            except ContentInactive:
                if not args.watch:
                    raise
                if _wait_or_cancel(stop_event, config["interval_s"]):
                    return 0
                continue
            print(path, flush=True)
            if not args.watch:
                break
            if _wait_or_cancel(stop_event, config["interval_s"]):
                return 0
        return 0
    except SnapshotError as exc:
        print(f"retroarch-savestate: {exc}", file=sys.stderr)
        return 1
    finally:
        for signum, handler in old_handlers.items():
            signal.signal(signum, handler)


if __name__ == "__main__":
    raise SystemExit(main())
