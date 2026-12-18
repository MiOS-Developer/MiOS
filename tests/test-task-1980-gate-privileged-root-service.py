#!/usr/bin/env python3
"""task_1980: root/unconfined .service units must be on a justified
[security.privileged_units] roster, and the roster must cover the units the
task names. Negative cases prove the checker rejects an unlisted root unit and
an unjustified roster entry."""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REQUIRED = [
    "k3s.service", "mios-k3s-init.service", "mios-libvirtd-setup.service",
    "mios-ha-bootstrap.service", "mios-mok-enroll.service",
    "mios-luks-enroll.service", "mios-ceph-bootstrap.service",
    "mios-freeipa-enroll.service",
]


def roster_problems(data, root_units):
    """Return problems: roster entries lacking a justification, and root
    units (given) that are absent from the roster."""
    pu = data.get("security", {}).get("privileged_units", {})
    roster = set(pu.get("root", [])) | set(pu.get("unconfined", []))
    just = pu.get("justification", {})
    bad = [f"{u}: no justification" for u in sorted(roster)
           if len(str(just.get(u, "")).strip()) < 20]
    bad += [f"{u}: root unit not on roster" for u in sorted(root_units)
            if u not in roster]
    return bad


def root_services(unit_dir):
    out = []
    for f in sorted(unit_dir.glob("*.service")):
        txt = f.read_text(errors="replace")
        if re.search(r"^\s*User\s*=\s*(?!root\b)\S", txt, re.M):
            continue
        out.append(f.name)
    return out


class T(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            cls.data = tomllib.load(fh)

    def test_required_units_on_roster_with_justification(self):
        pu = self.data["security"]["privileged_units"]
        for u in REQUIRED:
            self.assertIn(u, pu.get("root", []), u)
        self.assertEqual(roster_problems(self.data, []), [])

    def test_required_units_are_ssot_units(self):
        for u in REQUIRED:
            if u == "mios-k3s-init.service":
                continue  # no such unit on main; roster entry is forward-looking
            self.assertIn(u, self.data["units"], u)

    def test_negative_unlisted_root_unit(self):
        self.assertEqual(
            roster_problems(self.data, ["mios-rogue.service"]),
            ["mios-rogue.service: root unit not on roster"])

    def test_negative_unjustified_entry(self):
        d = {"security": {"privileged_units": {"root": ["x.service"], "justification": {}}}}
        self.assertEqual(roster_problems(d, []), ["x.service: no justification"])

    def test_required_root_units_in_tree_are_listed(self):
        listed = set(self.data["security"]["privileged_units"]["root"])
        for u in REQUIRED:
            if (ROOT / "usr/lib/systemd/system" / u).exists():
                self.assertIn(u, listed)

    # --- drift check, run against scratch roots only -------------------------
    def drift(self, extra_unit=None, toml_edit=None):
        tmp = Path(tempfile.mkdtemp(prefix="mios-t1980-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        self.assertNotEqual(tmp.resolve(), Path("/"))  # never the real root
        (tmp / "usr/share/mios").mkdir(parents=True)
        (tmp / "usr/lib/systemd/system").mkdir(parents=True)
        txt = (ROOT / "usr/share/mios/mios.toml").read_text()
        if toml_edit:
            txt = toml_edit(txt)
        (tmp / "usr/share/mios/mios.toml").write_text(txt)
        if extra_unit:
            (tmp / "usr/lib/systemd/system" / extra_unit).write_text(
                "[Service]\nType=oneshot\nExecStart=/usr/bin/true\n")
        env = dict(os.environ, MIOS_DRIFT_ROOT=str(tmp))
        return subprocess.run(
            [sys.executable, str(ROOT / "tools/drift-checks.py"), "unit-security"],
            capture_output=True, text=True, env=env)

    def test_drift_check_passes_on_listed_root_unit(self):
        self.assertEqual(self.drift("k3s.service").returncode, 0)

    def test_drift_check_refuses_unlisted_root_service(self):
        r = self.drift("mios-rogue.service")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("mios-rogue.service", r.stderr)

    def test_drift_check_refuses_unjustified_roster_entry(self):
        r = self.drift(toml_edit=lambda t: t.replace(
            '"k3s.service" = "', '"k3s.service-x" = "', 1))
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("k3s.service", r.stderr)

    def test_generator_has_privilege_module_and_legacy_baseline(self):
        src = ROOT / "tools/native/mios-unit-gen/src"
        self.assertIn("check_root_service", (src / "privilege.rs").read_text())
        self.assertIn("privilege::check_root_service", (src / "lib.rs").read_text())
        self.assertTrue(self.data["security"]["privileged_units"]["legacy_root"])


if __name__ == "__main__":
    unittest.main()
