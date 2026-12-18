#!/usr/bin/env python3
# AI-hint: Task 1906 -- mios-template-conform emits spanned miette diagnostics on stderr, stdout summary unchanged.
# AI-related: tools/native/mios-template-conform/src/diag.rs
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-task-1906-target")

CONFIG = """[ai_tag]
max_unconforming = 10
[templates.unit]
match = '^etc/.*\\.service$'
comment = 'hash'
required_header = true
required_markers = ['[Install]']
"""


def build():
    # Build in an isolated one-member workspace copy: the full tools/native workspace
    # also resolves unrelated crates (wry, pyo3) that an offline registry may not hold.
    native = os.path.join(ROOT, "tools/native")
    ws = os.path.join(TARGET + "-ws")
    shutil.rmtree(ws, ignore_errors=True)
    os.makedirs(ws)
    shutil.copytree(os.path.join(native, "mios-template-conform"), os.path.join(ws, "mios-template-conform"))
    shutil.copy(os.path.join(native, "Cargo.lock"), ws)
    manifest = open(os.path.join(native, "Cargo.toml"), encoding="utf-8").read()
    manifest = re.sub(r"(?s)(members\s*=\s*\[).*?\]", r'\1"mios-template-conform"]', manifest, count=1)
    open(os.path.join(ws, "Cargo.toml"), "w", encoding="utf-8").write(manifest)
    env = dict(os.environ, PATH=TOOLCHAIN + ":" + os.environ["PATH"],
               CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=TARGET)
    r = subprocess.run(["cargo", "build", "--offline", "-p", "mios-template-conform"],
                       cwd=ws, env=env, capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(r.stderr)
    for sub in ("x86_64-unknown-linux-musl/debug", "debug"):
        b = os.path.join(TARGET, sub, "mios-template-conform")
        if os.path.exists(b):
            return b
    raise RuntimeError("built binary not found under " + TARGET)


class Conform(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = build()

    def run_root(self, files):
        d = tempfile.mkdtemp(prefix="t1906-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(d + "/usr/share/mios/templates")
        os.makedirs(d + "/etc")
        open(d + "/usr/share/mios/mios.toml", "w").write(CONFIG)
        open(d + "/usr/share/mios/templates/unit", "w").write("unit template\n")
        for n, body in files.items():
            open(d + "/" + n, "w", encoding="utf-8").write(body)
        return subprocess.run([self.bin, "--root", d], capture_output=True, text=True)

    def test_missing_header_is_spanned_with_help(self):
        r = self.run_root({"etc/a.service": "# héllo unit\n\n[Unit]\nX=1\n[Install]\n"})
        self.assertRegex(r.stdout, r"^\[conformance\] checked=\d+ unconforming=1 ceiling=10$")
        self.assertIn("etc/a.service: Missing AI-hint header (required by unit)", r.stderr)
        self.assertIn("mios::conform::missing_header", r.stderr)
        self.assertIn("[Unit]", r.stderr)          # excerpt of the offending line
        self.assertIn("mios new unit", r.stderr)   # help text
        self.assertNotIn("mios::", r.stdout)

    def test_missing_install_section_help(self):
        r = self.run_root({"etc/b.service": "# AI-hint: x\n[Unit]\nX=1\n"})
        self.assertIn("mios::conform::missing_marker", r.stderr)
        self.assertIn("add an [Install] section", r.stderr)
        self.assertIn("unconforming=1", r.stdout)

    def test_conforming_file_has_no_diagnostic(self):
        r = self.run_root({"etc/c.service": "# AI-hint: x\n[Unit]\n[Install]\n"})
        self.assertIn("unconforming=0", r.stdout)
        self.assertNotIn("mios::conform", r.stderr)
        self.assertEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
