#!/usr/bin/env python3
"""task_3584: [ai] is mostly-dead in the resolver walk; a key a consumer reads but
the walk never emits must fail naming the key, and every mostly-dead table must
carry a declared reason."""
import re, subprocess, sys, unittest
from pathlib import Path

try:
    import tomllib
except ImportError:  # pragma: no cover
    tomllib = None

ROOT = Path(__file__).resolve().parent.parent
SCAN = ("usr/libexec", "usr/lib", "usr/share/containers", "etc", "automation")
NAME = re.compile(r"MIOS_AI_[A-Z0-9_]+")


def ssot(root=ROOT):
    return tomllib.loads((root / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def reasons_missing(data):
    walk = data["generation"]["walk"]
    have = walk.get("mostly_dead_reasons", {})
    return [s for s in walk["mostly_dead_sections"] if not str(have.get(s, "")).strip()]


def unreachable(data, consumed):
    """[ai] keys whose MIOS_AI_* name a consumer reads but the walk suppresses."""
    walk = data["generation"]["walk"]
    keep = set(walk["emit_keep"]) | set(walk.get("emit_exempt", {}).get("names", []))
    return sorted(n for k, v in data["ai"].items() if not isinstance(v, dict)
                  for n in ["MIOS_AI_" + k.upper()] if n in consumed and n not in keep)


def consumed_names():
    out = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-z", "--", *SCAN],
                         capture_output=True, check=True).stdout.decode().split("\0")
    seen = set()
    for rel in out:
        if not rel or rel.endswith((".json", ".md", ".tsv", ".lock", ".gguf")):
            continue
        try:
            seen |= set(NAME.findall((ROOT / rel).read_text(errors="replace")))
        except OSError:
            pass
    return seen


class AiWalkMostlyDead(unittest.TestCase):
    def test_every_mostly_dead_table_has_a_reason(self):
        self.assertEqual(reasons_missing(ssot()), [])

    def test_no_consumed_ai_key_is_unreachable(self):
        self.assertEqual(unreachable(ssot(), consumed_names()), [])

    def test_probe_key_with_consumer_is_named(self):
        d = ssot()
        d["ai"]["probe_key"] = "x"
        self.assertEqual(unreachable(d, consumed_names() | {"MIOS_AI_PROBE_KEY"}),
                         ["MIOS_AI_PROBE_KEY"])

    def test_probe_key_kept_or_unconsumed_is_fine(self):
        d = ssot()
        d["ai"]["probe_key"] = "x"
        self.assertEqual(unreachable(d, consumed_names()), [])
        d["generation"]["walk"]["emit_keep"].append("MIOS_AI_PROBE_KEY")
        self.assertEqual(unreachable(d, consumed_names() | {"MIOS_AI_PROBE_KEY"}), [])

    def test_missing_reason_is_named(self):
        d = ssot()
        del d["generation"]["walk"]["mostly_dead_reasons"]["ai"]
        self.assertEqual(reasons_missing(d), ["ai"])


if __name__ == "__main__":
    sys.exit(unittest.main())
