# AI-hint: Two-sided unittest suite for the task_225 DB-SSOT export contract -- proves the generated mios.toml projection is deterministic and lossless (positive controls) and that stale, divergent, secret-leaking and injection-bearing inputs are refused or classified (negative controls).
# AI-related: usr/lib/mios/mios_db_ssot_export.py, usr/share/mios/postgres/schema-init.sql, tests/credential-ssot-checklist.md
# AI-functions: TestDeterministicExport, TestLosslessRoundTrip, TestDriftClassification, TestSecretRefusal, TestUnrepresentableValues, TestRowDecoding
"""Two-sided tests for the V5 DB-SSOT export contract (task_225).

The database ``config_kv`` rows are the source of truth; ``mios.toml`` is a
generated, stamped projection. These tests pin the contract from both sides:

positive controls -- the export is deterministic (row order cannot change a
byte), lossless (parsing it back reproduces the projection with JSON types
intact), carries exactly one valid stamp, honours the layer overlay rules,
and classifies as ``in_sync``.

negative controls -- stale exports, edited (divergent) exports, non-canonical
exports, hand-written files and unparseable files are classified correctly;
credential leaves and credential-shaped values are refused (fail closed when
no secret policy exists); a value that tries to forge a table or the stamp
line stays a string; JSON null, non-finite floats, out-of-range integers and
lone surrogates are refused rather than coerced; corrupt, duplicate or
malformed rows are errors.

The suite is self-contained: it loads the module by path, needs only the
standard library, no database and no network.
"""

from __future__ import annotations

import importlib.util
import json
import pathlib
import tomllib
import unittest

MODULE_PATH = (pathlib.Path(__file__).resolve().parent.parent
               / "usr" / "lib" / "mios" / "mios_db_ssot_export.py")


