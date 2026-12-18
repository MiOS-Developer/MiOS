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


if __name__ == "__main__":
    unittest.main()
