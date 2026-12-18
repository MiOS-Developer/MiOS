# AI-hint: The ONE implementation of helpers the knowledge/skills/A2A/finetune libexec tools each used to copy: embed call, PG row fetch, OWUI admin user id, A2A artifact text, finetune config (WS-DEDUP task_3479).
# AI-related: usr/libexec/mios/mios-knowledge-search, mios-skills, mios-knowledge-add, mios-a2a-delegate, mios-finetune, tools/test_dedup_helpers.py
"""Shared helpers for the usr/libexec/mios knowledge tools.

Every default resolves from mios.toml ([ports], [rag]) through mios_toml, with the
MIOS_* environment variables still taking precedence (Law 7: no literal port here).
"""
from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import time
import urllib.request

import mios_toml

MIOS_DB = "/usr/libexec/mios/mios-db"

VENDOR_TOML = "/usr/share/mios/mios.toml"
ETC_TOML = "/etc/mios/mios.toml"
USER_TOML = os.path.expanduser("~/.config/mios/mios.toml")


def _port(key: str) -> str:
    env = os.environ.get("MIOS_PORTS_" + key.upper())
    if env:
        return env
    return str(mios_toml.get("ports", key, default=""))


def embed_endpoint() -> str:
    """Embedding base URL: MIOS_RAG_EMBED_ENDPOINT, else the [ports].llm_light lane."""
    return (os.environ.get("MIOS_RAG_EMBED_ENDPOINT")
            or f"http://localhost:{_port('llm_light')}").rstrip("/")


def embed_model() -> str:
    return (os.environ.get("MIOS_RAG_EMBED_MODEL")
            or str(mios_toml.get("rag", "embed_model", default="nomic-embed-text")))


def kb_embed(text: str, attempts: int = 3, timeout: float = 15) -> list:
    """Embed `text` through the OpenAI-compatible /v1/embeddings surface; [] on failure."""
    ep = embed_endpoint()
    base = ep if ep.endswith("/v1") else ep + "/v1"
    for _ in range(attempts):
        try:
            payload = {"model": embed_model(), "input": text[:4000]}
            req = urllib.request.Request(
                f"{base}/embeddings",
                data=json.dumps(payload).encode(),
                headers={"Content-Type": "application/json"})
            r = json.loads(urllib.request.urlopen(req, timeout=timeout).read())
            d = r.get("data") or []
            if d:
                return d[0].get("embedding") or []
            if r.get("embedding"):
                return r.get("embedding")
        except Exception:  # noqa: BLE001
            pass
        time.sleep(1)
    return []


def pg_rows(sql_inner: str, params: list | None = None) -> list:
    """Read rows from pgvector as list[dict] via parameterized `mios-db --pg-json`.

    `sql_inner` is the inner SELECT with $1..$n placeholders; it is wrapped in json_agg
    inside the envelope so values bind out-of-band. Degrade-open -> []."""
    try:
        envelope = {
            "sql": ("SELECT coalesce(json_agg(row_to_json(t)),'[]') "
                    f"FROM ({sql_inner}) t;"),
            "params": params or [],
        }
        out = subprocess.run(
            [MIOS_DB, "--pg-json"], input=json.dumps(envelope),
            capture_output=True, text=True, timeout=15).stdout.strip()
        return json.loads(out) if out else []
    except Exception:  # noqa: BLE001
        return []


def admin_user_id(c: sqlite3.Connection) -> str | None:
    """First Open WebUI admin user id (oldest by created_at)."""
    row = c.execute(
        "SELECT id FROM user WHERE role='admin' ORDER BY created_at LIMIT 1"
    ).fetchone()
    return row[0] if row else None


def extract_artifact_text(task: dict) -> str:
    """A2A spec: artifacts[].parts[].text is the peer's final answer.
    Fallback: agent-role message text if no artifact."""
    for art in (task.get("artifacts") or []):
        for part in (art.get("parts") or []):
            if isinstance(part, dict) and part.get("kind") == "text":
                t = part.get("text")
                if t:
                    return str(t)
    for msg in reversed(task.get("history") or []):
        if isinstance(msg, dict) and str(msg.get("role")) == "agent":
            for part in (msg.get("parts") or []):
                if isinstance(part, dict) and part.get("kind") == "text":
                    t = part.get("text")
                    if t:
                        return str(t)
    return ""


def load_finetune_cfg(role: str | None = None) -> dict:
    """[finetune] (or [finetune.micro]) from the layered mios.toml, env-overridable."""
    cfg = mios_toml.load_merged(layers=[VENDOR_TOML, ETC_TOML, USER_TOML])
    if role and role == "micro" and isinstance(cfg.get("finetune", {}).get("micro"), dict):
        ft = dict(cfg["finetune"]["micro"])
    else:
        ft = dict(mios_toml.section(cfg, "finetune"))
    prefix = f"MIOS_FINETUNE_{role.upper()}_" if role and role != "refiner" else "MIOS_FINETUNE_"
    for k in list(ft.keys()):
        env = os.environ.get(prefix + k.upper())
        if env is not None:
            ft[k] = env
        elif not role or role == "refiner":
            env_generic = os.environ.get("MIOS_FINETUNE_" + k.upper())
            if env_generic is not None:
                ft[k] = env_generic
    return ft
