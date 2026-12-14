#!/usr/bin/env python3
# AI-hint: Two-sided unittest verifying [security] prompt-defense SSOT defaults (audit modes and provenance taint) in mios.toml plus negative fixtures.
# AI-related: usr/share/mios/mios.toml
from __future__ import annotations

from pathlib import Path
import tempfile
import unittest

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore[no-redef]


REPO_ROOT = Path(__file__).resolve().parent.parent
SSOT_PATH = REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"

EXPECTED_AUDIT_KEYS = (
    "rule_of_two_mode",
    "quarantine_mode",
    "principal_bind_mode",
)


def load_toml_file(path: Path) -> dict[str, object]:
    with path.open("rb") as fh:
        data = tomllib.load(fh)
    if not isinstance(data, dict):
        raise ValueError(f"Expected top-level TOML table in {path}")
    return data


def validate_prompt_defense_ssot(data: dict[str, object]) -> list[str]:
    """Validate [security] prompt-defense SSOT invariants.

    Returns a list of human-readable violation strings; an empty list means
    all required prompt-defense keys match the expected baseline.
    """
    violations: list[str] = []
    security = data.get("security")
    if not isinstance(security, dict):
        return ["missing or non-table [security] section"]

    for key in EXPECTED_AUDIT_KEYS:
        if key not in security:
            violations.append(f"[security].{key} is missing (expected 'audit')")
            continue
        value = security[key]
        if type(value) is not str or value != "audit":
            violations.append(
                f"[security].{key} must be 'audit', got {value!r}"
            )

    if "provenance_taint" not in security:
        violations.append("[security].provenance_taint is missing (expected true)")
    elif security["provenance_taint"] is not True:
        violations.append(
            "[security].provenance_taint must be boolean true, "
            f"got {security['provenance_taint']!r}"
        )

    return violations


class TestTask3563PromptDefenseSSOT(unittest.TestCase):
    """Two-sided verification of [security] prompt-defense keys in mios.toml."""

    # --- Positive controls against the live SSOT ---

    def test_ssot_file_exists_and_parses(self) -> None:
        self.assertTrue(SSOT_PATH.is_file(), f"Missing SSOT file: {SSOT_PATH}")
        data = load_toml_file(SSOT_PATH)
        self.assertIn("security", data)
        self.assertIsInstance(data["security"], dict)

    def test_prompt_defense_modes_and_provenance_taint(self) -> None:
        data = load_toml_file(SSOT_PATH)
        security = data["security"]
        assert isinstance(security, dict)

        self.assertEqual(security.get("rule_of_two_mode"), "audit")
        self.assertEqual(security.get("quarantine_mode"), "audit")
        self.assertEqual(security.get("principal_bind_mode"), "audit")
        self.assertIs(security.get("provenance_taint"), True)
        self.assertEqual(validate_prompt_defense_ssot(data), [])

    def test_supporting_taint_and_firewall_hooks_present(self) -> None:
        data = load_toml_file(SSOT_PATH)
        security = data["security"]
        assert isinstance(security, dict)

        high_priv = security.get("firewall_high_privilege_verbs")
        self.assertIsInstance(high_priv, list)
        self.assertTrue(high_priv, "[security].firewall_high_privilege_verbs must be non-empty")
        self.assertTrue(all(isinstance(v, str) and v for v in high_priv))

        taint_verbs = security.get("taint_verbs")
        self.assertIsInstance(taint_verbs, list)

        taint_prefixes = security.get("text_view_taint_prefixes")
        self.assertIsInstance(taint_prefixes, list)
        self.assertTrue(taint_prefixes, "[security].text_view_taint_prefixes must be non-empty")

    # --- Negative fixtures proving the validator catches regressions ---

    def test_negative_fixture_file_all_defenses_disabled_rejected(self) -> None:
        bad_toml = (
            "[security]\n"
            'rule_of_two_mode = "off"\n'
            'quarantine_mode = "off"\n'
            'principal_bind_mode = "off"\n'
            "provenance_taint = false\n"
        )
        with tempfile.TemporaryDirectory() as tmpdir:
            fixture_path = Path(tmpdir) / "mios-negative.toml"
            fixture_path.write_text(bad_toml, encoding="utf-8")
            parsed = load_toml_file(fixture_path)

        violations = validate_prompt_defense_ssot(parsed)
        self.assertEqual(len(violations), 4)
        for key in (*EXPECTED_AUDIT_KEYS, "provenance_taint"):
            self.assertTrue(
                any(key in msg for msg in violations),
                f"Expected violation mentioning {key}, got {violations!r}",
            )

    def test_negative_fixture_single_mode_drift_rejected(self) -> None:
        base_security: dict[str, object] = {
            "rule_of_two_mode": "audit",
            "quarantine_mode": "audit",
            "principal_bind_mode": "audit",
            "provenance_taint": True,
        }
        for key in EXPECTED_AUDIT_KEYS:
            for bad_value in ("off", "", "enforce", True):
                with self.subTest(key=key, bad_value=bad_value):
                    mutated = dict(base_security)
                    mutated[key] = bad_value
                    violations = validate_prompt_defense_ssot({"security": mutated})
                    self.assertEqual(len(violations), 1)
                    self.assertIn(key, violations[0])

    def test_negative_fixture_provenance_taint_drift_rejected(self) -> None:
        base_security: dict[str, object] = {
            "rule_of_two_mode": "audit",
            "quarantine_mode": "audit",
            "principal_bind_mode": "audit",
        }
        for bad_value in (False, "true", 1, None):
            with self.subTest(bad_value=bad_value):
                mutated = dict(base_security)
                mutated["provenance_taint"] = bad_value
                violations = validate_prompt_defense_ssot({"security": mutated})
                self.assertEqual(len(violations), 1)
                self.assertIn("provenance_taint", violations[0])

    def test_negative_fixture_missing_security_or_keys_rejected(self) -> None:
        missing_section = validate_prompt_defense_ssot({})
        self.assertEqual(len(missing_section), 1)
        self.assertIn("[security]", missing_section[0])

        empty_security = validate_prompt_defense_ssot({"security": {}})
        self.assertEqual(len(empty_security), 4)
        for key in (*EXPECTED_AUDIT_KEYS, "provenance_taint"):
            self.assertTrue(
                any(key in msg for msg in empty_security),
                f"Expected missing-key violation for {key}, got {empty_security!r}",
            )


if __name__ == "__main__":
    unittest.main()
