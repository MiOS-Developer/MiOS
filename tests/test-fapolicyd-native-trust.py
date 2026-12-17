#!/usr/bin/env python3
# AI-hint: Unit test for native /usr/libexec/mios fapolicyd trust enrollment: the SSOT-derived list, the generated trust.d drop-in, and the fapolicyd-trust drift check failing with "missing" and the path when a binary is absent.
# AI-related: usr/lib/fapolicyd/mios-native-trust, tools/drift-checks.py fapolicyd-trust, automation/40-fapolicyd-trust.sh, /usr/share/mios/mios.toml [build.native] [security.fapolicyd_trust]
"""Fixture image roots only: never touches the host's fapolicyd rules or trust database."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
HELPER = os.path.join(REPO, "usr/lib/fapolicyd/mios-native-trust")
DRIFT = os.path.join(REPO, "tools/drift-checks.py")

SSOT = """
[security.fapolicyd_trust]
roots = ["/usr/bin", "/usr/libexec"]
manifest_path = "/etc/fapolicyd/trust.d/mios-native"
max_path_bytes = 400
libexec_dir = "/usr/libexec/mios"
libexec_manifest_path = "/etc/fapolicyd/trust.d/mios-libexec"

[build.native]
windows_only = ["win-only"]

[build.native.categories.cli]
binaries = ["miosd", "win-only"]
install_dir = "/usr/bin"
compat_dirs = ["/usr/libexec/mios"]

[build.native.categories.apps]
binaries = ["plain-app"]
install_dir = "/usr/bin"
compat_dirs = []

[build.native.categories.daemons]
binaries = ["mios-node", "mios-inputd"]
install_dir = "/usr/libexec/mios"
compat_dirs = []

[build.native.aliases.mios-build-status]
binary = "miosd"
platform = "linux"

[[build.native.linux.exceptions]]
scope = "usr/libexec/mios"
binaries = ["mios-tmux"]

