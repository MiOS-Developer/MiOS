#!/usr/bin/env python3
"""Task 2005: retired units leave no SSOT block, enable line or pod membership."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
RETIRED = ["mios-code-server", "mios-llm-heavy-alt"]


def load(path=TOML):
    with open(path, "rb") as fh:
        return tomllib.load(fh)


def leftovers(d, root):
    """Return the places a retired unit still lingers."""
    out = []
    for u in RETIRED:
        if u in d.get("containers", {}):
            out.append(f"containers.{u}")
        if u in d.get("quadlets", {}).get("enable", {}):
            out.append(f"quadlets.enable.{u}")
        for pod, v in d.get("pods", {}).items():
            if isinstance(v, dict) and u in v.get("members", []):
                out.append(f"pods.{pod}.members")
        for sub in ("usr/lib/systemd/system", "usr/share/containers/systemd"):
            for f in (root / sub).glob(f"{u}.*"):
                out.append(str(f.relative_to(root)))
    return out


class RetiredUnits(unittest.TestCase):
    def test_shipped_tree_clean(self):
        self.assertEqual(leftovers(load(), ROOT), [])

    def test_migration_notes_gone(self):
        t = TOML.read_text()
        self.assertNotIn("Migration note: the legacy datastore service (UID 821)", t)
        self.assertNotIn("Migration note: the retired CPU-inference service (UID 823)", t)

    def test_live_ide_unit_kept(self):
        self.assertIn("mios-ide", load()["containers"])

    def test_detector_flags_leftovers(self):
        d = {"containers": {"mios-code-server": {}},
             "quadlets": {"enable": {"mios-code-server": False}},
             "pods": {"p": {"members": ["mios-llm-heavy-alt"]}}}
        self.assertEqual(len(leftovers(d, ROOT)), 3)

    def test_detector_flags_stray_unit_file(self):
        import tempfile
        with tempfile.TemporaryDirectory() as t:
            r = Path(t)
            (r / "usr/lib/systemd/system").mkdir(parents=True)
            (r / "usr/share/containers/systemd").mkdir(parents=True)
            (r / "usr/share/containers/systemd/mios-llm-heavy-alt.container").write_text("")
            self.assertEqual(len(leftovers({}, r)), 1)


if __name__ == "__main__":
    unittest.main()
