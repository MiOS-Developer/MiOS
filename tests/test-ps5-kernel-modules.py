# AI-hint: The PS5 image omits dracut's virtiofs modules when the PS5 kernel has no virtiofs driver.
# AI-related: usr/libexec/mios/ps5/mios-ps5, Containerfile.ps5
import os
import re
import subprocess
import tempfile
import unittest

ROOT = os.environ.get("MIOS_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
with open(os.path.join(ROOT, "usr/libexec/mios/ps5/mios-ps5"), encoding="utf-8") as fh:
    SRC = fh.read()
FN = re.search(r"^kernel_has_module\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)


class KernelHasModule(unittest.TestCase):
    def has(self, name, files=(), builtin=""):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "1.2", "kernel"))
            for f in files:
                open(os.path.join(d, "1.2", "kernel", f), "w").close()
            with open(os.path.join(d, "1.2", "modules.builtin"), "w", encoding="utf-8") as fh:
                fh.write(builtin)
            return subprocess.run(["bash", "-euo", "pipefail", "-c", FN + 'kernel_has_module 1.2 "$1"', "_", name],
                                  env={**os.environ, "MIOS_PS5_MODULES": d}, check=False).returncode == 0

    def test_loadable_builtin_and_absent(self):
        self.assertTrue(self.has("virtiofs", ["virtiofs.ko.xz"]))
        self.assertTrue(self.has("virtiofs", builtin="kernel/fs/fuse/virtiofs.ko\n"))
        self.assertTrue(self.has("snd-hda", ["snd_hda.ko"]))
        self.assertTrue(self.has("snd_hda", ["snd-hda.ko"]))
        self.assertFalse(self.has("virtiofs", ["virtio.ko"], "kernel/fs/fuse/fuse.ko\n"))

    def test_both_dracut_modules_are_omitted_only_without_virtiofs(self):
        block = re.search(r'if ! kernel_has_module "\$kver" virtiofs; then.*?\n    fi\n', SRC, re.S).group(0)
        self.assertIn('omit_dracutmodules+=" virtiofs import-virtiofs-systemd-credentials "', block)
        self.assertLess(SRC.index(block), SRC.index("DRACUT_NO_XATTR=1 dracut"))


class WifiFirmwareAdmission(unittest.TestCase):
    def check(self, phase, *, mounted=True, source=None, staged=None, param=True,
              fw="nxp/pcieuartiw620_combo_v1.bin"):
        fn = re.search(r"^wifi_firmware_check\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)
        with tempfile.TemporaryDirectory() as tmp:
            loader, dst = os.path.join(tmp, "efi"), os.path.join(tmp, "firmware")
            src = os.path.join(loader, "lib", "nxp", "pcieuartiw620_combo_v1.bin")
            target = os.path.join(dst, "nxp", "pcieuartiw620_combo_v1.bin")
            for path, data in ((src, source), (target, staged)):
                if data is not None:
                    os.makedirs(os.path.dirname(path), exist_ok=True)
                    with open(path, "wb") as out:
                        out.write(data)
            path_param = os.path.join(tmp, "firmware_class_path")
            with open(path_param, "w", encoding="utf-8") as out:
                out.write(dst if param else "/wrong")
            cmd = (
                'die() { echo "$*" >&2; exit 1; }; log() { :; }; '
                'mountpoint() { [ "$MOCK_MOUNTED" = yes ]; }; '
                'modprobe() { exit 98; }; ' + fn +
                'wifi_firmware_check "$@"'
            )
            result = subprocess.run(
                ["bash", "-euo", "pipefail", "-c", cmd, "_",
                 phase, loader, dst, fw, path_param],
                env={**os.environ, "MOCK_MOUNTED": "yes" if mounted else "no"},
                capture_output=True, text=True, timeout=5)
            # No staging, overwrite or module operation occurs in admission.
            for path, data in ((src, source), (target, staged)):
                if data is None:
                    self.assertFalse(os.path.exists(path))
                else:
                    with open(path, "rb") as observed:
                        self.assertEqual(observed.read(), data)
            self.assertNotEqual(result.returncode, 98)
            return result

    def test_missing_mount_fails_even_with_prior_firmware(self):
        r = self.check("pre", mounted=False, staged=b"fixture")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not mounted", r.stderr)

    def test_missing_and_empty_source_fail_before_module_load(self):
        for payload in (None, b""):
            with self.subTest(payload=payload):
                self.assertNotEqual(self.check("pre", source=payload).returncode, 0)

    def test_loader_present_pre_valid_post_requires_staging(self):
        self.assertEqual(self.check("pre", source=b"fixture").returncode, 0)
        self.assertNotEqual(self.check("post", source=b"fixture").returncode, 0)

    def test_valid_existing_staged_firmware_is_not_overwritten(self):
        for phase in ("pre", "post"):
            self.assertEqual(self.check(phase, source=b"fixture", staged=b"fixture").returncode, 0)
            self.assertEqual(self.check(phase, staged=b"fixture").returncode, 0)

    def test_conflicting_or_empty_staged_firmware_fails_closed(self):
        for staged in (b"", b"different"):
            self.assertNotEqual(self.check("pre", source=b"fixture", staged=staged).returncode, 0)

    def test_post_checks_firmware_class_path_and_rejects_unsafe_name(self):
        self.assertNotEqual(self.check("post", source=b"x", staged=b"x", param=False).returncode, 0)
        self.assertNotEqual(self.check("pre", source=b"x", fw="../other.bin").returncode, 0)

    def test_generated_unit_requires_mount_and_preserves_upstream_exec(self):
        drop = re.search(r'put "\$s/ps5-stage-firmware\.service\.d/10-mios-ps5-admission\.conf".*?^EOF',
                         SRC, re.S | re.M).group(0)
        self.assertIn("RequiresMountsFor=/boot/efi", drop)
        self.assertIn("After=boot-efi.mount", drop)
        self.assertIn("wifi-firmware-check pre", drop)
        self.assertIn("wifi-firmware-check post", drop)
        self.assertNotIn("ExecStart=", drop)
        self.assertNotIn("modprobe", drop)


if __name__ == "__main__":
    unittest.main()