[[build.native.linux.exceptions]]
scope = "usr/lib/mios/portal"
binaries = ["mios-portal"]
"""


def _load():
    loader = importlib.machinery.SourceFileLoader("mios_native_trust_t", HELPER)
    spec = importlib.util.spec_from_loader("mios_native_trust_t", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _elf(path: str, payload: bytes) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(b"\x7fELF" + payload)
    os.chmod(path, 0o755)


class NativeTrust(unittest.TestCase):
    def setUp(self) -> None:
        self.mnt = _load()
        self.root = tempfile.mkdtemp(prefix="mios-fapolicyd-")
        os.makedirs(os.path.join(self.root, "usr/share/mios"))
        with open(os.path.join(self.root, "usr/share/mios/mios.toml"), "w", encoding="utf-8") as fh:
            fh.write(SSOT)
        _elf(os.path.join(self.root, "usr/bin/miosd"), b"miosd")
        _elf(os.path.join(self.root, "usr/libexec/mios/mios-node"), b"node")
        # The compat link is not itself enrolled: fapolicyd judges its target.
        os.symlink("../../bin/miosd", os.path.join(self.root, "usr/libexec/mios/miosd"))
        _elf(os.path.join(self.root, "usr/libexec/mios/mios-inputd"), b"inputd")
        _elf(os.path.join(self.root, "usr/libexec/mios/extra/copied-in"), b"copied")
        with open(os.path.join(self.root, "usr/libexec/mios/script.sh"), "w") as fh:
            fh.write("#!/bin/sh\n")
        self.doc = self.mnt.load_ssot(self.root)
        # The drift check reads its phase script and helper from the source root.
        for rel in ("automation/40-fapolicyd-trust.sh", "usr/lib/fapolicyd/mios-native-trust"):
            os.makedirs(os.path.dirname(os.path.join(self.root, rel)), exist_ok=True)
            shutil.copy(os.path.join(REPO, rel), os.path.join(self.root, rel))

    def tearDown(self) -> None:
        shutil.rmtree(self.root, ignore_errors=True)

    def drift(self, *extra: str) -> subprocess.CompletedProcess:
        env = dict(os.environ, MIOS_DRIFT_ROOT=self.root)
        return subprocess.run([sys.executable, DRIFT, "fapolicyd-trust", *extra],
                              capture_output=True, text=True, env=env)

    def test_expected_is_derived_from_the_build_catalog(self) -> None:
        want = self.mnt.expected(self.doc)
        self.assertEqual(want, {
            "/usr/bin/miosd": "required",            # through the libexec compat link
            "/usr/libexec/mios/mios-inputd": "required",
            "/usr/libexec/mios/mios-node": "required",
            "/usr/libexec/mios/mios-tmux": "optional",
        })
        self.assertNotIn("/usr/bin/plain-app", want)
        self.assertNotIn("/usr/bin/win-only", want)

    def test_write_enrolls_every_native_binary_and_verifies(self) -> None:
        self.assertEqual(self.mnt.write(self.root, self.doc), 0)
        manifest = os.path.join(self.root, "etc/fapolicyd/trust.d/mios-libexec")
        entries = self.mnt.parse_manifest(manifest)
        self.assertEqual(sorted(entries), [
            "/usr/bin/miosd", "/usr/libexec/mios/extra/copied-in",
            "/usr/libexec/mios/mios-inputd", "/usr/libexec/mios/mios-node"])
        self.assertEqual(oct(os.stat(manifest).st_mode & 0o777), "0o644")
        self.assertEqual(self.mnt.verify(self.root, self.doc, [manifest]), [])
        r = self.drift()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("drop-in", r.stdout)

    def test_drift_check_names_a_binary_missing_from_the_drop_in(self) -> None:
        self.assertEqual(self.mnt.write(self.root, self.doc), 0)
        manifest = os.path.join(self.root, "etc/fapolicyd/trust.d/mios-libexec")
        kept = [l for l in open(manifest).read().splitlines() if "mios-node" not in l]
        with open(manifest, "w") as fh:
            fh.write("\n".join(kept) + "\n")
        r = self.drift("--manifest", manifest, "--image-root", self.root)
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stderr, r"missing.*/usr/libexec/mios/mios-node")

    def test_stale_hash_is_reported(self) -> None:
        self.assertEqual(self.mnt.write(self.root, self.doc), 0)
        _elf(os.path.join(self.root, "usr/libexec/mios/mios-node"), b"rebuilt")
        manifest = os.path.join(self.root, "etc/fapolicyd/trust.d/mios-libexec")
        problems = self.mnt.verify(self.root, self.doc, [manifest])
        self.assertTrue(any("stale" in p and "mios-node" in p for p in problems), problems)

    def test_present_optional_binary_must_be_enrolled(self) -> None:
        self.assertEqual(self.mnt.write(self.root, self.doc), 0)
        _elf(os.path.join(self.root, "usr/libexec/mios/mios-tmux"), b"tmux")
        manifest = os.path.join(self.root, "etc/fapolicyd/trust.d/mios-libexec")
        problems = self.mnt.verify(self.root, self.doc, [manifest])
        self.assertIn("missing from fapolicyd trust drop-in: /usr/libexec/mios/mios-tmux", problems)

    def test_write_fails_when_a_required_binary_is_absent(self) -> None:
        os.unlink(os.path.join(self.root, "usr/libexec/mios/mios-inputd"))
        self.assertEqual(self.mnt.write(self.root, self.doc), 1)
        self.assertFalse(os.path.exists(os.path.join(self.root, "etc/fapolicyd/trust.d/mios-libexec")))

    def test_group_writable_binary_is_not_trusted(self) -> None:
        os.chmod(os.path.join(self.root, "usr/libexec/mios/mios-node"), 0o775)
        self.assertEqual(self.mnt.write(self.root, self.doc), 1)

    def test_drift_check_fails_when_phase_40_stops_enrolling(self) -> None:
        open(os.path.join(self.root, "automation/40-fapolicyd-trust.sh"), "w").close()
        r = self.drift()
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stderr, r"missing: /usr/libexec/mios/mios-node")

    def test_drift_check_fails_when_roots_do_not_cover_a_binary(self) -> None:
        path = os.path.join(self.root, "usr/share/mios/mios.toml")
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(SSOT.replace('roots = ["/usr/bin", "/usr/libexec"]', 'roots = ["/usr/bin"]'))
        r = self.drift()
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stderr, r"missing: /usr/libexec/mios/mios-node is under no")


if __name__ == "__main__":
    unittest.main()
