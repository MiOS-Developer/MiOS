#!/usr/bin/env python3
# AI-hint: Guards task_3479 (WS-DEDUP): each helper the dead-code audit found copied between libexec/tool scripts is defined once and every former copy-holder imports or sources it.
# AI-related: usr/lib/mios/mios_kb_common.py, usr/lib/mios/mios-envelope.sh, automation/lib/packages.sh, usr/lib/mios/mios_toml.py, usr/lib/mios/mios_db_login.py
"""Duplicate-helper test. MIOS_DEDUP_ROOT points it at a scratch copy (negative control)."""
from __future__ import annotations

import os
import re
import sys
import unittest

ROOT = os.environ.get("MIOS_DEDUP_ROOT") or os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCAN_DIRS = ("usr/libexec/mios", "usr/lib/mios", "automation", "tools")
SKIP_DIRS = {".git", "__pycache__", "node_modules", "target"}
HERE = os.path.basename(__file__)
LIBEXEC = "usr/libexec/mios/"


_CACHE = {}


def _read(rel):
    if rel in _CACHE:
        return _CACHE[rel]
    with open(os.path.join(ROOT, rel), encoding="utf-8", errors="replace") as fh:
        _CACHE[rel] = fh.read()
        return _CACHE[rel]


def _files():
    for d in SCAN_DIRS:
        for base, dirs, names in os.walk(os.path.join(ROOT, d)):
            dirs[:] = [x for x in dirs if x not in SKIP_DIRS]
            for n in names:
                if n == HERE or n.endswith((".json", ".tsv", ".md", ".toml", ".pyc")):
                    continue
                p = os.path.join(base, n)
                if os.path.isfile(p) and os.path.getsize(p) < 2_000_000:
                    yield os.path.relpath(p, ROOT)


def _defs(name):
    """Files defining `name` as a python def or a bash function."""
    pat = re.compile(r"^\s*(?:def\s+%s\s*\(|(?:function\s+)?%s\s*\(\)\s*\{)" % (re.escape(name), re.escape(name)), re.M)
    hits = []
    for rel in _files():
        try:
            if pat.search(_read(rel)):
                hits.append(rel)
        except OSError:
            pass
    return hits


class DuplicateHelpers(unittest.TestCase):
    def assertSingle(self, name, owner):
        self.assertEqual(_defs(name), [owner], f"{name} must be defined exactly once, in {owner}")

    def assertHolders(self, holders, needle, forbidden):
        for rel in holders:
            body = _read(rel)
            self.assertIn(needle, body, f"{rel} must import/source {needle!r}")
            for fn in forbidden:
                self.assertEqual(
                    [], re.findall(r"^\s*(?:def\s+%s\s*\(|%s\s*\(\)\s*\{)" % (fn, fn), body, re.M),
                    f"{rel} still defines its own {fn}")

    def test_pg_config(self):
        self.assertEqual(_defs("get_pg_config"), [], "get_pg_config must come from mios_db_login.login, never be redefined")
        self.assertHolders(["usr/libexec/mios/materialize-config-toml.py", "usr/libexec/mios/seed-db-config.py"],
                           "from mios_db_login import login as get_pg_config", ["get_pg_config"])
        for rel in _files():
            if os.path.basename(rel) == "mios-lldap-seed":
                self.assertNotIn("def get_pg_config", _read(rel), rel)

    def test_kb_module(self):
        for name in ("kb_embed", "pg_rows", "admin_user_id", "extract_artifact_text", "load_finetune_cfg"):
            self.assertSingle(name, "usr/lib/mios/mios_kb_common.py")
        for rel, imp, old in (
            ("mios-knowledge-search", "kb_embed", "_kb_embed"),
            ("mios-skills", "pg_rows", "_pg_rows"),
            ("mios-knowledge-add", "admin_user_id", "_admin_user_id"),
            ("mios-a2a-delegate", "extract_artifact_text", "_extract_artifact_text"),
            ("mios-a2a-test", "extract_artifact_text", "extract_artifact_text"),
            ("mios-handoff", "extract_artifact_text", "_extract_artifact_text"),
            ("mios-finetune", "load_finetune_cfg", "load_cfg"),
        ):
            self.assertHolders([LIBEXEC + rel], f"from mios_kb_common import {imp}", [old])
        self.assertNotIn("range(", _read("usr/lib/mios/mios_kb_common.py").split("def kb_embed")[1].split("def pg_rows")[0].replace("range(attempts)", ""),
                         "no extra loops in the embed call")

    def test_no_literal_port_in_shared_module(self):
        body = _read("usr/lib/mios/mios_kb_common.py")
        self.assertNotRegex(body, r"\b(85\d\d|86\d\d|82\d\d)\b", "ports resolve from [ports], not literals (Law 7)")

    def test_bash_helpers(self):
        self.assertSingle("mios_toml_scalar", "automation/lib/packages.sh")
        self.assertSingle("mios_emit_envelope", "usr/lib/mios/mios-envelope.sh")
        for old in ("_emit_envelope", "_toml_get", "_read_mios_scalar", "_ws7_scalar"):
            holders = [h for h in _defs(old) if h in ("automation/77-composefs-verity.sh", "automation/lib/ws7-uki-fapolicyd-build.sh", LIBEXEC + "mios-flatpak", LIBEXEC + "mios-flatpak-init", LIBEXEC + "mios-winget")]
            self.assertEqual(holders, [], f"{old} copies must be gone: {holders}")
        self.assertHolders(["automation/77-composefs-verity.sh", "automation/lib/ws7-uki-fapolicyd-build.sh"],
                           "mios_toml_scalar", ["_read_mios_scalar", "_ws7_scalar"])
        self.assertHolders([LIBEXEC + "mios-flatpak", LIBEXEC + "mios-winget"], "mios_emit_envelope", ["_emit_envelope"])
        self.assertHolders([LIBEXEC + "mios-flatpak-init"], "mios-toml-get", ["_toml_get"])

    def test_port_keys(self):
        self.assertSingle("port_keys", "usr/lib/mios/mios_toml.py")
        for rel in ("tools/check-runtime.py", "tools/check-ssot.py"):
            self.assertIn("mios_toml.port_keys(", _read(rel), rel)
        self.assertNotIn('k != "stack_id"', _read("tools/check-runtime.py"))
        self.assertNotIn('k != "stack_id"', _read("tools/check-ssot.py"))

    def test_rls_owner_single_principal_path(self):
        kn = _read("usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py")
        body = kn.split("def _rls_owner", 1)[1].split("\ndef ", 1)[0]
        self.assertIn("_turn_tenant", body)
        self.assertNotIn("user_email", body, "_rls_owner must not re-read the env itself")
        self.assertIn("turn_tenant=_turn_tenant", _read("usr/lib/mios/agent-pipe/server.py"))


if __name__ == "__main__":
    unittest.main()
