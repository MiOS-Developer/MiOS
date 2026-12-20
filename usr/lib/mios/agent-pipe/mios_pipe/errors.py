# AI-hint: Typed exception tree + spanned operator diagnostics for SSOT config failures (task_1749).
# AI-doc: usr/share/doc/mios/manual/kernel.md
"""MiosError tree (thiserror analogue) and a miette-style diagnostic renderer.

Spans are BYTE offsets into the UTF-8 source so a highlighter lands on the
right column even when the line holds multibyte text.
"""
from __future__ import annotations

import re
from typing import Optional, Tuple

Span = Tuple[int, int]


class MiosError(Exception):
    """Root of every typed MiOS failure."""


class MiosConfigError(MiosError):
    """A mios.toml value is malformed. Carries section/key/span so a gate can match it."""

    def __init__(self, message: str, *, section: str = "", key: str = "",
                 span: Optional[Span] = None, source: str = "", path: str = "",
                 help: str = ""):
        super().__init__(message)
        self.message, self.section, self.key = message, section, key
        self.span, self.source, self.path, self.help = span, source, path, help

    def __str__(self) -> str:
        return self.render()

    def render(self) -> str:
        return render_diagnostic(self)


class MiosVerbError(MiosError):
    """A MiOS-MCP verb failed or was called with bad arguments."""


class MiosDispatchError(MiosError):
    """Dispatch/routing could not complete a request."""


def locate_key(text: str, section: str, key: str) -> Optional[Span]:
    """Byte span of the value of `key` inside `[section]` in TOML `text`, or None."""
    sec = None
    pos = 0
    for line in text.splitlines(keepends=True):
        s = line.strip()
        m = re.match(r"^\[\s*([^\[\]]+?)\s*\]\s*(#.*)?$", s)
        if m:
            sec = m.group(1).replace(" ", "")
        elif sec == section:
            km = re.match(r"^(\s*)(\"?)" + re.escape(key) + r"\2\s*=\s*", line)
            if km:
                vstart = km.end()
                rest = line[vstart:].rstrip("\r\n")
                vm = re.match(r'"[^"]*"|\'[^\']*\'|[^#]*[^#\s]', rest)
                vlen = len(vm.group(0)) if vm else len(rest)
                b0 = len(text[:pos + vstart].encode("utf-8"))
                return (b0, b0 + len(rest[:vlen].encode("utf-8")))
        pos += len(line)
    return None


_SECRET_KEY_TOKENS = (
    "password", "passwd", "secret", "token", "api_key", "apikey",
    "auth_pass", "auth_key", "authkey", "private_key", "passphrase",
    "credential", "cookie",
)


def _is_secret_key(section: str, key: str) -> bool:
    leaf = (key or "").rsplit(".", 1)[-1].strip().lower()
    full = f"{section}.{key}".strip(".").lower()
    return any(tok in leaf or tok in full for tok in _SECRET_KEY_TOKENS)


def render_diagnostic(err: MiosConfigError) -> str:
    where = f"[{err.section}].{err.key}" if err.key else f"[{err.section}]"
    out = [f"error: {err.message}", f"  --> {err.path or 'mios.toml'} {where}"]
    if err.span and err.source is not None:
        raw = err.source.encode("utf-8")
        b0, b1 = err.span
        ls = raw.rfind(b"\n", 0, b0) + 1
        le = raw.find(b"\n", b1)
        le = len(raw) if le < 0 else le
        if _is_secret_key(err.section, err.key):
            prefix = raw[ls:b0].decode("utf-8", "replace")
            suffix = raw[b1:le].decode("utf-8", "replace")
            masked = '"<redacted>"'
            line = prefix + masked + suffix
            col = len(prefix)
            width = len(masked)
        else:
            line = raw[ls:le].decode("utf-8", "replace")
            col = len(raw[ls:b0].decode("utf-8", "replace"))
            width = max(1, len(raw[b0:b1].decode("utf-8", "replace")))
        lineno = raw.count(b"\n", 0, ls) + 1
        out += [f"  = span: bytes {b0}..{b1}, line {lineno}",
                f"{lineno:>4} | {line}", "     | " + " " * col + "^" * width]
    if err.help:
        out.append(f"  help: {err.help}")
    return "\n".join(out)
