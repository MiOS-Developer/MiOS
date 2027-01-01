# AI-hint: Redaction utilities for secrets and PII.
import json
import logging
import re
from typing import Any

API_KEY_PATTERNS = [
    re.compile(r"\b(sk-[a-zA-Z0-9_-]{32,})\b"),
    re.compile(r"\b(sk-ant-[a-zA-Z0-9_-]{32,})\b"),
    re.compile(r"\b(hf_[a-zA-Z0-9]{34,})\b"),
    re.compile(r"\b(ghp_[a-zA-Z0-9]{36,})\b"),
    re.compile(r"\b(Bearer\s+[a-zA-Z0-9-._~+/]+=*)\b", re.IGNORECASE),
]

EMAIL_PATTERN = re.compile(r"\b([a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,})\b")

# MIOS_* environment variable secrets / passwords
MIOS_SECRET_PATTERN = re.compile(r"\b(MIOS_[A-Z0-9_]*(?:PASS|SECRET|KEY|TOKEN|AUTH))\s*=\s*['\"]?([^'\"\s]+)['\"]?", re.IGNORECASE)

# Database connection URIs with embedded passwords (e.g. postgresql://user:pass@host:port/db)
URI_PASSWORD_PATTERN = re.compile(r"([a-zA-Z0-9+.-]+://[^:\s@]+:)([^@\s]+)(@[^\s]+)")

# Generic password/secret key-value assignments
KV_SECRET_PATTERN = re.compile(r"(?i)\b(api[_-]?key|secret|password|passwd|pass|token|passphrase|access[_-]?key)\s*([:=])\s*['\"]?(?!\[REDACTED)([^\s'\"]+)['\"]?")

def redact(text: str) -> tuple[str, bool]:
    """Sanitizes text by replacing secrets, PII, and MIOS_* variables with [REDACTED].
    Returns (redacted_text, is_redacted)."""
    if not isinstance(text, str) or not text:
        return text, False

    original = text
    redacted = False

    for pattern in API_KEY_PATTERNS:
        new_text, count = pattern.subn("[REDACTED_API_KEY]", text)
        if count > 0:
            text = new_text
            redacted = True

    # Before e-mail addresses: the end of a password and its host look like one, which would leave the rest readable.
    text, count = URI_PASSWORD_PATTERN.subn(r"\1[REDACTED_SECRET]\3", text)
    if count > 0:
        redacted = True

    text, count = EMAIL_PATTERN.subn("[REDACTED_EMAIL]", text)
    if count > 0:
        redacted = True

    text, count = MIOS_SECRET_PATTERN.subn(r"\1=[REDACTED_SECRET]", text)
    if count > 0:
        redacted = True

    text, count = KV_SECRET_PATTERN.subn(r"\1\2[REDACTED_SECRET]", text)
    if count > 0:
        redacted = True

    return text, redacted


def redact_value(value: Any) -> Any:
    """Redact every string inside a JSON-shaped value. Strings holding a JSON object or
    array are redacted inside and written back, so the result still parses."""
    if isinstance(value, dict):
        return {k: redact_value(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return type(value)([redact_value(v) for v in value])
    if not isinstance(value, str):
        return value
    if value.lstrip()[:1] in ("{", "["):
        try:
            data = json.loads(value)
        except ValueError:
            return redact(value)[0]
        clean = redact_value(data)
        return value if clean == data else json.dumps(clean, default=str)
    return redact(value)[0]


class RedactingLogFilter(logging.Filter):
    """Logging filter that redacts API keys, tokens, emails, and passwords before emit. It works
    on the finished line, because a redacted "token=%s" template has no placeholder left."""

    def filter(self, record: logging.LogRecord) -> bool:
        try:
            message = record.getMessage()
        except Exception:  # noqa: BLE001 -- a bad log call still gets its line out
            message = f"{record.msg} {record.args}"
        record.msg, record.args = redact(message)[0], None

        if getattr(record, "exc_info", None):
            try:
                import traceback
                exc_str = "".join(traceback.format_exception(*record.exc_info))
                record.exc_text, _ = redact(exc_str)
            except Exception:
                pass
        elif getattr(record, "exc_text", None) and isinstance(record.exc_text, str):
            record.exc_text, _ = redact(record.exc_text)

        return True


def redact_log_handlers() -> None:
    """Keep keys, passwords and e-mail addresses out of everything the root logger's
    handlers write. On the handlers, because a logger's own filter skips its children."""
    for handler in logging.getLogger().handlers:
        if not any(isinstance(f, RedactingLogFilter) for f in handler.filters):
            handler.addFilter(RedactingLogFilter())
