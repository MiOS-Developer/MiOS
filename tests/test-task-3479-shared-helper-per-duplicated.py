#!/usr/bin/env python3
# AI-hint: task_3479 gate: each helper the audit found copied between libexec/tool scripts is defined once and every former copy-holder imports or sources it.
# AI-related: usr/lib/mios/mios_agent_helpers.py, usr/lib/mios/envelope.sh, automation/lib/mios-toml-scalar.sh, tools/mios_port_keys.py
"""One shared helper per duplicated function (task_3479). Stdlib only."""
import importlib.util
import os
import re
import sqlite3
import stat
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCAN = ("usr/libexec/mios", "usr/lib/mios", "automation", "tools")
SKIP_DIRS = {"__pycache__", "target", "node_modules"}

PY_COPIES = {            # helper name -> the scripts that used to define their own
    "_kb_embed": ["usr/libexec/mios/mios-knowledge-search"],
    "_pg_rows": ["usr/libexec/mios/mios-skills", "usr/libexec/mios/mios-viking"],
    "_admin_user_id": ["usr/libexec/mios/mios-knowledge-add",
                       "usr/libexec/mios/mios-owui-install-computer-use",
                       "usr/libexec/mios/mios-owui-apply-knowledge"],
    "_extract_artifact_text": ["usr/libexec/mios/mios-a2a-delegate", "usr/libexec/mios/mios-handoff",
                               "usr/libexec/mios/mios-a2a-test"],
    "load_cfg": ["usr/libexec/mios/mios-finetune", "usr/libexec/mios/mios-finetune-dataset"],
    "get_pg_config": ["usr/libexec/mios/seed-db-config.py",
                      "usr/libexec/mios/materialize-config-toml.py"],
    "su_port_keys": ["tools/check-runtime.py"],
    "pb_port_keys": ["tools/check-ssot.py"],
}
SH_COPIES = {            # bash helper name -> the scripts that used to define their own
    "_emit_envelope": ["usr/libexec/mios/mios-flatpak", "usr/libexec/mios/mios-winget"],
    "_toml_get": ["usr/libexec/mios/mios-flatpak-init"],
    "_read_mios_scalar": ["automation/77-composefs-verity.sh"],
    "_ws7_scalar": ["automation/lib/ws7-uki-fapolicyd-build.sh"],
}
# shared home -> (kind, name defined exactly once across SCAN)
SHARED = {"usr/lib/mios/mios_agent_helpers.py": ("py", ["pg_rows", "admin_user_id", "extract_artifact_text",
                                                         "kb_embed", "finetune_cfg"]),
          "usr/lib/mios/envelope.sh": ("sh", ["mios_emit_envelope"]),
          "automation/lib/mios-toml-scalar.sh": ("sh", ["mios_toml_scalar"]),
          "tools/mios_port_keys.py": ("py", ["port_keys"])}
IMPORT_MARK = {"usr/libexec/mios/mios-flatpak": "envelope.sh", "usr/libexec/mios/mios-winget": "envelope.sh",
               "usr/libexec/mios/mios-flatpak-init": "mios-toml-get",
               "automation/77-composefs-verity.sh": "mios-toml-scalar.sh",
               "automation/lib/ws7-uki-fapolicyd-build.sh": "mios-toml-scalar.sh",
               "tools/check-runtime.py": "mios_port_keys", "tools/check-ssot.py": "mios_port_keys",
               "usr/libexec/mios/seed-db-config.py": "mios_db_login",
               "usr/libexec/mios/materialize-config-toml.py": "mios_db_login"}


def read(rel, root=ROOT):
    with open(os.path.join(root, rel), encoding="utf-8", errors="replace") as f:
        return f.read()


def py_defs(text, name):
    return len(re.findall(r"^\s*(?:async\s+)?def\s+%s\s*\(" % re.escape(name), text, re.M))


def sh_defs(text, name):
    return len(re.findall(r"^\s*(?:function\s+)?%s\s*\(\)" % re.escape(name), text, re.M))


def count_all(name, kind, root=ROOT):
    """{relative file: definitions of NAME} over every file under SCAN."""
    hits = {}
    fn = py_defs if kind == "py" else sh_defs
    for top in SCAN:
        for dp, dns, fns in os.walk(os.path.join(root, top)):
            dns[:] = [d for d in dns if d not in SKIP_DIRS]
            for f in fns:
                p = os.path.join(dp, f)
                try:
                    if os.path.getsize(p) > 3_000_000:
                        continue
                    with open(p, encoding="utf-8", errors="strict") as fh:
                        t = fh.read()
                except (UnicodeDecodeError, OSError):
                    continue
                if kind == "py" and not (f.endswith(".py") or t.startswith("#!/usr/bin/env python")
                                         or t.startswith("#!/usr/bin/python")):
                    continue
                if kind == "sh" and not (f.endswith(".sh") or t.startswith("#!/bin/bash")
                                         or t.startswith("#!/usr/bin/env bash")):
                    continue
                n = fn(t, name)
                if n:
                    hits[os.path.relpath(p, root)] = n
    return hits


