#!/usr/bin/env python3
# AI-hint: Task 2265 -- reconcile-blade must take its per-table merge rule from [blade.reconcile] and refuse config_kv divergence (exit 3).
# AI-related: usr/libexec/mios/reconcile-blade.py, usr/share/mios/mios.toml, usr/share/doc/mios/adr/0017-blade-workload-mobility.md
"""Drives reconcile-blade.py as a process against scratch TOML + row files.

Each case would give a different answer under a neighbouring rule, so a
hardcoded rule table (the base behaviour) cannot pass them.
"""
import json, os, subprocess, sys, tempfile, unittest, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.environ.get("MIOS_RECONCILE_BLADE", os.path.join(ROOT, "usr/libexec/mios/reconcile-blade.py"))
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.TemporaryDirectory()
        self.addCleanup(self.d.cleanup)

    def run_rb(self, table, left, right, reconcile="", enabled=True):
        def w(name, text):
            p = os.path.join(self.d.name, name)
            with open(p, "w") as fh:
                fh.write(text)
            return p
        toml = w("m.toml", "[blade.reconcile]\nenabled = %s\n%s\n" % ("true" if enabled else "false", reconcile))
        r = subprocess.run([sys.executable, SCRIPT, "--toml", toml, "--table", table,
                            "--left", w("l.json", json.dumps(left)), "--right", w("r.json", json.dumps(right))],
                           capture_output=True, text=True)
        out = json.loads(r.stdout) if r.stdout.strip().startswith("{") else None
        return r.returncode, out, r.stderr

    def test_ssot_rule_names_are_the_four_classes(self):
        with open(SSOT, "rb") as fh:
            sec = tomllib.load(fh)["blade"]["reconcile"]
        self.assertEqual(sec["config_kv"], "conflict-is-error")

    def test_rule_comes_from_toml_not_code(self):
        # same rows, session mapped to union-by-hash: both versions must survive (LWW would keep one)
        l = [{"id": "s", "hash": "a", "logical_ts": 1}]
        r = [{"id": "s", "hash": "b", "logical_ts": 2}]
        rc, out, _ = self.run_rb("session", l, r, 'session = "last-writer-wins"')
        self.assertEqual((rc, len(out["merged"]), out["rule"]), (0, 1, "last-writer-wins"))
        self.assertEqual(out["merged"][0]["hash"], "b")
        rc, out, _ = self.run_rb("session", l, r, 'session = "union-by-hash"')
        self.assertEqual((rc, len(out["merged"])), (0, 2))

    def test_config_kv_divergence_exits_3(self):
        l = [{"key": "auth", "val": "on"}]
        r = [{"key": "auth", "val": "off"}]
        rc, out, _ = self.run_rb("config_kv", l, r, 'config_kv = "conflict-is-error"')
        self.assertEqual(rc, 3)
        self.assertEqual(len(out["conflicts"]), 1)
        # neighbouring rule would silently pick a winner: exit 0, no conflict
        rc, out, _ = self.run_rb("config_kv", l, r, 'config_kv = "last-writer-wins"')
        self.assertEqual((rc, out["conflicts"]), (0, []))

    def test_config_kv_agreement_is_not_a_conflict(self):
        l = [{"key": "a", "val": 1}, {"key": "b", "val": 2}]
        r = [{"key": "a", "val": 1}, {"key": "c", "val": 3}]
        rc, out, _ = self.run_rb("config_kv", l, r, 'config_kv = "conflict-is-error"')
        self.assertEqual((rc, len(out["merged"])), (0, 3))

    def test_append_ordered_keeps_both_and_orders(self):
        l = [{"id": 1, "logical_ts": 9, "origin_node": "A"}]
        r = [{"id": 1, "logical_ts": 9, "origin_node": "A"}, {"id": 2, "logical_ts": 3, "origin_node": "B"}]
        rc, out, _ = self.run_rb("event", l, r, 'event = "append-ordered"')
        self.assertEqual([x["id"] for x in out["merged"]], [2, 1])

    def test_union_by_hash_never_drops_distinct_hashes_with_same_id(self):
        l = [{"id": 1, "hash": "x"}]
        r = [{"id": 1, "hash": "y"}]
        rc, out, _ = self.run_rb("knowledge", l, r, 'knowledge = "union-by-hash"')
        self.assertEqual(len(out["merged"]), 2)

    def test_disabled_skips_merge(self):
        rc, out, _ = self.run_rb("config_kv", [{"key": "a", "val": 1}], [{"key": "a", "val": 2}],
                                 'config_kv = "conflict-is-error"', enabled=False)
        self.assertEqual((rc, out["skipped"], out["conflicts"]), (0, True, []))

    def test_unknown_rule_and_unknown_table_refused(self):
        rc, _, err = self.run_rb("session", [], [], 'session = "newest-file-wins"')
        self.assertEqual(rc, 2)
        rc, _, err = self.run_rb("nosuch", [], [], 'session = "last-writer-wins"')
        self.assertEqual(rc, 2)

    def test_rows_from_live_commands(self):
        # row sources are commands (psql/kubectl stand-ins): divergence found via them is a conflict too
        toml = os.path.join(self.d.name, "c.toml")
        with open(toml, "w") as fh:
            fh.write('[blade.reconcile]\nenabled = true\nconfig_kv = "conflict-is-error"\n')
        def go(right):
            return subprocess.run([sys.executable, SCRIPT, "--toml", toml, "--table", "config_kv",
                "--left-cmd", "echo '[{\"key\":\"a\",\"val\":1}]'", "--right-cmd", "echo '%s'" % right],
                capture_output=True, text=True)
        self.assertEqual(go('[{"key":"a","val":2}]').returncode, 3)
        self.assertEqual(go('[{"key":"a","val":1}]').returncode, 0)
        r = go("not-json")
        self.assertEqual(r.returncode, 2)
        r = go('{"key":"a"}')   # not a list
        self.assertEqual(r.returncode, 2)


if __name__ == "__main__":
    unittest.main()
