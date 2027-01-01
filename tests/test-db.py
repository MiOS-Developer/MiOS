#!/usr/bin/env python3
# AI-hint: Tests of the Python database libraries: the database overlay of mios_toml.load_merged and the event bus. The database programs are tested in mios-tests and mios-runtime.
# AI-related: usr/lib/mios/mios_toml.py, usr/lib/mios/mios_db_config.py, usr/lib/mios/agent-pipe/mios_pg_events.py
"""Tests of the Python database libraries."""

from __future__ import annotations

import asyncio
import copy
import os
import sys
import tomllib
import unittest
from unittest.mock import MagicMock, patch

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
# The settings under test are this checkout's, never those installed on the host.
os.environ["MIOS_VENDOR_TOML"] = os.path.join(_ROOT, "usr/share/mios/mios.toml")
os.environ["MIOS_VENDOR_TOML_D"] = os.path.join(_ROOT, "usr/lib/mios/mios.d")
# Every top-level table of the shipped settings; the overlay must keep them all.
with open(os.environ["MIOS_VENDOR_TOML"], "rb") as _fh:
    _VENDOR_TABLES = len(tomllib.load(_fh))
for _folder in ("usr/lib/mios", "usr/lib/mios/agent-pipe"):
    sys.path.insert(0, os.path.join(_ROOT, _folder))

import mios_db_config
import mios_toml
from mios_pg_events import AgentEvent, EventBus


class TestNativeResolverDBOverlay(unittest.TestCase):
    """The optional native baseline must obey the same DB precedence as TOML."""

    def setUp(self):
        mios_toml.clear_cache()
        self.addCleanup(mios_toml.clear_cache)
        self.vendor = {
            "ports": {"categories": {"forge": {
                "base": 8400, "stride": 10, "members": ["forge_http"],
            }}},
            "packages": {"dev_overlay": {"sections": ["editor"]}},
            "vendor_only": {"keep": True},
        }

    def test_database_overlay_after_native_or_file_baseline(self):
        for native in (True, False):
            for packages in ({}, {"db_only": {"sections": ["shell"]}}, None):
                with self.subTest(native=native, packages=packages):
                    baseline = copy.deepcopy(self.vendor)
                    database = {
                        "ports": {"categories": {"forge": {"base": 9200}}},
                        "packages": packages,
                    }
                    mios_toml.clear_cache()
                    with patch.object(mios_toml, "_native_resolver_json", return_value={"merged": baseline} if native else None), \
                         patch.object(mios_toml, "layer_paths", return_value=["fixture"]), \
                         patch.object(mios_toml, "_load_one", return_value=baseline) as read_layer, \
                         patch.object(mios_db_config, "is_db_authoritative", return_value=True), \
                         patch.object(mios_db_config, "load_db_config", return_value=database) as read_db:
                        merged = mios_toml.load_merged()
                        self.assertEqual(merged["ports"]["forge_http"], 9200)
                        self.assertEqual(merged["packages"]["dev_overlay"], self.vendor["packages"]["dev_overlay"])
                        self.assertTrue(merged["vendor_only"]["keep"])
                        if packages:
                            self.assertIn("db_only", merged["packages"])
                        self.assertIs(mios_toml.load_merged(), merged)
                        read_db.assert_called_once_with()
                        self.assertEqual(read_layer.call_count, 0 if native else 1)

    def test_native_baseline_when_database_disabled_or_unavailable(self):
        for authoritative, database in ((False, {}), (True, {}), (True, OSError("offline fixture"))):
            with self.subTest(authoritative=authoritative, database=database):
                mios_toml.clear_cache()
                with patch.object(mios_toml, "_native_resolver_json", return_value={"merged": copy.deepcopy(self.vendor)}), \
                     patch.object(mios_db_config, "is_db_authoritative", return_value=authoritative), \
                     patch.object(mios_db_config, "load_db_config", return_value=database, side_effect=database if isinstance(database, Exception) else None) as read_db:
                    merged = mios_toml.load_merged()
                    self.assertEqual(merged["ports"]["forge_http"], 8400)
                    self.assertTrue(merged["vendor_only"]["keep"])
                    self.assertEqual(read_db.call_count, int(authoritative))

    def test_explicit_layers_bypass_native_database_and_cache(self):
        mios_toml._LOAD_MERGED_CACHE = {"cached": True}
        with patch.object(mios_toml, "_native_resolver_json", side_effect=AssertionError("unexpected native read")), \
             patch.object(mios_db_config, "is_db_authoritative", side_effect=AssertionError("unexpected DB read")) as read_db, \
             patch.object(mios_toml, "_load_one", return_value=self.vendor) as read_layer:
            merged = mios_toml.load_merged(layers=["explicit"])
            self.assertEqual(merged["ports"]["forge_http"], 8400)
            self.assertNotIn("cached", merged)
            read_layer.assert_called_once_with("explicit")
            read_db.assert_not_called()
            self.assertEqual(mios_toml._LOAD_MERGED_CACHE, {"cached": True})

    def test_is_db_authoritative_preserves_packages_and_tables(self):
        """Verify mios_toml.load_merged() preserves every vendor table and package set when db authoritative."""
        old_auth = mios_db_config.is_db_authoritative
        old_load = mios_db_config.load_db_config
        try:
            mios_db_config.is_db_authoritative = lambda: True
            mios_db_config.load_db_config = lambda: {
                "ports": {"categories": {"forge": {"base": 9200, "stride": 10, "members": ["forge_http"]}}},
                "packages": {},
            }
            mios_toml.clear_cache()
            merged = mios_toml.load_merged()
            self.assertEqual(len(merged), _VENDOR_TABLES)
            self.assertIn("packages", merged)
            self.assertGreaterEqual(len(merged["packages"]), 53)
            self.assertIn("dev_overlay", merged["packages"])
            self.assertIn("sections", merged["packages"]["dev_overlay"])
            self.assertEqual(merged["ports"]["forge_http"], 9200)
        finally:
            mios_db_config.is_db_authoritative = old_auth
            mios_db_config.load_db_config = old_load
            mios_toml.clear_cache()


