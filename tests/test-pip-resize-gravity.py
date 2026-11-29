#!/usr/bin/env python3
# AI-hint: Two-sided CLI gate for the PiP handling merged from mios-pip-resize-gravity: `mios-pip-gravity check` reports the shipped magnet-resize, rail swap and inertia mass model, selects the flick model, and refuses broken values.
# AI-related: tools/native/mios-pip-gravity/src/main.rs, tools/native/mios-pip-gravity/src/gravity.rs, usr/share/mios/mios.toml [desktop.pip_gravity], usr/share/doc/mios/desktop-pip.md
# AI-functions: find_binary, section, TestPipResizeGravity
#
# The geometry itself (magnet-resize 8 px off a window, portrait rails, the anchored rail choice, the mass models and
# the re-plan fixed point) is unit-tested in gravity.rs against the real code; this file holds the SSOT -> binary
# contract. MIOS_PIP_GRAVITY_BIN=<path> selects the binary (default: the tree's tools/native build, else PATH, else
# the installed one).
import os, re, shutil, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SSOT = ROOT / "usr/share/mios/mios.toml"
FRAGMENTS = ROOT / "usr/lib/mios/mios.d"
MUSL = "x86_64-unknown-linux-musl"
MERGED_KEYS = ("resize_snap_proximity_px", "rail_swap_px", "rail_swap_travel_frac", "mass_model")


def find_binary():
    override = os.environ.get("MIOS_PIP_GRAVITY_BIN")
    if override:
        return override if os.access(override, os.X_OK) else None
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "tools/native/target")
    cands = [target / MUSL / "release/mios-pip-gravity", target / MUSL / "debug/mios-pip-gravity",
             target / "release/mios-pip-gravity", target / "debug/mios-pip-gravity",
             Path(shutil.which("mios-pip-gravity") or "/nonexistent"),
             Path("/usr/libexec/mios/mios-pip-gravity"), Path("/usr/bin/mios-pip-gravity")]
    return next((str(c) for c in cands if c.is_file() and os.access(c, os.X_OK)), None)


def section(text):
    """(start, end) of [desktop.pip_gravity] and its sub-tables in the SSOT text."""
    start = text.index("\n[desktop.pip_gravity]\n") + 1
    end = text.index("\n[desktop.dock]\n", start) + 1
    return start, end


class TestPipResizeGravity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = find_binary()
        if not cls.bin:
            raise unittest.SkipTest("cannot run: no mios-pip-gravity (build tools/native or set MIOS_PIP_GRAVITY_BIN)")
        cls.text = SSOT.read_text(encoding="utf-8")
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-pip-resize-gravity-"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def check(self, edit=None):
        """`mios-pip-gravity check` over the vendor SSOT (optionally edited inside [desktop.pip_gravity]) alone."""
        text = self.text
        if edit is not None:
            start, end = section(text)
            text = text[:start] + edit(text[start:end]) + text[end:]
        vendor = self.tmp / "mios.toml"
        vendor.write_text(text, encoding="utf-8")
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        env.update(MIOS_VENDOR_TOML=str(vendor), MIOS_VENDOR_TOML_D=str(FRAGMENTS),
                   MIOS_HOST_TOML="/nonexistent/mios.toml", MIOS_HOST_TOML_D="/nonexistent/mios.d",
                   MIOS_USER_TOML="/nonexistent/user.toml", MIOS_USER_TOML_D="/nonexistent/user.d")
        r = subprocess.run([self.bin, "check"], env=env, capture_output=True, text=True, timeout=60)
        return r.returncode, r.stdout, r.stderr

    def sub(self, pattern, repl):
        def edit(block):
            out, n = re.subn(pattern, repl, block, flags=re.M)
            self.assertEqual(n, 1, f"the SSOT no longer carries {pattern!r}")
            return out
        return edit

    def test_the_ssot_ships_the_merged_values(self):
        acc = tomllib.loads(self.text)["desktop"]["pip_gravity"]
        self.assertEqual((acc["resize_snap_proximity_px"], acc["rail_swap_px"], acc["rail_swap_travel_frac"], acc["mass_model"]),
                         (32, 120, 0.25, "inertia"), "on by default, with main's inertia model")
        self.assertEqual(acc["stack_gap"], "theme.shell.edge_margin_px", "the magnet-resize gap is the shared edge margin")
        self.assertEqual(acc["flick"], {"min_mass": 0.1, "swap_speed_px_s": [150.0, 30.0], "swap_distance": [0.5, 0.05],
                                        "pull": [0.6, 0.04], "stiffness": [0.7, 0.03], "velocity_smoothing": 0.6})

    def test_check_reports_the_shipped_handling(self):
        rc, out, err = self.check()
        self.assertEqual(rc, 0, err)
        self.assertIn("ok enabled=", out)
        self.assertIn("resize_snap=32 rail_swap=120 mass_model=inertia", out)
        self.assertNotIn("lacks", err, "the shipped SSOT sets every merged key")

    def test_the_flick_model_is_selected_by_the_ssot(self):
        rc, out, err = self.check(self.sub(r'^mass_model = "inertia"', 'mass_model = "flick"'))
        self.assertEqual(rc, 0, err)
        self.assertIn("mass_model=flick", out)

    def test_an_older_ssot_turns_the_merged_handling_off(self):
        def drop(block):
            for k in MERGED_KEYS:
                block, n = re.subn(rf"^{k} = .*\n", "", block, flags=re.M)
                self.assertEqual(n, 1, k)
            return block
        rc, out, err = self.check(drop)
        self.assertEqual(rc, 0, err)
        self.assertIn("resize_snap=0 rail_swap=0 mass_model=inertia", out)
        for k in MERGED_KEYS:
            self.assertIn(k, err, "check names the missing key")

    def test_broken_values_are_refused(self):
        for name, edit, needle in (
            ("unknown mass model", self.sub(r'^mass_model = "inertia"', 'mass_model = "heavy"'), "mass_model"),
            ("negative proximity", self.sub(r"^resize_snap_proximity_px = 32", "resize_snap_proximity_px = -1"), "resize_snap_proximity_px"),
            ("swap without a travel cap", self.sub(r"^rail_swap_travel_frac = 0.25", "rail_swap_travel_frac = 0"), "rail_swap_travel_frac"),
            ("malformed flick factor", self.sub(r"^pull = \[0.6, 0.04\]", "pull = [-1.0, 0.04]"), "flick"),
        ):
            rc, out, err = self.check(edit)
            self.assertEqual(rc, 2, f"{name}: {out} {err}")
            self.assertIn(needle, err, name)

    def test_flick_without_its_table_is_refused(self):
        def edit(block):
            block = self.sub(r'^mass_model = "inertia"', 'mass_model = "flick"')(block)
            return re.sub(r"(?ms)^\[desktop\.pip_gravity\.flick\]\n.*", "", block)
        rc, _, err = self.check(edit)
        self.assertEqual(rc, 2, err)
        self.assertIn("flick", err)

    def test_a_missing_table_is_refused(self):
        rc, _, err = self.check(lambda block: "")
        self.assertEqual(rc, 2, err)


if __name__ == "__main__":
    unittest.main()