def _load_module():
    if not MODULE_PATH.is_file():
        # A missing module must FAIL (collection error / nonzero exit), never skip.
        raise ImportError(f"contract module missing: {MODULE_PATH}")
    spec = importlib.util.spec_from_file_location(
        "mios_db_ssot_export_under_test", MODULE_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mod = _load_module()

# In-tree secret policy: [security.secret_keys].keys makes every export below
# satisfy the fail-closed rule without per-call arguments. The listed name
# deliberately matches no leaf in the fixture tree.
POLICY_KEYS = ["MIOS_IDENTITY_OWNER_PASSWORD"]

BASE_ROWS = [
    ("identity", "username", "mios", 0),
    ("packages", "editor.pkgs", ["helix", "ripgrep"], 0),
    ("settings", "terminal.dims", [80, 40], 0),
    ("settings", "terminal.alpha", 0.92, 0),
    ("settings", "terminal.beta", True, 0),
    ("theme", "accent", "#ff00aa", 0),
    ("security", "secret_keys",
     {"keys": POLICY_KEYS, "min_keys": 1}, 0),
]
BASE_LEAVES = 8  # 6 scalar leaves + secret_keys.keys + secret_keys.min_keys


def encoded(rows, layer=None):
    """Rows as they arrive from PostgreSQL: value as jsonb::text."""
    out = []
    for scope, key, value, row_layer in rows:
        out.append((scope, key, json.dumps(value),
                    row_layer if layer is None else layer))
    return out


def decoded(rows):
    return mod.decode_rows(encoded(rows))


def base_text():
    return mod.export(decoded(BASE_ROWS))


class TestDeterministicExport(unittest.TestCase):
    """Positive: same rows, byte-identical export, whatever the order."""

    def test_byte_identical_across_row_order(self):
        text = base_text()
        for permutation in (list(reversed(BASE_ROWS)), BASE_ROWS[3:] + BASE_ROWS[:3]):
            with self.subTest(permutation=len(permutation)):
                self.assertEqual(mod.export(decoded(permutation)), text)

    def test_repeat_export_is_stable(self):
        self.assertEqual(base_text(), base_text())

    def test_header_and_exactly_one_stamp(self):
        text = base_text()
        self.assertTrue(text.startswith("# GENERATED FILE -- DO NOT EDIT."))
        self.assertEqual(text.count(mod.STAMP_PREFIX), 1)

    def test_stamp_shape_and_leaf_count(self):
        tree = mod.project(decoded(BASE_ROWS))
        schema, digest, leaves = mod.parse_stamp(base_text())
        self.assertEqual(schema, mod.SCHEMA_VERSION)
        self.assertEqual(digest, mod.canonical_digest(tree))
        self.assertEqual(leaves, BASE_LEAVES)

    def test_digest_is_order_independent(self):
        tree_a = mod.project(decoded(BASE_ROWS))
        tree_b = mod.project(decoded(list(reversed(BASE_ROWS))))
        self.assertEqual(mod.canonical_digest(tree_a), mod.canonical_digest(tree_b))

    def test_layer_filter_and_overlay(self):
        rows = BASE_ROWS + [
            ("settings", "motd", "hello", 0),
            ("settings", "motd", "", 2),
            ("theme", "accent", "#00bbee", 2),
        ]
        merged = mod.export(decoded(rows))
        tree = tomllib.loads(merged)
        # layer 2 overrides the value ...
        self.assertEqual(tree["theme"]["accent"], "#00bbee")
        # ... but an empty string never overrides a non-empty lower layer.
        self.assertEqual(tree["settings"]["motd"], "hello")
        only_zero = tomllib.loads(mod.export(decoded(rows), layer=0))
        self.assertEqual(only_zero["theme"]["accent"], "#ff00aa")
        self.assertEqual(only_zero["settings"]["motd"], "hello")


class TestLosslessRoundTrip(unittest.TestCase):
    """Positive: parsing the export reproduces the projection exactly."""

    def test_parsed_tree_equals_projection(self):
        tree = mod.project(decoded(BASE_ROWS))
        self.assertEqual(tomllib.loads(base_text()), tree)

    def test_type_fidelity_int_float_bool(self):
        rows = [("t", "i", 1, 0), ("t", "f", 1.0, 0), ("t", "b", True, 0)]
        tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
        self.assertIs(tree["t"]["i"], 1)
        self.assertIsInstance(tree["t"]["f"], float)
        self.assertIs(tree["t"]["b"], True)
        # 1, 1.0 and true are three different leaves, not one.
        digests = set()
        for value in (1, 1.0, True):
            single = mod.project(decoded([("t", "k", value, 0)]))
            digests.add(mod.canonical_digest(single))
        self.assertEqual(len(digests), 3)

    def test_round_trip_escapes_and_injection(self):
        hostile = [
            ("host", "quote", 'say "hi"', 0),
            ("host", "backslash", "C:\\Users\\mios", 0),
            ("host", "newline", "line1\nline2", 0),
            ("host", "tab", "a\tb", 0),
            ("host", "control", "a\x01b", 0),
            ("host", "unicode", "caf\u00e9 \u00e5\u00df", 0),
            ("host", "table_inject", "x]\n[evil]\npwn = true", 0),
            ("host", "stamp_inject",
             "# mios-db-ssot-export: schema=1 sha256=" + "f" * 64 + " leaves=0", 0),
            ("host", "comment_inject", "# hijacked = true", 0),
        ]
        text = mod.export(decoded(hostile), secret_keys=["MIOS_NONE"])
        tree = tomllib.loads(text)
        self.assertEqual(tree["host"]["table_inject"], "x]\n[evil]\npwn = true")
        # the injection stays inside a quoted string: no forged table or
        # comment line ever starts at column 0
        self.assertNotIn("\n[evil]", text)
        self.assertNotIn("\n# hijacked = true", text)
        # The injected stamp text stays inside a string: still one stamp line.
        self.assertEqual(mod.parse_stamp(text)[2], len(hostile))

    def test_round_trip_nested_and_arrays(self):
        rows = [
            ("agent", "pipe", {"router": {"lane": "light"}, "fanout": 3}, 0),
            ("agent", "schedule", [1, 2.5, "x", True, [1, 2]], 0),
            ("agent", "peers", [{"name": "a"}, {"name": "b"}], 0),
        ]
        tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
        self.assertEqual(tree["agent"], mod.project(decoded(rows))["agent"])

    def test_quoted_keys_survive(self):
        rows = [("scope", "weird key.with stuff", 1, 0),
                ("scope", "uni\u00e9", 2, 0)]
        tree = tomllib.loads(mod.export(decoded(rows), secret_keys=["MIOS_NONE"]))
        self.assertEqual(tree["scope"]["weird key.with stuff"], 1)
        self.assertEqual(tree["scope"]["uni\u00e9"], 2)


class TestDriftClassification(unittest.TestCase):
    """Both sides: in_sync / stale / divergent / unmanaged / invalid."""

    def test_in_sync(self):
        report = mod.check_export(decoded(BASE_ROWS), base_text())
        self.assertEqual(report.status, mod.IN_SYNC)
        self.assertTrue(report.ok)
        self.assertEqual((report.added, report.removed, report.changed),
                         ((), (), ()))

    def test_stale_when_db_moves_on(self):
        text = base_text()
        rows2 = BASE_ROWS + [("extra", "newkey", 1, 0)]
        report = mod.check_export(decoded(rows2), text)
        self.assertEqual(report.status, mod.STALE)
        self.assertEqual(report.removed, ("extra.newkey",))

    def test_stale_on_value_change_reports_path_only(self):
        rows2 = []
        for scope, key, value, layer in BASE_ROWS:
            if (scope, key) == ("theme", "accent"):
                value = "#00ffaa"
            rows2.append((scope, key, value, layer))
        report = mod.check_export(decoded(rows2), base_text())
        self.assertEqual(report.status, mod.STALE)
        self.assertEqual(report.changed, ("theme.accent",))
        # drift is reported as paths, never as values
        self.assertNotIn("00ffaa", str(report))
        self.assertNotIn("#ff00aa", str(report))

    def test_divergent_edited_after_generation(self):
        text = base_text()
        self.assertIn(" = true", text)
        edited = text.replace(" = true", " = false", 1)
        report = mod.check_export(decoded(BASE_ROWS), edited)
        self.assertEqual(report.status, mod.DIVERGENT)
        self.assertIn("edited", report.detail)

    def test_divergent_noncanonical_bytes(self):
        text = base_text()
        head, *blocks = text.split("\n\n")
        # same tree, different byte order: valid TOML, not the canonical export
        shuffled = "\n\n".join([head, blocks[1], blocks[0]] + blocks[2:])
        report = mod.check_export(decoded(BASE_ROWS), shuffled)
        self.assertEqual(report.status, mod.DIVERGENT)
        self.assertIn("canonical", report.detail)

    def test_unmanaged_hand_written_file(self):
        report = mod.check_export(decoded(BASE_ROWS),
                                  '[identity]\nusername = "mios"\n')
        self.assertEqual(report.status, mod.UNMANAGED)

    def test_invalid_not_toml(self):
        report = mod.check_export(decoded(BASE_ROWS), "not toml at all {{{")
        self.assertEqual(report.status, mod.INVALID)

    def test_invalid_malformed_stamp(self):
        text = base_text().replace(
            mod.STAMP_PREFIX + " schema=1",
            mod.STAMP_PREFIX + " schema=x", 1)
        report = mod.check_export(decoded(BASE_ROWS), text)
        self.assertEqual(report.status, mod.INVALID)

    def test_invalid_unknown_schema(self):
        stamp = ("# mios-db-ssot-export: schema=99 sha256="
                 + "0" * 64 + " leaves=0")
        text = "\n".join([mod.HEADER_LINES[0], stamp,
                          '[identity]\nusername = "mios"\n'])
        report = mod.check_export(decoded(BASE_ROWS), text)
        self.assertEqual(report.status, mod.INVALID)
        self.assertIn("schema 99", report.detail)

    def test_invalid_second_stamp_line(self):
        forged = (mod.STAMP_PREFIX + " schema=1 sha256="
                  + "0" * 64 + " leaves=0")
        report = mod.check_export(decoded(BASE_ROWS), base_text() + forged + "\n")
        self.assertEqual(report.status, mod.INVALID)
        self.assertIn("more than one", report.detail)

    def test_assert_fresh_raises_drift_error(self):
        rows2 = BASE_ROWS + [("extra", "newkey", 1, 0)]
        with self.assertRaises(mod.DriftError) as ctx:
            mod.assert_fresh(decoded(rows2), base_text())
        self.assertEqual(ctx.exception.report.status, mod.STALE)
        self.assertTrue(mod.assert_fresh(decoded(BASE_ROWS), base_text()).ok)


class TestSecretRefusal(unittest.TestCase):
    """Negative: credentials never reach the export; fail closed."""

    def test_secret_named_leaf_refused(self):
        rows = BASE_ROWS + [("identity", "owner_password", "hunter2", 0)]
        with self.assertRaises(mod.SecretLeakError) as ctx:
            mod.export(decoded(rows))
        self.assertIn("identity.owner_password", str(ctx.exception))

    def test_secret_named_leaf_refused_via_caller_policy(self):
        rows = [("identity", "owner_password", "hunter2", 0)]
        with self.assertRaises(mod.SecretLeakError):
            mod.export(decoded(rows), secret_keys=["MIOS_IDENTITY_OWNER_PASSWORD"])

    def test_secret_value_shape_refused(self):
        leaky = [
            ("forge", "token", "ghp_" + "a" * 36, 0),
            ("forge", "key", "-----BEGIN OPENSSH PRIVATE KEY-----\nAA==", 0),
            ("forge", "url", "postgres://admin:hunter2@db:5432/mios", 0),
        ]
        for scope, key, value, _ in leaky:
            with self.subTest(key=key):
                rows = BASE_ROWS + [(scope, key, value, 0)]
                with self.assertRaises(mod.SecretLeakError):
                    mod.export(decoded(rows))

    def test_placeholder_reference_is_allowed(self):
        rows = BASE_ROWS + [
            ("forge", "url", "postgres://admin:${PGPASSWORD}@db:5432/mios", 0),
        ]
        text = mod.export(decoded(rows))
        self.assertIn("${PGPASSWORD}", text)

    def test_fail_closed_without_policy(self):
        rows = [("identity", "username", "mios", 0)]
        with self.assertRaises(mod.SecretLeakError):
            mod.export(decoded(rows))  # no in-tree policy, no caller keys

    def test_policy_floor_from_min_keys(self):
        rows = [("identity", "username", "mios", 0),
                ("security", "secret_keys", {"keys": [], "min_keys": 2}, 0)]
        with self.assertRaises(mod.SecretLeakError):
            mod.export(decoded(rows))

    def test_check_export_enforces_secrets_too(self):
        rows = BASE_ROWS + [("identity", "owner_password", "hunter2", 0)]
        with self.assertRaises(mod.SecretLeakError):
            mod.check_export(decoded(rows), base_text())

    def test_canonical_env_name(self):
        self.assertEqual(mod.canonical_env_name("identity.owner_password"),
                         "MIOS_IDENTITY_OWNER_PASSWORD")
        self.assertEqual(mod.canonical_env_name("MIOS_X-Y"), "MIOS_X_Y")


class TestUnrepresentableValues(unittest.TestCase):
    """Negative: values without a lossless TOML form are refused, never coerced."""

    def test_json_null_refused(self):
        rows = [("x", "y", None, 0)]
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.export(decoded(rows))

    def test_nonfinite_float_refused(self):
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.export([("x", "y", float("nan"), 0)])
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.export([("x", "y", float("inf"), 0)])

    def test_out_of_range_integer_refused(self):
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.export([("x", "y", 2 ** 63, 0)])
        text = mod.export(decoded([("x", "y", 2 ** 63 - 1, 0)]),
                          secret_keys=["MIOS_NONE"])
        self.assertIn(str(2 ** 63 - 1), text)

    def test_lone_surrogate_refused(self):
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.export([("x", "y", "bad \ud800 surrogate", 0)])

    def test_unsupported_type_refused(self):
        with self.assertRaises(mod.UnrepresentableValueError):
            mod.emit_toml({"x": b"bytes"})


class TestRowDecoding(unittest.TestCase):
    """Negative: corrupt, duplicate or malformed rows are errors, not exports."""

    def test_corrupt_json_refused(self):
        for bad in ("not json", "[1,", "{'a': 1}", "NaN", "Infinity"):
            with self.subTest(bad=bad):
                with self.assertRaises(mod.ExportError):
                    mod.decode_rows([("x", "y", bad, 0)])

    def test_non_text_value_refused(self):
        with self.assertRaises(mod.ExportError):
            mod.decode_rows([("x", "y", 123, 0)])

    def test_duplicate_row_refused(self):
        rows = [("x", "y", json.dumps(1), 0), ("x", "y", json.dumps(2), 0)]
        with self.assertRaises(mod.ExportError):
            mod.project(decoded(rows))

    def test_bad_layer_refused(self):
        with self.assertRaises(mod.ExportError):
            mod.project([("x", "y", 1, "high")])
        with self.assertRaises(mod.ExportError):
            mod.project([("x", "y", 1, True)])

    def test_bad_row_shape_refused(self):
        with self.assertRaises(mod.ExportError):
            mod.project([("x", "y", 1)])
        with self.assertRaises(mod.ExportError):
            mod.project([("x", 1, "null", 0)])


REPO = pathlib.Path(__file__).resolve().parent.parent
CLI = REPO / "usr" / "libexec" / "mios" / "mios-db-export"
DRIFT_SH = REPO / "automation" / "98-drift-checks.sh"


class TestMaterializeCli(unittest.TestCase):
    """The mios-db-export CLI, run as a real process on fixture rows."""

    def test_cli_present(self):
        self.assertTrue(CLI.is_file(), f"CLI missing: {CLI}")

    def setUp(self):
        import tempfile
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = pathlib.Path(self._tmp.name)
        self.fixture = self.dir / "rows.json"
        self.out = self.dir / "mios.toml"
        self.rows = [[s, k, v, layer] for s, k, v, layer in BASE_ROWS]
        self.fixture.write_text(json.dumps(self.rows))

    def run_cli(self, *args):
        import subprocess, sys
        return subprocess.run([sys.executable, str(CLI), *map(str, args)],
                              capture_output=True, text=True, timeout=60)

    def export(self):
        r = self.run_cli("export", "--out", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_export_then_check_in_sync(self):
        self.export()
        self.assertEqual(tomllib.loads(self.out.read_text())["identity"]["username"], "mios")
        r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("in sync", r.stdout)

    def test_export_requires_explicit_path(self):
        r = self.run_cli("export", "--fixture", self.fixture)
        self.assertEqual(r.returncode, 2)

    def test_altered_row_is_stale_and_named(self):
        self.export()
        self.rows[0][2] = "someone-else"
        self.fixture.write_text(json.dumps(self.rows))
        r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 1)
        self.assertIn("DRIFT stale", r.stderr)
        self.assertIn("changed: identity.username", r.stderr)
        self.assertNotIn("someone-else", r.stderr + r.stdout)

    def test_edited_toml_is_divergent_and_named(self):
        self.export()
        self.out.write_text(self.out.read_text().replace('"mios"', '"edited"'))
        r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 1)
        self.assertIn("DRIFT divergent", r.stderr)
        self.assertIn("identity.username", r.stderr)

    def test_hand_written_file_is_unmanaged(self):
        self.out.write_text('[identity]\nusername = "mios"\n')
        r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 1)
        self.assertIn("DRIFT unmanaged", r.stderr)

    def test_planted_secret_refused_and_not_written(self):
        self.rows.append(["identity", "owner_password", "hunter2-planted", 0])
        self.fixture.write_text(json.dumps(self.rows))
        r = self.run_cli("export", "--out", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 3)
        self.assertFalse(self.out.exists())
        self.assertNotIn("hunter2-planted", r.stderr + r.stdout)

    def test_bad_fixture_is_error(self):
        self.fixture.write_text('{"not": "a list"}')
        r = self.run_cli("check", "--file", self.out, "--fixture", self.fixture)
        self.assertEqual(r.returncode, 2)


class TestDriftHook(unittest.TestCase):
    def test_hook_registered_and_skips_explicitly(self):
        text = DRIFT_SH.read_text()
        self.assertIn("check_db_ssot_export()", text)
        self.assertIn("    check_db_ssot_export\n", text)
        self.assertIn("SKIPPED: no row source", text)
        self.assertIn("mios-db-export", text)


if __name__ == "__main__":
    unittest.main()
