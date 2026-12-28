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
CLUSTER_FN = re.search(r"^kernel_require_cluster_netfilter\(\) \{.*?^\}\n", SRC, re.S | re.M).group(0)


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

    def cluster(self, config, files=(), builtin=""):
        with tempfile.TemporaryDirectory() as d:
            kernel = os.path.join(d, "1.2")
            os.makedirs(os.path.join(kernel, "kernel"))
            for f in files:
                with open(os.path.join(kernel, "kernel", f), "w", encoding="utf-8"): pass
            with open(os.path.join(kernel, "modules.builtin"), "w", encoding="utf-8") as fh:
                fh.write(builtin)
            with open(os.path.join(kernel, "config"), "w", encoding="utf-8") as fh:
                fh.write(config)
            return subprocess.run(
                ["bash", "-euo", "pipefail", "-c",
                 'die() { echo "$*" >&2; exit 1; }\n'+FN+CLUSTER_FN+'kernel_require_cluster_netfilter 1.2'],
                env={**os.environ, "MIOS_PS5_MODULES": d},
                capture_output=True, text=True, check=False)

    def test_cluster_provider_accepts_loadable_and_builtin_modules(self):
        result = self.cluster("CONFIG_NETFILTER_XT_MATCH_NFACCT=m\nCONFIG_NETFILTER_NETLINK_ACCT=m\n",
                              ["xt_nfacct.ko.xz", "nfnetlink_acct.ko.zst"])
        self.assertEqual(result.returncode, 0, result.stderr)
        result = self.cluster("CONFIG_NETFILTER_XT_MATCH_NFACCT=y\nCONFIG_NETFILTER_NETLINK_ACCT=y\n",
                              builtin="kernel/net/netfilter/xt_nfacct.ko\nkernel/net/netfilter/nfnetlink_acct.ko\n")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cluster_provider_rejects_observed_ps5_config_and_missing_package(self):
        result = self.cluster("# CONFIG_NETFILTER_XT_MATCH_NFACCT is not set\nCONFIG_NETFILTER_NETLINK_ACCT=m\n",
                              ["nfnetlink_acct.ko"])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("lacks CONFIG_NETFILTER_XT_MATCH_NFACCT", result.stderr)
        result = self.cluster("CONFIG_NETFILTER_XT_MATCH_NFACCT=m\nCONFIG_NETFILTER_NETLINK_ACCT=m\n",
                              ["xt_nfacct.ko"])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("nfnetlink_acct but its module is not packaged", result.stderr)

    def test_cluster_contract_called_before_initramfs_generation(self):
        self.assertLess(SRC.index('kernel_require_cluster_netfilter "$kver"'),
                        SRC.index("DRACUT_NO_XATTR=1 dracut"))

    def test_both_dracut_modules_are_omitted_only_without_virtiofs(self):
        block = re.search(r'if ! kernel_has_module "\$kver" virtiofs; then.*?\n    fi\n', SRC, re.S).group(0)
        self.assertIn('omit_dracutmodules+=" virtiofs import-virtiofs-systemd-credentials "', block)
        self.assertLess(SRC.index(block), SRC.index("DRACUT_NO_XATTR=1 dracut"))


