# AI-hint: The tool groups of [routing.domains], with the database overlay of their members.
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

log = None


def configure(*, logger=None) -> None:
    global log
    if logger is not None:
        log = logger


def _load_routing_domains() -> tuple[dict, bool]:
    try:
        import mios_db_config
        rt = mios_db_config.section(None, "routing")
        enable = str(rt.get("router_enable", "false")).lower() in {"true", "1", "yes", "on"}
        domains: dict = {}
        for dom, cfg in (rt.get("domains") or {}).items():
            if isinstance(cfg, dict):
                domains[str(dom)] = {"desc": str(cfg.get("desc", "")),
                                     "verbs": [str(v) for v in (cfg.get("verbs") or [])]}
        try:
            import psycopg
            from psycopg.rows import dict_row
            from mios_pipe.memory.pg import dsn
            conn_str = dsn()
            with psycopg.connect(conn_str, connect_timeout=2) as conn:
                with conn.cursor(row_factory=dict_row) as cur:
                    cur.execute("SELECT domain, verb_name FROM domain_verb;")
                    db_domains = {}
                    for r in cur.fetchall():
                        db_domains.setdefault(r["domain"], []).append(r["verb_name"])
                    for dom, verbs in db_domains.items():
                        if dom in domains:
                            domains[dom]["verbs"] = verbs
                        else:
                            domains[dom] = {"desc": f"Database domain {dom}", "verbs": verbs}
        except Exception as db_err:
            if log is not None:
                log.debug("Database routing domains overlay failed (using TOML baseline): %s", db_err)

        return domains, enable
    except Exception as e:
        if log is not None:
            log.warning("routing domains load failed: %s", e)
        else:
            import sys
            print(f"routing domains load failed: {e}", file=sys.stderr)
        return {}, False
