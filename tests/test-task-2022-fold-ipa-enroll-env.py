#!/usr/bin/env python3
# AI-hint: Gate for task 2022: etc/mios/ipa-enroll.env is a [dotfiles.registry.ipa-enroll] surface; the engine renders it byte-identically from [identity.ipa] and flags drift.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/theme/templates/ipa-enroll.env.tmpl, tools/lib/miosd.sh, usr/libexec/mios/mios-dotfiles-render, etc/mios/ipa-enroll.env
# AI-functions: engine, scratch_tree, TestIpaEnrollRegistry
import os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ENGINE = (str(ROOT / "tools/lib/miosd.sh"), "mios-dotfiles-render")
FILES = ("usr/share/mios/mios.toml", "usr/share/mios/theme/templates/ipa-enroll.env.tmpl", "etc/mios/ipa-enroll.env")


def scratch_tree(tmp):
    """A private tree holding only what the surface reads; the engine renders into it, never into the repo."""
    root = Path(tmp) / "root"
    for rel in FILES:
        src = ROOT / rel
        if src.is_file():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, root / rel)
    return root


def engine(root, *args):
    env = dict(os.environ, MIOS_RESOLVER_NATIVE="0", MIOS_DB_AUTHORITATIVE="0", MIOS_TOML_ROOT=str(root),
               MIOS_THEME_ROOT=str(root), MIOS_VENDOR_TOML=str(root / "usr/share/mios/mios.toml"),
               MIOS_VENDOR_TOML_D=str(root / "none.d"), MIOS_HOST_TOML=str(root / "no-host.toml"),
               MIOS_USER_TOML=str(root / "no-user.toml"), MIOS_HOST_TOML_D=str(root / "no-host.d"),
               MIOS_USER_TOML_D=str(root / "no-user.d"), HOME=str(root / "home"))
    r = subprocess.run([*ENGINE, *args], env=env, capture_output=True, text=True)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())  # no miosd build; the message names the build command
    return r


class TestIpaEnrollRegistry(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = scratch_tree(tmp.name)
        self.env = self.root / "etc/mios/ipa-enroll.env"
        self.toml = self.root / "usr/share/mios/mios.toml"

    def test_registry_block_declares_the_surface(self):
        text = (ROOT / FILES[0]).read_text()
        block = re.search(r"^\[dotfiles\.registry\.ipa-enroll\]\n(.*?)(?=^\[|\Z)", text, re.S | re.M)
        self.assertIsNotNone(block, "[dotfiles.registry.ipa-enroll] missing")
        self.assertIn('target   = "etc/mios/ipa-enroll.env"', block.group(1))

    def test_check_is_green_on_the_committed_file(self):
        r = engine(self.root, "check", "ipa-enroll")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_render_is_byte_identical_to_committed(self):
        committed = (ROOT / "etc/mios/ipa-enroll.env").read_bytes()
        self.env.unlink()
        r = engine(self.root, "render", "ipa-enroll")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.env.read_bytes(), committed)

    def test_ssot_edit_reaches_the_file_and_drift_is_flagged(self):
        self.toml.write_text(self.toml.read_text().replace('realm = "MIOS.INTERNAL"', 'realm = "LAB.EXAMPLE"', 1))
        self.assertNotEqual(engine(self.root, "check", "ipa-enroll").returncode, 0)   # committed file now stale
        self.assertEqual(engine(self.root, "render", "ipa-enroll").returncode, 0)
        self.assertIn('MIOS_IPA_REALM="LAB.EXAMPLE"\n', self.env.read_text())
        self.assertEqual(engine(self.root, "check", "ipa-enroll").returncode, 0)

    def test_hand_edit_of_the_file_is_flagged(self):
        self.env.write_text(self.env.read_text().replace('"admin"', '"root"'))
        self.assertNotEqual(engine(self.root, "check", "ipa-enroll").returncode, 0)

    def test_enabled_bool_is_lowercase_shell_literal(self):
        self.toml.write_text(re.sub(r"(\[identity\.ipa\]\nenabled = )false", r"\1true", self.toml.read_text(), count=1))
        engine(self.root, "render", "ipa-enroll")
        self.assertIn('MIOS_IPA_ENABLED="true"\n', self.env.read_text())

    def test_missing_committed_file_is_flagged(self):
        self.env.unlink()
        self.assertNotEqual(engine(self.root, "check", "ipa-enroll").returncode, 0)

    def test_drift_check_is_wired_to_the_engine(self):
        sh = (ROOT / "automation/98-drift-checks.sh").read_text()
        body = re.search(r"^check_ipa_enroll_projection\(\) \{\n(.*?)^\}", sh, re.S | re.M).group(1)
        self.assertIn("mios-dotfiles-render", body)
        self.assertIn("check ipa-enroll", body)
        self.assertNotIn("_run_deployment_projection", body)

    def test_unit_gen_no_longer_writes_the_file_in_sync(self):
        toml = (ROOT / FILES[0]).read_text()
        plan = re.search(r"^unit_projections = \[(.*?)\]", toml, re.M).group(1)
        self.assertNotIn("ipa-enroll", plan)
        self.assertNotIn('args = ["ipa-enroll"', toml)


if __name__ == "__main__":
    unittest.main()
