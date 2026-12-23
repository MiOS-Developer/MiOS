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
                open(os.path.join(kernel, "kernel", f), "w").close()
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


if __name__ == "__main__":
    unittest.main()
