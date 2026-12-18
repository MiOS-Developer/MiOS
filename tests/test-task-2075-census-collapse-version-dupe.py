#!/usr/bin/env python3
"""Task 2075: version-family census + check_version_family_collapse.

A version pinned in [image.sidecars] must exist once. Any other
version-named key carrying the same hand-authored literal is a dupe that has
to derive from it (${MIOS_...} reference) or be refresh-pins-managed
(version_from). Run: python3 tests/test-task-2075-census-collapse-version-dupe.py
"""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
FLOATING = {"latest", "main", "stable", "cuda", "cpu", "vulkan"}


def walk(node, path=()):
    if isinstance(node, dict):
        for k, v in node.items():
            yield from walk(v, path + (k,))
    elif isinstance(node, str):
        yield ".".join(path), node, path


def tag_version(ref):
    m = re.search(r":v?([0-9][^:/@]*)$", ref)
    return m.group(1) if m and "${" not in ref.split(":")[-1] else None


def census(data):
    """{version: [dotted keys]} for sidecar pins and version-named literals."""
    fam = {}
    sidecars = data.get("image", {}).get("sidecars", {})
    for name, ref in sidecars.items():
        v = tag_version(ref) if isinstance(ref, str) else None
        if v and v not in FLOATING:
            fam.setdefault(v, []).append("image.sidecars." + name)
    for dotted, val, path in walk(data):
        if dotted.startswith("image.sidecars"):
            continue
        if "version" in path[-1].lower() and "${" not in val:
            v = val.lstrip("v")
            if v in fam:
                fam[v].append(dotted)
    return fam


def collapse_violations(data):
    """Families whose extra keys are hand-authored literals not managed by version_from."""
    bad = []
    for v, keys in census(data).items():
        extra = [k for k in keys if not k.startswith("image.sidecars.")]
        for k in extra:
            parent = data
            for part in k.split(".")[:-1]:
                parent = parent[part]
            if "version_from" in parent:
                continue
            bad.append((v, k))
    return bad


class VersionFamilyCollapse(unittest.TestCase):
    def test_repo_ssot_has_no_hand_authored_dupes(self):
        data = tomllib.loads(TOML.read_text())
        self.assertEqual(collapse_violations(data), [])

    def test_devpod_tag_derives_from_rde_version(self):
        data = tomllib.loads(TOML.read_text())
        ref = data["image"]["sidecars"]["devpod"]
        self.assertIn("${MIOS_RDE_DEVPOD_VERSION}", ref)
        self.assertRegex(data["rde"]["devpod_version"], r"^\d+\.\d+\.\d+$")

    def test_negative_duplicate_literal_is_flagged(self):
        data = {"image": {"sidecars": {"x": "r/x:1.2.3"}}, "other": {"x_version": "1.2.3"}}
        self.assertEqual(collapse_violations(data), [(("1.2.3"), "other.x_version")])

    def test_negative_derived_and_managed_are_clean(self):
        data = {"image": {"sidecars": {"x": "r/x:1.2.3"}},
                "a": {"x_version": "${MIOS_X_VERSION}"},
                "b": {"version_from": "image.sidecars.x", "version": "1.2.3"}}
        self.assertEqual(collapse_violations(data), [])

    def test_negative_floating_tags_ignored(self):
        data = {"image": {"sidecars": {"x": "r/x:latest"}}, "a": {"x_version": "latest"}}
        self.assertEqual(collapse_violations(data), [])


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=2) and 0)
