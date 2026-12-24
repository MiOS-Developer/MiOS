#!/usr/bin/env python3
"""automation/77-composefs-verity.sh backs up prepare-root.conf and has mios-dotfiles-render write it."""
import os
import re
import shlex
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENGINE = (str(ROOT / "tools/lib/miosd.sh"), "mios-dotfiles-render")
SCRIPT_PATH = ROOT / "automation/77-composefs-verity.sh"
TOML_PATH = ROOT / "usr/share/mios/mios.toml"
CONF = (ROOT / "usr/lib/ostree/prepare-root.conf").read_text()


def run_77(tmp, mode):
    """Run the script so that it can only touch `tmp`: SSOT copy with the requested mode, scratch conf."""
    tmp = Path(tmp)
    toml = tmp / "mios.toml"
    toml.write_text(re.sub(r'(?m)^composefs_mode = .*$', f'composefs_mode = "{mode}"', TOML_PATH.read_text()))
    # The script takes one program path, and the checkout's own link has no program behind it.
    engine = tmp / "engine"
    engine.write_text(f'#!/usr/bin/env bash\nexec {shlex.join(ENGINE)} "$@"\n')
    engine.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
    env.update(MIOS_TOML=str(toml), MIOS_TOML_ROOT=str(ROOT), COMPOSEFS_CONF=str(tmp / "conf"),
               MIOS_DOTFILES_RENDER=str(engine),
               MIOS_COMPOSEFS_NATIVE="false")  # test the bash render path, not the native miosd shim
    r = subprocess.run(["bash", str(SCRIPT_PATH)], env=env, capture_output=True, text=True, cwd=tmp)
    if r.returncode == 127 and "needs miosd" in r.stderr:
        raise unittest.SkipTest(r.stderr.strip())  # no miosd build; the message names the build command
    return r


class ModeSelect(unittest.TestCase):
    def test_script_renders_both_modes_and_off_skips(self):
        for mode, want in (("verity", CONF), ("yes", CONF.replace("enabled = verity", "enabled = yes"))):
            with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
                (Path(tmp) / "conf").write_text("old\n")
                r = run_77(tmp, mode)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual((Path(tmp) / "conf").read_text(), want)
                self.assertEqual((Path(tmp) / "conf.orig").read_text(), "old\n")  # .orig stays in bash
        with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
            r = run_77(tmp, "off")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertFalse((Path(tmp) / "conf").exists())


if __name__ == "__main__":
    unittest.main()
