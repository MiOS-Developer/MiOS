#!/usr/bin/env python3
# AI-hint: Task 3628 (M8 U1): `mios-gen render-tmux-theme --runtime` renders tmux.conf and mios.omp.json in-process, with no python3, theme_sync.py or mios-unit-gen subprocess.
# AI-doc: usr/share/doc/mios/manual/tools.md
# AI-related: tools/native/mios-gen/src/runtime_render.rs, tools/native/mios-gen/src/terminal.rs, usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl
"""Run as `python3 tests/test-task-3628-m8-u1-pure-rust.py`.

Source checks always run (they fail on the unchanged base). Behaviour checks need a built
mios-gen: set MIOS_GEN_BIN, or build it into tools/native/target / the lane target dir.
"""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TERMINAL_RS = ROOT / "tools/native/mios-gen/src/terminal.rs"
RENDER_RS = ROOT / "tools/native/mios-gen/src/runtime_render.rs"
TEMPLATE_REL = "usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl"


def find_binary():
    cands = [os.environ.get("MIOS_GEN_BIN", "")]
    for base in (ROOT / "tools/native/target", Path("/var/tmp/mios-lane-x570-t3628/target")):
        for tri in ("x86_64-unknown-linux-musl/", ""):
            for prof in ("release", "debug"):
                cands.append(str(base / tri / prof / "mios-gen"))
    for c in cands:
        if c and Path(c).is_file() and os.access(c, os.X_OK):
            # A binary older than the module is the unchanged base build: not usable evidence.
            if RENDER_RS.exists() and Path(c).stat().st_mtime < RENDER_RS.stat().st_mtime:
                continue
            return c
    return None


BIN = find_binary()


def render(out, scratch, root=ROOT, extra_env=None, user_toml=None):
    """Run the render with an empty PATH (no python3, no mios-unit-gen) and a scratch HOME."""
    user = scratch / "user.toml"
    if user_toml is None:
        user.unlink(missing_ok=True)
    else:
        user.write_text(user_toml, encoding="utf-8")
    env = {
        "PATH": str(scratch / "empty-bin"),
        "HOME": str(scratch / "home"),
        "MIOS_TOML_ROOT": str(root),
        "MIOS_HOST_TOML": str(scratch / "absent-host.toml"),
        "MIOS_USER_TOML": str(user),
    }
    env.update(extra_env or {})
    return subprocess.run([BIN, "render-tmux-theme", "--root", str(root), "--runtime", str(out)],
                          env=env, capture_output=True, text=True)


class RuntimeCallersNameTheirRoot(unittest.TestCase):
    """A terminal starts in the caller's home, so a relative root cannot find the installed SSOT."""

    def test_terminal_and_login_shell_pass_the_installed_root(self):
        for rel, calls in (("usr/libexec/mios/mios-terminal", 2), ("etc/profile.d/50-mios.sh", 1)):
            text = (ROOT / rel).read_text(encoding="utf-8")
            self.assertEqual(text.count("render-tmux-theme --root / --runtime"), calls, rel)
            self.assertNotIn("render-tmux-theme --runtime", text, rel)


class SourceTests(unittest.TestCase):
    def test_no_subprocess_for_runtime_render(self):
        text = TERMINAL_RS.read_text(encoding="utf-8")
        for needle in ("theme_sync", "find_unit_gen", "MIOS_UNIT_GEN", "--render-prompt"):
            self.assertNotIn(needle, text, f"terminal.rs still shells out ({needle})")
        self.assertTrue(RENDER_RS.is_file(), "runtime_render.rs missing")
        self.assertNotIn("Command::new", RENDER_RS.read_text(encoding="utf-8"))


@unittest.skipUnless(BIN, "no fresh mios-gen binary (set MIOS_GEN_BIN)")
class RenderTests(unittest.TestCase):
    def setUp(self):
        self.td = Path(tempfile.mkdtemp(prefix="mios-3628-"))
        (self.td / "empty-bin").mkdir()
        (self.td / "home").mkdir()
        self.addCleanup(shutil.rmtree, self.td, True)

    def test_vendor_render_has_keys_and_prompt(self):
        out = self.td / "rt"
        r = render(out, self.td)
        self.assertEqual(r.returncode, 0, r.stderr)
        keys = (ROOT / "usr/share/mios/tmux/mios-keys.tmux.conf").read_text(encoding="utf-8")
        self.assertIn(keys, (out / "tmux.conf").read_text(encoding="utf-8"))
        omp = (out / "mios.omp.json").read_text(encoding="utf-8")
        self.assertTrue(omp.endswith("}\n"))
        self.assertTrue(omp.isascii())
        self.assertNotIn("@MIOS:", omp)
        self.assertIn("blocks", json.loads(omp))

    def test_ascii_glyph_mode_rewrites_powerline(self):
        out = self.td / "rt"
        r = render(out, self.td, user_toml='[theme.prompt]\nglyph_mode = "ascii"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        segs = [s for b in json.loads((out / "mios.omp.json").read_text())["blocks"] for s in b["segments"]]
        self.assertTrue(segs)
        self.assertFalse([s for s in segs if s["style"] == "powerline"])
        self.assertFalse([s for s in segs if "powerline_symbol" in s])

    def test_bad_glyph_mode_fails_and_writes_nothing(self):
        out = self.td / "rt"
        r = render(out, self.td, user_toml='[theme.prompt]\nglyph_mode = "emoji"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("glyph modes", r.stderr)
        self.assertFalse((out / "mios.omp.json").exists())
        self.assertFalse((out / "tmux.conf").exists())

    def test_unknown_template_token_fails_and_writes_nothing(self):
        root = self.td / "root"
        (root / "usr/share/mios").mkdir(parents=True)
        shutil.copy(ROOT / "usr/share/mios/mios.toml", root / "usr/share/mios/mios.toml")
        tmpl = root / TEMPLATE_REL
        tmpl.parent.mkdir(parents=True)
        tmpl.write_text(
            (ROOT / TEMPLATE_REL).read_text(encoding="utf-8").replace("@MIOS:accent@", "@MIOS:no_such_token@", 1),
            encoding="utf-8")
        out = self.td / "rt"
        r = render(out, self.td, root=root)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no_such_token", r.stderr)
        self.assertFalse((out / "mios.omp.json").exists())


if __name__ == "__main__":
    unittest.main()
