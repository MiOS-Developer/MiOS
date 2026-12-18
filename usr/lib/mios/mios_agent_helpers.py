# AI-hint: The one copy of the helpers the libexec agent tools used to carry each their own: pgvector row fetch, OWUI admin user id, A2A artifact text, embedding call, finetune config.
# AI-related: usr/lib/mios/mios_toml.py, usr/lib/mios/mios_db_login.py, usr/libexec/mios/mios-skills, usr/libexec/mios/mios-viking, usr/libexec/mios/mios-knowledge-search, usr/libexec/mios/mios-knowledge-add, usr/libexec/mios/mios-a2a-delegate, usr/libexec/mios/mios-handoff, usr/libexec/mios/mios-finetune, tests/test-task-3479-shared-helper-per-duplicated.py
# AI-functions: pg_rows, admin_user_id, extract_artifact_text, kb_embed, finetune_cfg
"""Shared helpers for the libexec agent tools (task_3479).

Every default resolves from the layered mios.toml (Law 7): the embedding lane's
port comes from [ports].llm_light through mios_toml, not from a literal here."""
from __future__ import annotations

import json
import os
import subprocess
import time
import urllib.request

import mios_toml

VENDOR_TOML = "/usr/share/mios/mios.toml"
ETC_TOML = "/etc/mios/mios.toml"
USER_TOML = os.path.expanduser("~/.config/mios/mios.toml")


def pg_rows(inner_sql: str, params: "list | None" = None, db_bin: str | None = None,
            timeout: int = 15) -> list:
    """Rows as list[dict] from pgvector via `mios-db --pg-json`. The inner SELECT
    carries $1..$n placeholders; values bind out-of-band. Degrade-open -> []."""
    db_bin = db_bin or os.environ.get("MIOS_DB_BIN", "/usr/libexec/mios/mios-db")
    try:
        env = {"sql": ("SELECT coalesce(json_agg(row_to_json(t)),'[]') "
                       f"FROM ({inner_sql}) t;"),
               "params": params or []}
        out = subprocess.run([db_bin, "--pg-json"], input=json.dumps(env),
                             capture_output=True, text=True, timeout=timeout).stdout.strip()
        return json.loads(out) if out else []
    except Exception:  # noqa: BLE001
        return []


def admin_user_id(conn) -> "str | None":
    """The Open WebUI admin user id (oldest admin row), or None."""
    row = conn.execute(
        "SELECT id FROM user WHERE role='admin' ORDER BY created_at LIMIT 1").fetchone()
    return row[0] if row else None


def extract_artifact_text(task: dict) -> str:
    """A2A spec: artifacts[].parts[].text is the peer's final answer; fall back
    to the last agent-role message's text."""
    def first_text(parts):
        for part in (parts or []):
            if isinstance(part, dict) and part.get("kind") == "text" and part.get("text"):
                return str(part["text"])
        return ""
    for art in (task.get("artifacts") or []):
        t = first_text(art.get("parts"))
        if t:
            return t
    for msg in reversed(task.get("history") or []):
        if isinstance(msg, dict) and str(msg.get("role")) == "agent":
            t = first_text(msg.get("parts"))
            if t:
                return t
    return ""


def _embed_endpoint() -> str:
    ep = os.environ.get("MIOS_RAG_EMBED_ENDPOINT")
    if not ep:
        port = os.environ.get("MIOS_PORTS_LLM_LIGHT") or mios_toml.resolved_export("MIOS_PORTS_LLM_LIGHT")
        ep = f"http://localhost:{port}"
    return ep.rstrip("/")


def kb_embed(text: str, attempts: int = 3) -> list:
    """One OpenAI-compatible /v1/embeddings call; [] when every attempt fails."""
    base = _embed_endpoint()
    base = base if base.endswith("/v1") else base + "/v1"
    model = os.environ.get("MIOS_RAG_EMBED_MODEL", "nomic-embed-text")
    for _ in range(attempts):
        try:
            req = urllib.request.Request(
                f"{base}/embeddings",
                data=json.dumps({"model": model, "input": text[:4000]}).encode(),
                headers={"Content-Type": "application/json"})
            r = json.loads(urllib.request.urlopen(req, timeout=15).read())
            d = r.get("data") or []
            if d:
                return d[0].get("embedding") or []
            if r.get("embedding"):
                return r.get("embedding")
        except Exception:  # noqa: BLE001
            pass
        time.sleep(1)
    return []


def finetune_cfg(role: "str | None" = None) -> dict:
    """The [finetune] table (or [finetune.micro]) with MIOS_FINETUNE_[<ROLE>_]<KEY>
    env overrides and ${MIOS_*} references expanded."""
    cfg = mios_toml.load_merged(layers=[VENDOR_TOML, ETC_TOML, USER_TOML])
    if role == "micro" and isinstance(cfg.get("finetune", {}).get("micro"), dict):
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
    for k, v in list(ft.items()):
        if isinstance(v, str) and "${" in v:
            ft[k] = mios_toml.expand_refs(cfg, v)
    return ft