def audit(root=ROOT):
    """Problems found under ROOT; empty means every helper has one home."""
    bad = []
    for name, holders in PY_COPIES.items():
        for rel in holders:
            if py_defs(read(rel, root), name):
                bad.append(f"{rel}: defines its own {name}")
    for name, holders in SH_COPIES.items():
        for rel in holders:
            if sh_defs(read(rel, root), name):
                bad.append(f"{rel}: defines its own {name}")
    for rel, (kind, names) in SHARED.items():
        for name in names:
            hits = count_all(name, kind, root)
            if hits != {rel: 1}:
                bad.append(f"{name} must be defined exactly once in {rel}, found {hits}")
    for rel, mark in IMPORT_MARK.items():
        if mark not in read(rel, root):
            bad.append(f"{rel}: does not use {mark}")
    for name, holders in PY_COPIES.items():
        for rel in holders:
            if name in ("get_pg_config", "su_port_keys", "pb_port_keys"):
                continue
            if "mios_agent_helpers" not in read(rel, root):
                bad.append(f"{rel}: does not import mios_agent_helpers")
    kn = read("usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py", root)
    m = re.search(r"def _rls_owner\(.*?(?=^def )", kn, re.S | re.M)
    if not m or "_client_env_var" in m.group(0) or "_turn_tenant" not in m.group(0):
        bad.append("knowledge._rls_owner must take the principal from the injected _turn_tenant")
    if "turn_tenant=None" not in kn:
        bad.append("knowledge.configure must accept turn_tenant")
    return bad


class SharedHelpersTest(unittest.TestCase):
    def test_tree_has_one_home_per_helper(self):
        self.assertEqual(audit(), [])

    def test_no_literal_defaults_in_shared_module(self):
        t = read("usr/lib/mios/mios_agent_helpers.py")
        self.assertNotRegex(t, r"\b8500\b")
        login = read("usr/lib/mios/mios_db_login.py")
        self.assertNotRegex(login, r"\b8600\b")

    def test_behaviour(self):
        spec = importlib.util.spec_from_file_location(
            "mios_agent_helpers", os.path.join(ROOT, "usr/lib/mios/mios_agent_helpers.py"))
        sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios"))
        try:
            h = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(h)
        finally:
            sys.path.pop(0)
        task = {"artifacts": [{"parts": [{"kind": "text", "text": "answer"}]}]}
        self.assertEqual(h.extract_artifact_text(task), "answer")
        hist = {"history": [{"role": "user", "parts": [{"kind": "text", "text": "q"}]},
                            {"role": "agent", "parts": [{"kind": "text", "text": "fallback"}]}]}
        self.assertEqual(h.extract_artifact_text(hist), "fallback")
        self.assertEqual(h.extract_artifact_text({}), "")
        c = sqlite3.connect(":memory:")
        c.execute("CREATE TABLE user (id TEXT, role TEXT, created_at INT)")
        self.assertIsNone(h.admin_user_id(c))
        c.executemany("INSERT INTO user VALUES (?,?,?)", [("u2", "admin", 2), ("u1", "admin", 1), ("x", "user", 0)])
        self.assertEqual(h.admin_user_id(c), "u1")
        with tempfile.TemporaryDirectory() as d:
            fake = os.path.join(d, "mios-db")
            with open(fake, "w") as f:
                f.write("#!/bin/sh\ncat >/dev/null\necho '[{\"a\": 1}]'\n")
            os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR)
            self.assertEqual(h.pg_rows("SELECT 1", db_bin=fake), [{"a": 1}])
            self.assertEqual(h.pg_rows("SELECT 1", db_bin=os.path.join(d, "missing")), [])

    def test_negative_planted_copies_are_found(self):
        with tempfile.TemporaryDirectory() as d:
            for top in SCAN + ("usr/lib/mios/agent-pipe/mios_pipe/memory",):
                os.makedirs(os.path.join(d, top), exist_ok=True)
            import shutil
            for rel in list(IMPORT_MARK) + [r for v in PY_COPIES.values() for r in v] + list(SHARED) + \
                    ["usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py"]:
                dst = os.path.join(d, rel)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                if os.path.exists(os.path.join(ROOT, rel)):
                    shutil.copy(os.path.join(ROOT, rel), dst)
            for rel in {r for v in list(PY_COPIES.values()) + list(SH_COPIES.values()) for r in v}:
                dst = os.path.join(d, rel)
                if not os.path.exists(dst):
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    shutil.copy(os.path.join(ROOT, rel), dst)
            self.assertEqual(audit(d), [])
            plant = os.path.join(d, "usr/libexec/mios/seed-db-config.py")
            with open(plant, "a") as f:
                f.write("\ndef get_pg_config():\n    return {}\n")
            self.assertTrue(any("seed-db-config.py" in p and "get_pg_config" in p for p in audit(d)))
            shutil.copy(os.path.join(ROOT, "usr/libexec/mios/seed-db-config.py"), plant)
            plant = os.path.join(d, "usr/libexec/mios/mios-flatpak-init")
            with open(plant, "a") as f:
                f.write("\n_toml_get() { echo x; }\n")
            self.assertTrue(any("mios-flatpak-init" in p and "_toml_get" in p for p in audit(d)))
            shutil.copy(os.path.join(ROOT, "usr/libexec/mios/mios-flatpak-init"), plant)
            with open(os.path.join(d, "tools/mios_port_keys.py"), "a") as f:
                f.write("\ndef port_keys(data):\n    return set()\n")
            self.assertTrue(any("port_keys" in p for p in audit(d)))


if __name__ == "__main__":
    unittest.main()
