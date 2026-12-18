#!/usr/bin/env python3
# AI-hint: Guard the MiOS-Mons persistence/time policy SSOT against the native crate.
# AI-related: usr/share/mios/mios.toml, tools/native/mios-mons/src/save.rs
"""Policy table must exist, be valid, and agree with the Rust sources."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CRATE = ROOT / "tools/native/mios-mons/src"
ENUMS = {
    "time_source": {"ticks"},
    "offline_policy": {"freeze"},
    "paused_policy": {"freeze"},
    "write_policy": {"atomic-replace"},
    "instance_ownership": {"single-writer-lock"},
}


def load(text=None):
    if text is None:
        text = (ROOT / "usr/share/mios/mios.toml").read_text()
    return tomllib.loads(text).get("mons_persistence")


def check(policy, save_rs):
    errs = []
    if not isinstance(policy, dict):
        return ["missing [mons_persistence]"]
    for key, allowed in ENUMS.items():
        if policy.get(key) not in allowed:
            errs.append(f"{key} unsupported: {policy.get(key)!r}")
    schema = policy.get("save_schema")
    low = policy.get("min_readable_schema")
    if not (isinstance(schema, int) and isinstance(low, int) and 1 <= low <= schema):
        errs.append("schema bounds invalid")
    m = re.search(r"const SCHEMA: u32 = (\d+);", save_rs)
    if not m or int(m.group(1)) != schema:
        errs.append("save_schema disagrees with save.rs SCHEMA")
    m = re.search(r"const MAX_SAVE_BYTES: u64 = ([\d_]+);", save_rs)
    if not m or int(m.group(1).replace("_", "")) != policy.get("max_save_bytes"):
        errs.append("max_save_bytes disagrees with save.rs")
    if f'"{policy.get("state_directory")}"' not in save_rs:
        errs.append("state_directory disagrees with save.rs")
    if "try_lock" not in save_rs or '".lock"' not in save_rs and "push(\".lock\")" not in save_rs:
        errs.append("save.rs lacks the single-writer lock")
    return errs


class PolicyTest(unittest.TestCase):
    save_rs = (CRATE / "save.rs").read_text()

    def test_shipped_policy_matches_sources(self):
        self.assertEqual(check(load(), self.save_rs), [])

    def test_offline_and_pause_are_frozen_in_game_rules(self):
        game = (CRATE / "game.rs").read_text() + (CRATE / "save.rs").read_text()
        self.assertIn("frozen", game)
        self.assertIn("paused", game)

    def test_missing_table_is_rejected(self):
        self.assertEqual(check(None, self.save_rs), ["missing [mons_persistence]"])

    def test_unsupported_policy_values_are_rejected(self):
        p = dict(load())
        for key, bad in (("offline_policy", "catch-up"), ("write_policy", "in-place"),
                         ("instance_ownership", "none"), ("time_source", "wall-clock")):
            q = dict(p, **{key: bad})
            self.assertTrue(any(key in e for e in check(q, self.save_rs)), key)

    def test_schema_drift_and_bad_bounds_are_rejected(self):
        p = dict(load())
        self.assertTrue(check(dict(p, save_schema=p["save_schema"] + 1), self.save_rs))
        self.assertTrue(check(dict(p, min_readable_schema=0), self.save_rs))
        self.assertTrue(check(dict(p, max_save_bytes=1), self.save_rs))

    def test_lockless_save_source_is_rejected(self):
        self.assertTrue(check(load(), self.save_rs.replace("try_lock", "noop")))

    def test_mons_table_still_free_of_policy_keys(self):
        doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertNotIn("save_schema", doc["mons"])


if __name__ == "__main__":
    unittest.main()
