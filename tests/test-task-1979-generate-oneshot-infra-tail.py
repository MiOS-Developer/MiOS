#!/usr/bin/env python3
# AI-hint: task 1979 -- oneshot perms/WSL units share [unit_bases.*] in mios.toml and still render to their shipped unit files.
import re, sys, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
FAMILIES = {
    "perms-fixer": ["mios-libexec-perms.service", "mios-additionalimagestores-perms.service"],
    "wsl-oneshot": ["mios-wsl-init.service", "mios-wsl-runtime-dir.service",
                    "mios-wsl-interop-priority.service", "mios-wsl-early.service"],
}


def expand(ssot, unit):
    """Python mirror of tools/native/mios-unit-gen/src/unit_bases.rs for one unit."""
    decl = {k: dict(v) if isinstance(v, dict) else v for k, v in ssot["units"][unit].items()}
    name = decl.pop("base", None)
    if name is None:
        return decl
    if name not in ssot.get("unit_bases", {}):
        raise KeyError(f"unknown unit base {name}")
    for sec, kv in ssot["unit_bases"][name].items():
        dst = decl.setdefault(sec, {})
        for k, v in kv.items():
            dst.setdefault(k, v)
    return decl


def parse_unit(path):
    out, sec = {}, None
    for line in path.read_text().splitlines():
        if line.startswith("[") and line.endswith("]"):
            sec = line[1:-1]; out[sec] = {}
        elif sec and "=" in line and not line.startswith("#"):
            k, v = line.split("=", 1)
            out[sec].setdefault(k, []).append(v)
    return out


class OneshotBases(unittest.TestCase):
    def test_bases_declared_and_used(self):
        for base, units in FAMILIES.items():
            self.assertIn(base, SSOT.get("unit_bases", {}))
            for u in units:
                self.assertEqual(SSOT["units"][u].get("base"), base, u)

    def test_boilerplate_collapsed(self):
        for u in FAMILIES["perms-fixer"]:
            svc = SSOT["units"][u]["Service"]
            for k in ("NoNewPrivileges", "ProtectSystem", "Type", "RemainAfterExit"):
                self.assertNotIn(k, svc, f"{u} repeats {k}")
            self.assertNotIn("After", SSOT["units"][u]["Unit"])
        for u in FAMILIES["wsl-oneshot"]:
            self.assertNotIn("ConditionVirtualization", SSOT["units"][u]["Unit"], u)

    def test_expansion_matches_shipped_unit(self):
        for units in FAMILIES.values():
            for u in units:
                decl, shipped = expand(SSOT, u), parse_unit(ROOT / "usr/lib/systemd/system" / u)
                for sec in ("Unit", "Service", "Install"):
                    want = {k: v for k, v in decl[sec].items() if not re.match(r"comment", k)}
                    got = {re.sub(r"#\d+$", "", k): v for k, v in shipped[sec].items()}
                    for k, v in want.items():
                        base_k = re.sub(r"#\d+$", "", k)
                        if base_k.startswith("Exec"):
                            self.assertIn(base_k, got); continue
                        vals = " ".join(map(str, v if isinstance(v, list) else [v]))
                        self.assertIn(base_k, got, f"{u} [{sec}] lacks {k}")
                        for part in str(vals).split():
                            self.assertIn(part, " ".join(got[base_k]), f"{u} {k}")

    def test_backends_preserved(self):
        self.assertEqual(SSOT["units"]["mios-wsl-init.service"]["Service"]["ExecStart"], "/usr/libexec/mios/wsl-init")
        self.assertEqual(SSOT["units"]["mios-wsl-early.service"]["Service"]["ExecStart"], "/usr/libexec/mios/wsl-early")
        self.assertTrue(SSOT["unit_bases"]["perms-fixer"]["Service"]["NoNewPrivileges"] == "yes")

    def test_own_value_wins_and_negative(self):
        self.assertEqual(expand(SSOT, "mios-wsl-early.service")["Install"]["WantedBy"], "sysinit.target")
        bad = {"units": {"x.service": {"base": "nope"}}, "unit_bases": {}}
        with self.assertRaises(KeyError):
            expand(bad, "x.service")
        self.assertNotIn("base", expand(SSOT, "mios-wsl-init.service"))

    def test_generator_module_registered(self):
        lib = (ROOT / "tools/native/mios-unit-gen/src/lib.rs").read_text()
        self.assertIn("pub mod unit_bases;", lib)
        self.assertIn("unit_bases::expand", lib)


if __name__ == "__main__":
    sys.exit(unittest.main())
