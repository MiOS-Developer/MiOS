#!/usr/bin/env python3
# AI-hint: A signed delta written by mios-rechunk is rebuilt by mios-oci-delta-apply, and a wrong key or changed bundle is refused.
# AI-related: usr/libexec/mios/build/mios-rechunk, usr/libexec/mios/mios-oci-delta-apply, tools/lib/miosd.sh
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

RUN = str(Path(__file__).resolve().parents[4] / "tools/lib/miosd.sh")


def tool(name, *args):
    return subprocess.run([RUN, name, *map(str, args)], capture_output=True, text=True, check=False)


class TestRechunkDelta(unittest.TestCase):
    def setUp(self):
        if tool("mios-rechunk", "--help").returncode == 127:
            self.skipTest("needs miosd: cd src/mios-rs && cargo build -p miosd")
        if not shutil.which("zstd") or not shutil.which("openssl"):
            self.skipTest("needs zstd and openssl")
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.dir = Path(held.name)
        self.old, self.new, self.out, self.tar = (self.dir / n for n in ("old", "new", "out", "delta.tar"))
        self.old.mkdir()
        (self.new / "subdir").mkdir(parents=True)
        for name in ("signer", "other"):
            self.openssl("genpkey", "-algorithm", "ed25519", "-out", self.dir / name)
            self.openssl("pkey", "-in", self.dir / name, "-pubout", "-out", self.dir / f"{name}.pub")

    def openssl(self, *args):
        subprocess.run(["openssl", *map(str, args)], check=True, capture_output=True)

    def build(self):
        done = tool("mios-rechunk", self.old, self.new, self.tar, "--key", self.dir / "signer")
        self.assertEqual(done.returncode, 0, done.stderr)

    def apply(self, key="signer.pub"):
        return tool("mios-oci-delta-apply", self.old, self.out, self.tar, "--key", self.dir / key)

    def test_rechunk_roundtrip(self):
        (self.old / "file1.txt").write_bytes(b"A" * 2_000_000)  # more than one block
        (self.old / "file2.txt").write_bytes(b"B" * 100_000)
        files = {
            "file1.txt": b"A" * 2_000_000,  # unchanged
            "file2.txt": b"B" * 50_000,  # truncated
            "subdir/file3.txt": b"C" * 50_000,  # new
            "empty": b"",
        }
        for name, data in files.items():
            (self.new / name).write_bytes(data)
        self.build()
        self.assertLess(self.tar.stat().st_size, 20_000)
        done = self.apply()
        self.assertEqual(done.returncode, 0, done.stderr)
        built = {str(p.relative_to(self.out)): p.read_bytes() for p in self.out.rglob("*") if p.is_file()}
        self.assertEqual(built, files)

    def test_signed_rechunk(self):
        (self.old / "file1.txt").write_text("Test content")
        (self.new / "file1.txt").write_text("Test content modified")
        self.assertNotEqual(tool("mios-rechunk", self.old, self.new, self.tar).returncode, 0)
        self.assertFalse(self.tar.exists(), "a bundle was written without a key")
        self.build()
        self.assertNotEqual(self.apply("other.pub").returncode, 0)
        good = self.tar.read_bytes()
        self.tar.write_bytes(good.replace(b"file1.txt", b"file9.txt"))
        self.assertNotEqual(self.apply().returncode, 0)
        self.assertFalse(list(self.out.rglob("file*")))
        self.tar.write_bytes(good)
        done = self.apply()
        self.assertEqual(done.returncode, 0, done.stderr)


if __name__ == "__main__":
    unittest.main()
