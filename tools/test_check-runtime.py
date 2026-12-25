#!/usr/bin/env python3
# AI-hint: Tests for tools/check-runtime.py -- the COMPAT_ALIAS table the resolver twins are compared on, its interpreter and each way an entry can be malformed.
# AI-doc: usr/share/doc/mios/manual/tools.md
# AI-related: tools/check-runtime.py, usr/lib/mios/mios_toml.py
"""Sibling tests for the resolver twin gate."""
from __future__ import annotations

import importlib.util
import os
import sys
import unittest

tca__ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
os.environ["MIOS_RESOLVER_NATIVE"] = "0"
sys.path.insert(0, os.path.join(tca__ROOT, "usr/lib/mios"))
import mios_toml as tca_RESOLVER  # noqa: E402  -- needs the path and tier above

tca__spec = importlib.util.spec_from_file_location(
    "check_runtime", os.path.join(tca__ROOT, "tools", "check-runtime.py"))
tca_MOD = importlib.util.module_from_spec(tca__spec)
tca__spec.loader.exec_module(tca_MOD)

tca_P = "MIOS" + "_"


class tca_TestCompatAlias(unittest.TestCase):
    """The COMPAT-ALIAS table: its interpreter and its structural gate.

    Names are spelled tca_P + "..." because the names registry counts a whole legacy
    name in a tracked .py file as a consumer.
    """

    def setUp(self):
        self.saved = (tca_RESOLVER.COMPAT_ALIAS, tca_RESOLVER.COMPAT_ALIAS_EXACT)

    def tearDown(self):
        tca_RESOLVER.COMPAT_ALIAS, tca_RESOLVER.COMPAT_ALIAS_EXACT = self.saved

    def test_the_shipped_table_is_sound(self):
        self.assertEqual(tca_MOD.ca_table_errors(tca_RESOLVER), [])

    def test_every_lookup_step_of_a_rule_is_exercised(self):
        aliases = tca_RESOLVER.get_aliases
        for path, expected in (
            ("identity.username", [tca_P + "USER", tca_P + "DEFAULT_USER"]),            # exact path
            ("ai.vllm.v1_engine", [tca_P + "VLLM_USE_V1"]),                          # keys
            ("ai.vllm.gpu-memory.util", [tca_P + "VLLM_GPU_MEMORY_UTIL"]),           # default, folded
            ("ai.endpoint", [tca_P + "AI_ENDPOINT", tca_P + "ENDPOINT"]),               # two names from one key
            ("ai.opencode_model", [tca_P + "OPENCODE_MODEL"]),                       # starts
            ("ai.temperature", []),                                               # empty default
            ("image.sidecars.forge", [tca_P + "FORGE_IMAGE", tca_P + "FORGE_VERSION"]),
            ("image.sidecars.k3s_version", [tca_P + "K3S_VERSION"]),                 # ends
            ("ports.guacamole_web", [tca_P + "PORT_GUACAMOLE", tca_P + "GUACAMOLE_PORT"]),
            ("ports.forge_http", [tca_P + "PORT_FORGE_HTTP", tca_P + "FORGE_HTTP_PORT"]),
            ("ports.ssh", []),                                                    # not in alias-derivation.tsv
            ("ports.categories.ai.base", []),                                     # earlier rule wins
            ("routing.launch_timeout", [tca_P + "LAUNCH_TIMEOUT"]),
            ("routing.domains.code", [tca_P + "ROUTING_DOMAINS_CODE"]),              # unless
            ("services.webtools.cdp_url", [tca_P + "CRAWL_CDP_URL"]),                # groups
            ("services.webtools.other", []),
            ("services.forge.image", []),
            ("services.forge.http_port", [tca_P + "FORGE_HTTP_PORT"]),
            ("services.open-webui.port", [tca_P + "OPEN_WEBUI_PORT"]),
            ("services.orphan", []),                                              # leaf under [services]
            ("offline.backup_dir", [tca_P + "PG_BACKUP_DIR", tca_P + "OFFLINE_BACKUP_DIR"]),
            ("offline.backup.dir", [tca_P + "PG_BACKUP_DIR", tca_P + "OFFLINE_BACKUP_DIR"]),
            ("offline.backups", []),                                              # need
            ("paths.mios_toml", [tca_P + "TOML"]),
            ("paths.mios-toml", [tca_P + "MIOS_TOML"]),                              # fold "" keeps the dash apart
            ("units.var-lib-nfs-rpc_pipefs.mount", [tca_P + "UNIT_VAR_LIB_NFS_RPC_PIPEFS_MOUNT"]),
            ("no.such.section", []),
        ):
            self.assertEqual(aliases(path), expected, path)

    def test_an_unreachable_rule_fails(self):
        tca_RESOLVER.COMPAT_ALIAS = self.saved[0] + ({"prefix": ("converge.",), "default": ()},)
        errors = tca_MOD.ca_table_errors(tca_RESOLVER)
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("unreachable", errors[0])

    def test_the_rule_an_unless_leaves_open_is_reachable(self):
        tca_RESOLVER.COMPAT_ALIAS = (
            {"prefix": ("a.",), "unless": ("a.b.",), "default": ()},
            {"prefix": ("a.b.",), "default": ()},
            {"prefix": ("c",), "need": "_.", "default": ()},
            {"prefix": ("cd.",), "default": ()},
        )
        self.assertEqual(tca_MOD.ca_table_errors(tca_RESOLVER), [])

    def test_a_key_the_fold_can_never_produce_fails(self):
        for key in ("lower", "A.B", "A-B"):
            tca_RESOLVER.COMPAT_ALIAS = ({"prefix": ("x.",), "default": (), "keys": {key: (tca_P + "X",)}},)
            self.assertTrue(tca_MOD.ca_table_errors(tca_RESOLVER), key)
        tca_RESOLVER.COMPAT_ALIAS = ({"prefix": ("x.",), "fold": "", "default": (), "keys": {"A.B": (tca_P + "X",)}},)
        self.assertEqual(tca_MOD.ca_table_errors(tca_RESOLVER), [])

    def test_a_name_that_is_not_a_template_fails(self):
        for rule in ({"prefix": ("x.",), "default": ("X_{}",)},
                     {"prefix": ("x.",), "default": (tca_P + "{group}_{}",)},
                     {"prefix": ("x.",), "default": tca_P + "X"},
                     {"prefix": ("x.",), "default": (), "typo": 1},
                     {"prefix": ("x.",)}):
            tca_RESOLVER.COMPAT_ALIAS = (rule,)
            self.assertTrue(tca_MOD.ca_table_errors(tca_RESOLVER), rule)
        tca_RESOLVER.COMPAT_ALIAS, tca_RESOLVER.COMPAT_ALIAS_EXACT = (), {"a.b": ("mios_lower",)}
        self.assertTrue(tca_MOD.ca_table_errors(tca_RESOLVER))


if __name__ == "__main__":
    unittest.main()
