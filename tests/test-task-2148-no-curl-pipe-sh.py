#!/usr/bin/env python3
"""task_2148: no curl|sh in the bake; syft/rekor-cli/cosign resolve from [security.toolchain].

Run: python3 tests/test-task-2148-no-curl-pipe-sh.py
Stub curl/git/install first on PATH log their argv; nothing is downloaded or installed.
"""
import hashlib, io, os, subprocess, tarfile, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def _extract_check():
    src = (ROOT / "automation/98-drift-checks.sh").read_text()
    i = src.find("check_no_curl_pipe_sh() {")
    if i < 0:
        return None
    j = src.index("\n}\n", i) + 3
    return src[i:j]


def run_check(tree: Path):
    fn = _extract_check()
    if fn is None:
        return None, "check_no_curl_pipe_sh missing"
    script = f'ROOT="{tree}"\nV=0\n_violation() {{ echo "VIOLATION: $*" >&2; V=1; }}\n{fn}\ncheck_no_curl_pipe_sh\nexit $V\n'
    p = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
    return p.returncode, p.stdout + p.stderr


def make_tree(tmp: Path, body: str, rel="automation/50-x.sh"):
    f = tmp / rel
    f.parent.mkdir(parents=True, exist_ok=True)
    f.write_text("#!/bin/bash\n" + body)
    (tmp / "automation").mkdir(exist_ok=True)
    (tmp / "usr/libexec").mkdir(parents=True, exist_ok=True)


class FitnessFunction(unittest.TestCase):
    def check(self, body, rel="automation/50-x.sh"):
        with tempfile.TemporaryDirectory() as d:
            make_tree(Path(d), body, rel)
            return run_check(Path(d))

    def test_flags_pipe_forms(self):
        for body in (
            "curl -sSfL https://x/install.sh | sh -s -- -b /usr/local/bin\n",
            "wget -qO- https://x/i | sudo bash\n",
            "curl -fsSL https://x/i \\\n   | sh\n",
            'bash -c "$(curl -fsSL https://x/i)"\n',
            "sh <(curl -fsSL https://x/i)\n",
        ):
            rc, out = self.check(body)
            self.assertEqual(rc, 1, body + out)
        rc, out = self.check("curl -fsSL https://x/i | bash\n", "usr/libexec/mios-thing")
        self.assertEqual(rc, 1, out)

    def test_allows_verified_download_and_comments(self):
        rc, out = self.check(
            "# never curl https://x | sh\n"
            "curl -fsSL https://x/a -o a\necho \"$sum  a\" | sha256sum -c -\n"
            "curl -s https://x/list | grep shell\n")
        self.assertEqual(rc, 0, out)

    def test_real_tree_is_clean(self):
        rc, out = run_check(ROOT)
        self.assertEqual(rc, 0, out)


