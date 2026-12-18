#!/usr/bin/env python3
# AI-hint: task_2145 -- cargo-vet is initialised for both Rust workspaces: every registry crate in Cargo.lock is exempted or audited, imports are declared, mios.toml carries the policy.
# AI-related: usr/share/mios/mios.toml, tools/native/supply-chain/config.toml, src/mios-rs/supply-chain/config.toml, Justfile
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKSPACES = ("tools/native", "src/mios-rs")
IMPORTS = {"mozilla", "google", "bytecode-alliance"}


def registry_crates(lock_text):
    out = set()
    for blk in lock_text.split("[[package]]")[1:]:
        if 'source = "registry' in blk:
            out.add((re.search(r'name = "(.*?)"', blk).group(1),
                     re.search(r'version = "(.*?)"', blk).group(1)))
    return out


def covered(cfg, audits):
    got = set()
    for tbl in (cfg.get("exemptions", {}), audits.get("audits", {})):
        for name, entries in tbl.items():
            for e in entries:
                v = e.get("version") or e.get("delta", "").split("->")[-1].strip()
                got.add((name, v))
    return got


def load(ws):
    d = ROOT / ws / "supply-chain"
    cfg = tomllib.loads((d / "config.toml").read_text())
    aud = tomllib.loads((d / "audits.toml").read_text())
    return cfg, aud


class CargoVet(unittest.TestCase):
    def test_both_workspaces_initialised(self):
        for ws in WORKSPACES:
            cfg, aud = load(ws)
            self.assertIn("cargo-vet", cfg)
            self.assertEqual(set(cfg["imports"]), IMPORTS, ws)
            self.assertIn("audits", aud)

    def test_every_locked_crate_is_covered(self):
        for ws in WORKSPACES:
            cfg, aud = load(ws)
            need = registry_crates((ROOT / ws / "Cargo.lock").read_text())
            self.assertTrue(need)
            self.assertEqual(need - covered(cfg, aud), set(), ws)

    def test_new_unaudited_crate_is_flagged(self):
        cfg, aud = load("tools/native")
        lock = (ROOT / "tools/native/Cargo.lock").read_text()
        lock += '\n[[package]]\nname = "evil-new-crate"\nversion = "9.9.9"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n'
        self.assertEqual(registry_crates(lock) - covered(cfg, aud), {("evil-new-crate", "9.9.9")})

    def test_mios_toml_policy_matches_files(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["supply_chain"]["cargo_vet"]
        self.assertEqual(tuple(t["workspaces"]), WORKSPACES)
        self.assertEqual(set(t["imports"]), IMPORTS)
        self.assertEqual(t["command"], "cargo vet --locked")

    def test_justfile_runs_vet_in_both(self):
        j = (ROOT / "Justfile").read_text()
        self.assertRegex(j, r"(?m)^vet:")
        for ws in WORKSPACES:
            self.assertIn(f"cd {ws} && cargo vet --locked", j)


if __name__ == "__main__":
    unittest.main()