class TestDatabaseWithoutAnswer(unittest.TestCase):
    def test_it_is_not_asked_again_at_once(self):
        """Every read of a setting asked it again, so a program took 10 s and more to start while it was down."""
        self.addCleanup(mios_db_config.clear_cache)
        psycopg = MagicMock()
        psycopg.connect.side_effect = OSError("down")
        with patch.dict(sys.modules, {"psycopg": psycopg}):
            mios_db_config.clear_cache()
            self.assertEqual([mios_db_config.load_db_config() for _ in range(3)], [{}] * 3)
            self.assertEqual(psycopg.connect.call_count, 1)
            with patch.object(mios_db_config.time, "monotonic", return_value=mios_db_config._RETRY_AT):
                mios_db_config.load_db_config()
            self.assertEqual(psycopg.connect.call_count, 2)


class TestPgEvents(unittest.TestCase):
    """Tests for task_286: mios_pg_events -- PostgreSQL LISTEN/NOTIFY event bus."""

    def test_inject_and_dispatch(self):
        """Injected events are dispatched to subscribers within SLA."""
        bus = EventBus(dry_run=True)
        received = []

        async def handler(evt: AgentEvent):
            received.append(evt)

        bus.subscribe(handler)
        bus.inject({"table": "tasks", "op": "INSERT", "row_id": 42})
        events = asyncio.run(bus.run_once(timeout_s=0.1))
        self.assertEqual(len(events), 1)
        self.assertEqual(received[0].payload["table"], "tasks")
        self.assertEqual(received[0].payload["row_id"], 42)

    def test_multiple_subscribers(self):
        """Multiple handlers all receive each event."""
        bus = EventBus(dry_run=True)
        counts = [0, 0]

        async def h1(evt):
            counts[0] += 1

        async def h2(evt):
            counts[1] += 1

        bus.subscribe(h1)
        bus.subscribe(h2)
        bus.inject({"op": "NOTIFY"})
        asyncio.run(bus.run_once())
        self.assertEqual(counts, [1, 1], f"Expected [1,1] got {counts}")

    def test_no_events_returns_empty(self):
        """run_once() with no injected events returns empty list quickly."""
        bus = EventBus(dry_run=True)
        events = asyncio.run(bus.run_once(timeout_s=0.05))
        self.assertEqual(events, [])


if __name__ == "__main__":
    unittest.main()