class Ssot(unittest.TestCase):
    def test_toolchain_table(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["security"]["toolchain"]
        for tool in ("cosign", "syft", "rekor-cli"):
            self.assertTrue(t[tool]["release_url"].startswith("https://github.com/"), tool)
        for tool in ("syft", "rekor-cli"):
            for k in ("tag_re", "asset", "checksums"):
                self.assertTrue(t[tool][k], f"{tool}.{k}")

    def test_no_hardcoded_fallback_or_pipe(self):
        sbom = (ROOT / "automation/90-generate-sbom.sh").read_text()
        cos = (ROOT / "automation/49-cosign-policy.sh").read_text()
        self.assertNotIn("install.sh", sbom)
        self.assertNotIn("v1.19.0", sbom)
        self.assertNotIn("v2.6.4", cos)
        self.assertNotIn("MIOS_SECURITY_SIGSTORE_COSIGN_RELEASE_URL", cos)


class SyftStage(unittest.TestCase):
    """Run 90-generate-sbom.sh with stub curl/git/install first on PATH."""

    def run_stage(self, tamper=False):
        tmp = Path(tempfile.mkdtemp(prefix="mios-t2148-"))
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", str(tmp)]))
        bio = io.BytesIO()
        with tarfile.open(fileobj=bio, mode="w:gz") as tf:
            data = b"#!/bin/sh\necho syft\n"
            ti = tarfile.TarInfo("syft"); ti.size = len(data); ti.mode = 0o755
            tf.addfile(ti, io.BytesIO(data))
        blob = bio.getvalue()
        asset = "syft_9.9.9_linux_amd64.tar.gz"
        sums = f"{hashlib.sha256(blob).hexdigest()}  {asset}\n"
        if tamper:
            blob += b"x"
        (tmp / "fx").mkdir()
        (tmp / "fx" / asset).write_bytes(blob)
        (tmp / "fx" / "syft_9.9.9_checksums.txt").write_text(sums)
        bindir = tmp / "bin"; bindir.mkdir()
        log = tmp / "argv.log"
        stubs = {
            "curl": 'echo "curl $*" >> "$LOG"\nout="";url=""\nwhile [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift;; http*) url="$1";; esac; shift; done\n'
                    '[ -n "$out" ] && cp "$FX/${url##*/}" "$out"\nexit 0\n',
            "git": 'echo "git $*" >> "$LOG"\nprintf "abc\\trefs/tags/v9.9.9\\nabc\\trefs/tags/v1.0.0\\n"\n',
            "install": 'echo "install $*" >> "$LOG"\nexit 0\n',
            "sh": 'echo "SHELL-INVOKED $*" >> "$LOG"\nexit 0\n',
        }
        for n, b in stubs.items():
            (bindir / n).write_text("#!/bin/bash\n" + b); (bindir / n).chmod(0o755)
        env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}", LOG=str(log), FX=str(tmp / "fx"),
                   MIOS_USR_DIR=str(tmp / "usr"), MIOS_SBOM_DIR=str(tmp / "sbom"),
                   MIOS_VERSION_MANIFEST=str(tmp / "versions.tsv"), MIOS_TOML_ROOT=str(ROOT), MIOS_VENDOR_TOML=str(ROOT / "usr/share/mios/mios.toml"))
        p = subprocess.run(["bash", str(ROOT / "automation/90-generate-sbom.sh")], env=env,
                           capture_output=True, text=True, cwd=tmp)
        return p, log.read_text() if log.exists() else "", tmp

    def test_installs_verified_and_records(self):
        if subprocess.run(["bash", "-c", "command -v syft"], capture_output=True).returncode == 0:
            self.skipTest("real syft on PATH")
        p, log, tmp = self.run_stage()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("syft_9.9.9_linux_amd64.tar.gz", log)
        self.assertIn("syft_9.9.9_checksums.txt", log)
        self.assertNotIn("install.sh", log)
        self.assertNotIn("SHELL-INVOKED", log)
        self.assertIn("install -D -m 0755", log)
        # mios_record_resolved is the sole binaries.tsv writer; common.sh's userenv resets
        # MIOS_SBOM_DIR to the image path, so assert the manifest row plus the recorder call.
        rows = (tmp / "versions.tsv").read_text().split("\n")
        self.assertTrue(any(r.startswith("syft\tv9.9.9\t") for r in rows), rows)
        self.assertIn("resolved syft = v9.9.9", p.stderr + p.stdout)
        for f in ("90-generate-sbom.sh", "49-cosign-policy.sh"):
            self.assertIn("mios_record_resolved", (ROOT / "automation" / f).read_text())

    def test_checksum_mismatch_installs_nothing(self):
        if subprocess.run(["bash", "-c", "command -v syft"], capture_output=True).returncode == 0:
            self.skipTest("real syft on PATH")
        p, log, tmp = self.run_stage(tamper=True)
        self.assertEqual(p.returncode, 3, p.stdout + p.stderr)
        self.assertNotIn("install -D", log)
        self.assertFalse((tmp / "versions.tsv").exists())


if __name__ == "__main__":
    unittest.main()
