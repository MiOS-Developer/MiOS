#!/usr/bin/env python3
# AI-hint: Offline assert-script for the owner's answer of 5 December 02:00: per-person rules come from the MiOS accounts. The owner may do everything, a new person chat and search, a person with [users.<name>] rules those rules, one declared there without rules chat and search.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/policy.py, usr/lib/mios/agent-pipe/mios_pipe/access/pdp.py, usr/share/mios/mios.toml
"""Run: python3 test_mios_people_rules.py (exit 0 = pass). Nothing is read from a live machine: the mios.toml sections
are given here, and the person is what Open WebUI names in its X-OpenWebUI-User-* headers."""
import contextvars
import sys

import mios_policy
from mios_pipe.access import policy

_fails = 0


def check(name, cond, detail=""):
    global _fails
    _fails += not cond
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))


SECTIONS = {
    "identity": {"username": "user", "email": "mios@localhost"},
    "owui": {"accounts": {"email_domain": "localhost"}},
    "accounts": {"new_person": {"allowed_verbs": ["web_search", "fetch_page"], "max_permission": "read",
                                "catalog_only": True}},
    "users": {"ana": {"allowed_verbs": ["web_search", "create_file"]},
              "user": {"denied_verbs": ["create_file"]},        # the owner's entry: ignored, the owner may do everything
              # A person declared in mios.toml (SSOT ADDS USERS) with no rule of their own.
              "gaboo": {"display": "Gaboo", "uid": 2000, "admin": False, "machines": ["*"], "os": ["linux", "windows"]}},
}
CATALOG = {"web_search": {"permission": "read"}, "fetch_page": {"permission": "read"},
           "create_file": {"permission": "write"}, "powershell_run": {"permission": "interactive"}}
TOOLS = [{"function": {"name": n}} for n in ("web_search", "fetch_page", "create_file", "powershell_run",
                                             "mcp_browser_navigate")]
person = contextvars.ContextVar("client_env", default=None)
mios_policy.configure(verb_catalog=CATALOG, client_env_var=person, dispatch_agent_var=contextvars.ContextVar("a", default=""))
policy._toml_section = lambda name: SECTIONS.get(name, {})


def tools_for(email, name=""):
    person.set({"user_email": email, "user_name": name})
    return [t["function"]["name"] for t in policy._user_rbac_filter(TOOLS)]


def refused(email, verb):
    person.set({"user_email": email, "user_name": ""})
    return policy._dispatch_pdp_reason(verb)


everything = [t["function"]["name"] for t in TOOLS]
check("the owner (user@localhost) may use every tool", tools_for("user@localhost", "kabu") == everything,
      repr(tools_for("user@localhost", "kabu")))
check("the owner's account from before ([identity].email) may too", tools_for("mios@localhost") == everything)
check("a [users.<owner>] entry takes nothing from the owner", refused("user@localhost", "create_file") is None)
check("a new person may chat and search only", tools_for("bea@localhost") == ["web_search", "fetch_page"],
      repr(tools_for("bea@localhost")))
check("a new person's call of another verb is refused at dispatch",
      "not permitted" in str(refused("bea@localhost", "create_file")), repr(refused("bea@localhost", "create_file")))
check("a new person gets no tool outside the catalogue", "mcp_browser_navigate" not in tools_for("bea@localhost"))
check("a person with [users.<name>] gets those rules", tools_for("ana@localhost") == ["web_search", "create_file",
                                                                                  "mcp_browser_navigate"],
      repr(tools_for("ana@localhost")))
check("a person cannot take another person's rules by a display name",
      tools_for("bea@localhost", "ana") == ["web_search", "fetch_page"], repr(tools_for("bea@localhost", "ana")))
check("nor the owner's", tools_for("bea@localhost", "user") == ["web_search", "fetch_page"])
check("a principal no MiOS account stands behind keeps the old behaviour", tools_for("", "somebody") == everything)
check("a person declared in mios.toml without rules of their own may chat and search only",
      tools_for("gaboo@localhost") == ["web_search", "fetch_page"], repr(tools_for("gaboo@localhost")))
check("and their call of another verb is refused at dispatch",
      "not permitted" in str(refused("gaboo@localhost", "create_file")), repr(refused("gaboo@localhost", "create_file")))

SECTIONS["accounts"] = {}
check("without [accounts].new_person a new person may use no tool at all", tools_for("bea@localhost") == [],
      repr(tools_for("bea@localhost")))

print(f"{_fails} failure(s)")
sys.exit(1 if _fails else 0)
