#!/usr/bin/env python3
# AI-hint: task_2030 -- cargo-deny policy + [rust.supply_chain] SSOT for the projector workspaces.
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REMOVED_KEYS = ("vulnerability", "unlicensed", "notice")


def load(rel):
    with open(ROOT / rel, "rb") as f:
        return tomllib.load(f)


def problems(deny):
    out = []
    adv = deny.get("advisories", {})
    if adv.get("version") != 2:
        out.append("advisories.version != 2")
    out += [f"removed key advisories.{k}" for k in REMOVED_KEYS if k in adv]
    if "unlicensed" in deny.get("licenses", {}):
        out.append("removed key licenses.unlicensed")
    banned = {d.get("crate") for d in deny.get("bans", {}).get("deny", [])}
    if not {"openssl", "native-tls"} <= banned:
        out.append("openssl/native-tls not banned")
    if deny.get("sources", {}).get("unknown-git") != "deny":
        out.append("unknown-git not denied")
    lic = deny.get("licenses", {}).get("allow", [])
    if not lic or any("GPL" in x and "LGPL" not in x for x in lic):
        out.append("license allow-list missing or contains copyleft GPL")
    return out


class SupplyChain(unittest.TestCase):
    def test_deny_policy_is_current_schema(self):
        self.assertEqual(problems(load("src/mios-rs/deny.toml")), [])

    def test_negative_legacy_policy_is_rejected(self):
        legacy = {"advisories": {"vulnerability": "deny"}, "licenses": {"unlicensed": "deny", "allow": ["MIT"]}}
        p = problems(legacy)
        self.assertIn("removed key advisories.vulnerability", p)
        self.assertIn("openssl/native-tls not banned", p)
        self.assertIn("advisories.version != 2", p)

    def test_negative_gpl_allowlist_rejected(self):
        d = load("src/mios-rs/deny.toml")
        d["licenses"]["allow"].append("GPL-3.0-only")
        self.assertIn("license allow-list missing or contains copyleft GPL", problems(d))

    def test_ssot_lists_both_workspaces_with_lockfiles(self):
        sc = load("usr/share/mios/mios.toml")["rust"]["supply_chain"]
        self.assertEqual(sorted(sc["workspaces"]), ["src/mios-rs", "tools/native"])
        self.assertEqual(sc["commands"], ["cargo deny check", "cargo audit"])
        for ws in sc["workspaces"]:
            self.assertTrue((ROOT / ws / "Cargo.lock").is_file(), ws)
            self.assertTrue((ROOT / ws / sc["deny_policy"]).is_file(), ws)


def text(rel):
    return (ROOT / rel).read_text(encoding="utf-8")


def drift_gate_body(justfile):
    # The header may carry recipe dependencies (`drift-gate: agent-pipe-check`, task_1782).
    m = re.search(r"\ndrift-gate:[^\n]*\n", justfile)
    rest = justfile[m.end():] if m else ""
    return rest.split("\n\n", 1)[0] if rest else ""


def recipe_runs_both(justfile):
    _, _, rest = justfile.partition("\nsupply-chain:\n")
    body = rest.split("\n\n", 1)[0]
    return "cargo deny check" in body and "cargo audit" in body and "[rust.supply_chain]" in justfile


def diag_problems(src):
    out = []
    for needle in ("#[source_code]", "#[label", "NamedSource", "SourceSpan", "miette::Result"):
        if needle not in src:
            out.append(f"missing {needle}")
    return out


class Wiring(unittest.TestCase):
    def test_tools_native_policy_is_current_schema(self):
        self.assertEqual(problems(load("tools/native/deny.toml")), [])

    def test_drift_gate_runs_supply_chain(self):
        j = text("Justfile")
        self.assertIn("just supply-chain", drift_gate_body(j))
        self.assertTrue(recipe_runs_both(j))

    def test_negative_gate_without_step_rejected(self):
        self.assertNotIn("just supply-chain", drift_gate_body("\ndrift-gate:\n    @echo hi\n\nother:\n"))
        self.assertFalse(recipe_runs_both("\nsupply-chain:\n    @cargo deny check\n"))

    def test_spanned_diagnostics_registered(self):
        src = text("src/mios-rs/miosd/src/dotfiles/diagnostic.rs")
        self.assertEqual(diag_problems(src), [])
        self.assertIn("pub mod diagnostic;", text("src/mios-rs/miosd/src/dotfiles/mod.rs"))
        self.assertIn("miette", text("src/mios-rs/miosd/Cargo.toml"))
        self.assertIn("bad_hex_names_line_and_byte_span", src)

    def test_negative_plain_string_error_rejected(self):
        self.assertTrue(diag_problems("fn f() -> Result<(), String> { Err(\"bad\".into()) }"))

    def test_clippy_bans_unwrap_panic_on_projector_path(self):
        for rel in ("src/mios-rs/miosd/src/lib.rs", "src/mios-rs/miosd/src/main.rs"):
            self.assertRegex(text(rel), r"#!\[warn\(clippy::unwrap_used, clippy::panic")
        diag = text("src/mios-rs/miosd/src/dotfiles/diagnostic.rs")
        prod = diag.split("#[cfg(test)]")[0]
        self.assertNotRegex(prod, r"\.unwrap\(\)|panic!")

    def test_cargo_lock_has_miette_for_miosd(self):
        lock = text("src/mios-rs/Cargo.lock")
        block = lock.split('name = "miosd"', 1)[1].split("[[package]]", 1)[0]
        self.assertIn('"miette', block)


if __name__ == "__main__":
    unittest.main()
