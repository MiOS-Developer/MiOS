#!/usr/bin/env python3
# AI-hint: Offline assert-script: every writer of a tainting tool_call row (MCP tool, DAG node, DCI dissent, /v1/dispatch) puts the row in its session for both stores, so the firewall finds the taint.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/dbwrite.py, usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec.py, usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py, usr/lib/mios/agent-pipe/mios_pipe/routing/dci.py, usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py
"""A web page that taints a session must taint it in PostgreSQL too.

_session_is_tainted asks PostgreSQL for `tool_call.session_id`, and the row reaches PostgreSQL only through the
mirror of _db_create, which knows the row's own fields. Run: python3 test_mios_taint_rows.py"""
import asyncio
import sys

import mios_dag_exec
import mios_dci
import mios_toolexec

_fails = 0


def check(name, cond, detail=""):
    global _fails
    _fails += not cond
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))


class Capture:
    """Stands in for _db_create / _db_post / _db_fire and keeps what they were given."""

    def __init__(self):
        self.rows, self.sql = [], []

    def create(self, table, fields, now_fields=()):
        self.rows.append((table, dict(fields)))
        return f"CREATE {table} SET x = 1;"

    def post(self, sql, **_kw):
        self.sql.append(sql)

        async def done():
            return None
        return done()

    @staticmethod
    def fire(coro):
        if asyncio.iscoroutine(coro):
            coro.close()

    def tool_call(self):
        rows = [fields for table, fields in self.rows if table == "tool_call"]
        return rows[-1] if rows else {}


def in_session(label, cap, session):
    row = cap.tool_call()
    check(f"{label}: the row PostgreSQL gets carries the session", row.get("session_id") == session, repr(row))
    check(f"{label}: SurrealDB links the row to the session", any(s.endswith(f", session = {session};") for s in cap.sql),
          repr(cap.sql))


def t_mcp_tool_call():
    cap = Capture()
    saved = (mios_toolexec._db_create, mios_toolexec._db_post, mios_toolexec._db_fire,
             mios_toolexec._classify_verb_taint, mios_toolexec._sanitize_tool_text)
    mios_toolexec._db_create, mios_toolexec._db_post, mios_toolexec._db_fire = cap.create, cap.post, cap.fire
    mios_toolexec._classify_verb_taint = lambda tool, args: (True, "untrusted_web:browser_navigate")
    mios_toolexec._sanitize_tool_text = lambda text: text
    try:
        mios_toolexec._record_mcp_tool_call("browser_navigate", {"url": "https://x.test"}, True, "page", "openwebui:chat-7")
        in_session("MCP tool", cap, "openwebui:chat-7")
        cap.rows.clear(), cap.sql.clear()
        mios_toolexec._record_mcp_tool_call("browser_navigate", {}, True, "page", "chat-1; REMOVE TABLE tool_call")
        check("MCP tool: a session id that is no conversation key is never spliced into the statement",
              not any("REMOVE" in s for s in cap.sql), repr(cap.sql))
        check("MCP tool: PostgreSQL still gets it, as a value", cap.tool_call().get("session_id") == "chat-1; REMOVE TABLE tool_call")
    finally:
        (mios_toolexec._db_create, mios_toolexec._db_post, mios_toolexec._db_fire,
         mios_toolexec._classify_verb_taint, mios_toolexec._sanitize_tool_text) = saved


def t_dag_node():
    cap = Capture()
    saved = (mios_dag_exec._db_create, mios_dag_exec._db_post, mios_dag_exec._db_fire, mios_dag_exec._sanitize_tool_text)
    mios_dag_exec._db_create, mios_dag_exec._db_post, mios_dag_exec._db_fire = cap.create, cap.post, cap.fire
    mios_dag_exec._sanitize_tool_text = lambda text: text
    try:
        mios_dag_exec._record_dag_node_row({"tool": "fetch_page", "args": {"url": "https://x.test"}, "output": "page",
                                            "success": True, "tainted": True, "taint_reason": "external"}, "chat-2")
        in_session("DAG node", cap, "chat-2")
    finally:
        mios_dag_exec._db_create, mios_dag_exec._db_post, mios_dag_exec._db_fire, mios_dag_exec._sanitize_tool_text = saved


def t_dci_dissent():
    cap = Capture()

    async def critic(user_text, envelope, *, session_id=None):
        return {"act": "challenge", "confidence": 0.95, "content": "weak evidence"}

    async def flow(user_text, envelope, *, session_id=None, r_max=None):
        return {"dissents": [{"act": "challenge"}], "rounds_used": 2}

    saved = (mios_dci._db_create, mios_dci._db_post, mios_dci._db_fire, mios_dci.dci_critic_pass, mios_dci.run_dci_flow,
             mios_dci.DCI_ENABLED, mios_dci.DCI_FLOW_ENABLED)
    mios_dci._db_create, mios_dci._db_post, mios_dci._db_fire = cap.create, cap.post, cap.fire
    mios_dci.dci_critic_pass, mios_dci.run_dci_flow = critic, flow
    mios_dci.DCI_ENABLED = mios_dci.DCI_FLOW_ENABLED = True
    try:
        asyncio.run(mios_dci.critic_then_maybe_flow("decide", {}, session_id="chat-3"))
        in_session("DCI dissent", cap, "chat-3")
    finally:
        (mios_dci._db_create, mios_dci._db_post, mios_dci._db_fire, mios_dci.dci_critic_pass, mios_dci.run_dci_flow,
         mios_dci.DCI_ENABLED, mios_dci.DCI_FLOW_ENABLED) = saved


if __name__ == "__main__":
    t_mcp_tool_call()
    t_dag_node()
    t_dci_dissent()
    print(f"{_fails} failure(s)")
    sys.exit(1 if _fails else 0)
