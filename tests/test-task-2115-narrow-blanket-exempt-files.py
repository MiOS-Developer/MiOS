#!/usr/bin/env python3
"""Task 2115: exempt_files must not hide whole usr/libexec or usr/share/mios trees."""
import os, re, shutil, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
TREES = ("usr/libexec", "usr/share/mios")
LINT = next((p for p in ("/usr/bin/mios-hardcode-lint", "/usr/libexec/mios/mios-hardcode-lint") if os.access(p, os.X_OK)), None)


def exempt_files(path=TOML):
    return tomllib.loads(Path(path).read_text())["security"]["nohc_allowlist"]["exempt_files"]


def blanket(entries):
    """Entries that exempt a whole directory under a guarded tree."""
    out = []
    for e in entries:
        for t in TREES:
            if t in e.replace("\\", "") and (e.endswith("/.*") or e.endswith("/*") or not re.search(r"\.\w+\$$|\\\.\w+\$$", e)):
                out.append(e)
    return out


class T(unittest.TestCase):
    def test_no_blanket_glob(self):
        self.assertEqual(blanket(exempt_files()), [])

    def test_entries_are_existing_files(self):
        for e in exempt_files():
            if any(t in e for t in TREES):
                hits = [p for p in (ROOT / e.split("/")[0]).rglob("*") if re.search(e, p.relative_to(ROOT).as_posix())]
                self.assertEqual(len(hits), 1, e)

    def test_detector_negative(self):
        self.assertEqual(blanket([".*/usr/libexec/.*"]), [".*/usr/libexec/.*"])
        self.assertEqual(blanket([".*/usr/share/mios/.*"]), [".*/usr/share/mios/.*"])
        self.assertEqual(blanket(["usr/libexec/mios/x\\.py$"]), [])

    @unittest.skipUnless(LINT, "mios-hardcode-lint not installed")
    def test_lint_clean_for_port_ip(self):
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "usr/libexec").mkdir(parents=True)
            (Path(d) / "usr/share").mkdir(parents=True)
            shutil.copytree(ROOT / "usr/libexec/mios", Path(d) / "usr/libexec/mios", symlinks=True)
            shutil.copytree(ROOT / "usr/share/mios", Path(d) / "usr/share/mios", symlinks=True)
            r = subprocess.run([LINT, d], env={**os.environ, "MIOS_HARDCODE_LINT_SOFT": "1"}, capture_output=True, text=True, timeout=300)
            self.assertNotRegex(r.stdout + r.stderr, r"HARDCODED-(PORT/IP|TAILNET-IP)")


if __name__ == "__main__":
    unittest.main()
