#!/usr/bin/env python3
# AI-hint: task 1717 -- pydantic v2 typed models + config.load_typed() over the shipped mios.toml.
import copy
import importlib.util
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIB = os.path.join(ROOT, "usr/lib/mios")
VENDOR = os.path.join(ROOT, "usr/share/mios/mios.toml")
sys.path.insert(0, LIB)
os.environ["MIOS_VENDOR_TOML"] = VENDOR
os.environ["MIOS_HOST_TOML"] = "/nonexistent/mios.toml"
os.environ["MIOS_USER_TOML"] = "/nonexistent/user.toml"


def _raw():
    import tomllib
    with open(VENDOR, "rb") as fh:
        return tomllib.load(fh)


class TypedModels(unittest.TestCase):
    def test_shipped_toml_round_trips(self):
        from mios_tools import config
        cfg = config.from_dict(_raw())
        self.assertIsInstance(cfg.ports.port("agent_pipe"), int)
        self.assertRegex(cfg.colors.as_dict()["bg"], r"^#[0-9A-Fa-f]{6}$")
        self.assertEqual(cfg.security.sigstore.policy_mode, "insecureAcceptAnything")
        self.assertTrue(cfg.security.nohc_allowlist.exempt_files)
        self.assertIsInstance(cfg.ai.vllm.gpu_util, float)
        self.assertIsInstance(cfg.migration.use_compiled_ainode, bool)
        self.assertIn("adr", cfg.templates)

    def test_covers_six_sections(self):
        from mios_tools.models import MiosConfig
        self.assertGreaterEqual(len(MiosConfig.model_fields), 6)

    def test_malformed_fixtures_raise(self):
        from pydantic import ValidationError
        from mios_tools import config
        base = _raw()
        cases = {
            "port as string": ("ports", "agent_pipe", "8700"),
            "port out of range": ("ports", "agent_pipe", 70000),
            "bad colour": ("colors", "bg", "red"),
            "bad policy_mode": (("security", "sigstore"), "policy_mode", "insecureAcceptEverything"),
            "gpu_util type": (("ai", "vllm"), "gpu_util", "high"),
            "migration flag type": ("migration", "use_compiled_ainode", "yes"),
        }
        for name, (path, key, bad) in cases.items():
            data = copy.deepcopy(base)
            node = data
            for p in (path if isinstance(path, tuple) else (path,)):
                node = node[p]
            node[key] = bad
            with self.subTest(name), self.assertRaises(ValidationError):
                config.from_dict(data)

    def test_unknown_migration_key_and_missing_section_raise(self):
        from pydantic import ValidationError
        from mios_tools import config
        data = _raw()
        data["migration"]["use_rust_resolvr_shell"] = True  # typo'd key
        with self.assertRaises(ValidationError):
            config.from_dict(data)
        data = _raw()
        del data["ports"]
        with self.assertRaises(ValidationError):
            config.from_dict(data)

    def test_load_typed_reads_layers(self):
        from mios_tools import config
        self.assertEqual(config.load_typed().ports.port("pgvector"), _raw()["ports"]["pgvector"])


class Consumers(unittest.TestCase):
    def test_seed_db_config_uses_typed_accessor(self):
        spec = importlib.util.spec_from_file_location(
            "seed_db_config", os.path.join(ROOT, "usr/libexec/mios/seed-db-config.py"))
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        data = {"security": {"secret_keys": {"keys": ["MIOS_X_TOKEN"]}}, "x": {"token": "s", "x_token": "t"}}
        self.assertEqual(mod.secret_paths({}), set())
        self.assertIsInstance(mod.secret_paths(data), set)
        from pydantic import ValidationError
        with self.assertRaises(ValidationError):
            mod.secret_paths({"security": {"secret_keys": {"keys": "not-a-list"}}})

    def test_typed_ports_rejects_bad_table(self):
        from pydantic import ValidationError
        from mios_tools import config
        self.assertEqual(config.typed_ports({}), {})
        with self.assertRaises(ValidationError):
            config.typed_ports({"ports": {"stack_id": 0, "pgvector": "8600"}})
        self.assertEqual(config.typed_ports(_raw())["pgvector"], _raw()["ports"]["pgvector"])

    def test_db_scripts_no_raw_ports_get(self):
        for rel in ("usr/libexec/mios/db/mios-db-migrate.py", "usr/libexec/mios/db/mios-pgvector-optimize.py"):
            with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
                self.assertIn("typed_ports(", fh.read(), rel)


if __name__ == "__main__":
    unittest.main()
