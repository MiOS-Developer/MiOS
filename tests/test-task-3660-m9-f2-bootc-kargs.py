#!/usr/bin/env python3
# AI-hint: task_3660 -- kargs.d / dracut.conf.d fold keeps the effective kernel cmdline and dracut config byte-identical and lowers the data-domain ceilings.
import hashlib, os, shutil, tempfile, tomllib, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# sha256 of effective_text() on the folded tree incl. the 30-security.toml karg added on main (19 kargs files, 5 dracut files).
GOLDEN = "53d88b9693a5e3f67d7eab6a3e24e1c5540c2a6bd58b9100ddd75e248e7e5b73"
MAX_KARGS_FILES, MAX_DRACUT_FILES, DATA_MAX_FILES = 13, 1, 703


def effective_text(root):
    kd = os.path.join(root, "usr/lib/bootc/kargs.d")
    out = []
    for f in sorted(os.listdir(kd)):
        if f.endswith(".toml"):
            with open(os.path.join(kd, f), "rb") as fh:
                d = tomllib.load(fh)
            out.append((d.get("kargs", []), d.get("match-architectures")))
    text = ""
    for arch in ("x86_64", "aarch64"):
        text += arch + " " + " ".join(k for ks, m in out if m is None or arch in m for k in ks) + "\n"
    dd = os.path.join(root, "usr/lib/dracut/dracut.conf.d")
    lines = []
    for f in sorted(os.listdir(dd)):
        if f.endswith(".conf"):
            with open(os.path.join(dd, f)) as fh:
                lines += [l for l in fh.read().splitlines() if l.strip() and not l.lstrip().startswith("#")]
    return text + "DRACUT\n" + "\n".join(lines)


def digest(root):
    return hashlib.sha256(effective_text(root).encode()).hexdigest()


def count(root, sub, ext):
    return len([f for f in os.listdir(os.path.join(root, sub)) if f.endswith(ext)])


class Fold(unittest.TestCase):
    def test_effective_output_identical(self):
        self.assertEqual(digest(ROOT), GOLDEN)

    def test_one_file_per_kind(self):
        self.assertEqual(count(ROOT, "usr/lib/dracut/dracut.conf.d", ".conf"), MAX_DRACUT_FILES)
        self.assertLessEqual(count(ROOT, "usr/lib/bootc/kargs.d", ".toml"), MAX_KARGS_FILES)

    def test_ceilings_lowered(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            t = tomllib.load(fh)
        self.assertLessEqual(t["legibility"]["file_budget"]["domains"]["data"]["max_files"], DATA_MAX_FILES)
        self.assertLessEqual(t["legibility"]["max_tracked_files"], 4578)

    def _scratch(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, True)
        for sub in ("usr/lib/bootc/kargs.d", "usr/lib/dracut/dracut.conf.d"):
            os.makedirs(os.path.join(d, sub))
            for f in os.listdir(os.path.join(ROOT, sub)):
                with open(os.path.join(ROOT, sub, f), "rb") as s, open(os.path.join(d, sub, f), "wb") as o:
                    o.write(s.read())
        return d

    def test_negative_changed_karg_detected(self):
        d = self._scratch()
        p = os.path.join(d, "usr/lib/bootc/kargs.d/00-mios.toml")
        s = open(p).read().replace("pti=on", "pti=off")
        s = s.replace("console=tty0", "console=tty1")
        open(p, "w").write(s)
        self.assertNotEqual(digest(d), GOLDEN)

    def test_negative_reorder_detected(self):
        d = self._scratch()
        p = os.path.join(d, "usr/lib/dracut/dracut.conf.d/10-mios-initramfs.conf")
        if not os.path.exists(p):
            self.skipTest("dracut fold absent")
        ls = open(p).read().splitlines()
        open(p, "w").write("\n".join(reversed(ls)) + "\n")
        self.assertNotEqual(digest(d), GOLDEN)

    def test_negative_extra_file_detected(self):
        d = self._scratch()
        open(os.path.join(d, "usr/lib/dracut/dracut.conf.d/99-extra.conf"), "w").write('add_drivers+=" x "\n')
        self.assertNotEqual(digest(d), GOLDEN)


if __name__ == "__main__":
    unittest.main()