class WifiFirmwareAdmission(unittest.TestCase):
    FUNCTIONS = SRC.split("wifi_iw620_present() {", 1)[1].split("wifi_firmware_admission() {", 1)[0]
    FUNCTIONS = "wifi_iw620_present() {" + FUNCTIONS

    def check(self, phase, *, mounted=True, fstype="vfat", device="expected",
              source=None, staged=None, param=True, label_ok=True, concurrent=False,
              source_link=False, staged_link=False,
              fw="nxp/pcieuartiw620_combo_v1.bin", expected_stage=None):
        with tempfile.TemporaryDirectory() as tmp:
            loader, dst = os.path.join(tmp, "efi"), os.path.join(tmp, "firmware")
            src = os.path.join(loader, "lib", "nxp", "pcieuartiw620_combo_v1.bin")
            target = os.path.join(dst, "nxp", "pcieuartiw620_combo_v1.bin")
            for path, data in ((src, source), (target, staged)):
                if data is not None:
                    os.makedirs(os.path.dirname(path), exist_ok=True)
                    is_link = source_link if path == src else staged_link
                    real = path + ".fixture" if is_link else path
                    with open(real, "wb") as out:
                        out.write(data)
                    if is_link:
                        os.symlink(real, path)
            path_param = os.path.join(tmp, "firmware_class_path")
            with open(path_param, "w", encoding="utf-8") as out:
                out.write(dst if param else "/wrong")
            cmd = (
                'die() { echo "$*" >&2; exit 1; }; log() { :; }; '
                'mountpoint() { [ "$MOCK_MOUNTED" = yes ]; }; '
                'findmnt() { printf "%s %s\\n" "$MOCK_FSTYPE" "$MOCK_DEVICE"; }; '
                'readlink() { printf "%s\\n" "$3"; }; '
                'restorecon() { [ "$MOCK_LABEL" = yes ]; }; '
                'modprobe() { exit 98; }; '
                'ln() { if [ "$MOCK_CONCURRENT" = yes ]; then printf race > "$4"; return 1; fi; command ln "$@"; }; '
                + self.FUNCTIONS + 'wifi_firmware_check "$@"'
            )
            result = subprocess.run(
                ["bash", "-euo", "pipefail", "-c", cmd, "_",
                 phase, loader, dst, fw, path_param, "expected"],
                env={**os.environ, "MOCK_MOUNTED": "yes" if mounted else "no",
                     "MOCK_FSTYPE": fstype, "MOCK_DEVICE": device,
                     "MOCK_LABEL": "yes" if label_ok else "no",
                     "MOCK_CONCURRENT": "yes" if concurrent else "no"},
                capture_output=True, text=True, timeout=5)
            # Source and existing staged bytes are never overwritten; only a
            # previously missing target may be created with verified mode.
            actual_stage = expected_stage if expected_stage is not None else staged
            for path, data in ((src, source), (target, actual_stage)):
                if data is None:
                    self.assertFalse(os.path.exists(path), path)
                else:
                    with open(path, "rb") as observed:
                        self.assertEqual(observed.read(), data)
            if staged is None and actual_stage is not None and not concurrent:
                self.assertEqual(os.stat(target).st_mode & 0o777, 0o644)
            if os.path.isdir(os.path.dirname(target)):
                self.assertFalse(any(name.startswith(".mios-wifi.") for name in os.listdir(os.path.dirname(target))))
            self.assertNotEqual(result.returncode, 98)
            return result

    def test_missing_mount_no_prior_fails_but_valid_prior_is_retained(self):
        r = self.check("pre", mounted=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("missing Wi-Fi firmware", r.stderr)
        for phase in ("pre", "post"):
            # Uncovered fake loader content is ignored and prior is retained.
            self.assertEqual(self.check(phase, mounted=False, source=b"uncovered", staged=b"fixture").returncode, 0)
        self.assertNotEqual(self.check("pre", mounted=False, source=b"uncovered").returncode, 0)

    def test_wrong_mounted_device_or_filesystem_fails_even_with_prior(self):
        for kwargs in ({"fstype": "ext4"}, {"device": "intruder"}):
            r = self.check("pre", staged=b"fixture", **kwargs)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("unexpected device or filesystem", r.stderr)

    def test_missing_and_empty_source_fail_before_module_load(self):
        for payload in (None, b""):
            with self.subTest(payload=payload):
                self.assertNotEqual(self.check("pre", source=payload).returncode, 0)

    def test_loader_present_pre_atomically_stages_post_requires_stage(self):
        self.assertEqual(self.check("pre", source=b"fixture", expected_stage=b"fixture").returncode, 0)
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

    def test_symlink_payload_or_stage_is_rejected(self):
        self.assertNotEqual(self.check("pre", source=b"x", source_link=True).returncode, 0)
        self.assertNotEqual(self.check("pre", source=b"x", staged=b"x", staged_link=True).returncode, 0)

    def test_failed_label_cleans_only_own_stage_and_temp(self):
        r = self.check("pre", source=b"fixture", label_ok=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("cannot label", r.stderr)

    def test_concurrent_stage_is_preserved_not_overwritten(self):
        r = self.check("pre", source=b"fixture", concurrent=True, expected_stage=b"race")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("changed concurrently", r.stderr)

    def hardware(self, devices):
        with tempfile.TemporaryDirectory() as tmp:
            for i, (vendor, device) in enumerate(devices):
                d = os.path.join(tmp, str(i))
                os.makedirs(d)
                for key, content in (("vendor", vendor), ("device", device)):
                    if content is not None:
                        with open(os.path.join(d, key), "w", encoding="utf-8") as out:
                            out.write(content)
            return subprocess.run(["bash", "-euo", "pipefail", "-c",
                                   "log() { :; }; " + self.FUNCTIONS + 'wifi_iw620_present "$1"',
                                   "_", tmp], capture_output=True, timeout=5).returncode

    def test_hardware_exact_match_known_other_and_unknown(self):
        self.assertEqual(self.hardware([("0x1b4b", "0x2b56")]), 0)
        self.assertEqual(self.hardware([("0x14c3", "0x7925")]), 1)
        self.assertEqual(self.hardware([("0x1b4b", "0x9999")]), 1)
        self.assertEqual(self.hardware([("bad", "0x7925")]), 255)
        self.assertEqual(self.hardware([("0x14c3", None)]), 255)
        self.assertEqual(self.hardware([]), 255)

    def test_generated_unit_requests_optional_mount_and_preserves_upstream_exec(self):
        drop = re.search(r'put "\$s/ps5-stage-firmware\.service\.d/10-mios-ps5-admission\.conf".*?^EOF',
                         SRC, re.S | re.M).group(0)
        self.assertIn("Wants=boot-efi.mount", drop)
        self.assertIn("After=boot-efi.mount", drop)
        self.assertIn("ExecCondition=/usr/libexec/mios/ps5/mios-ps5 wifi-firmware-hardware", drop)
        self.assertIn("wifi-firmware-check pre", drop)
        self.assertIn("wifi-firmware-check post", drop)
        self.assertNotIn("RequiresMountsFor", drop)
        self.assertNotIn("ExecStart=", drop)
        self.assertNotIn("modprobe", drop)


if __name__ == "__main__":
    unittest.main()
