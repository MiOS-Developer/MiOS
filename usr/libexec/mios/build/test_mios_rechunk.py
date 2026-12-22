#!/usr/bin/env python3
# AI-hint: Unit and regression test suite for mios_rechunk functionality.
# AI-related: mios-rechunk, mios-oci-delta-apply
# AI-functions: setUp, tearDown, test_rechunk_roundtrip, test_only_the_private_key_can_sign, TestRechunkDelta

import hashlib
import io
import json
import os
import sys
import unittest
import tempfile
import tarfile
import subprocess
import shutil

class TestRechunkDelta(unittest.TestCase):
    def setUp(self):
        self.tmpdir = tempfile.TemporaryDirectory()
        self.old_dir = os.path.join(self.tmpdir.name, "old")
        self.new_dir = os.path.join(self.tmpdir.name, "new")
        self.out_dir = os.path.join(self.tmpdir.name, "out")
        self.delta_tar = os.path.join(self.tmpdir.name, "delta.tar")

        self.rechunk_bin = os.path.join(os.path.dirname(os.path.abspath(__file__)), "mios-rechunk")
        self.apply_bin = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "mios-oci-delta-apply")

        os.makedirs(self.old_dir)
        os.makedirs(self.new_dir)
        self.priv, self.pub = self._keypair("trusted")

    def _keypair(self, name):
        from cryptography.hazmat.primitives import serialization as ser
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        key = Ed25519PrivateKey.generate()
        priv, pub = (os.path.join(self.tmpdir.name, f"{name}.{x}") for x in ("key", "pub"))
        with open(priv, "wb") as f:
            f.write(key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption()))
        with open(pub, "wb") as f:
            f.write(key.public_key().public_bytes(ser.Encoding.PEM, ser.PublicFormat.SubjectPublicKeyInfo))
        return priv, pub

    def _apply(self, key):
        return subprocess.run([sys.executable, self.apply_bin, self.old_dir, self.out_dir, self.delta_tar,
                               "--key", key], capture_output=True, text=True)

    def _repack(self, change):
        """Rewrite the bundle's members through change(dict of name -> bytes)."""
        with tarfile.open(self.delta_tar) as tar:
            members = {m.name: tar.extractfile(m).read() for m in tar if m.isfile()}
        change(members)
        with tarfile.open(self.delta_tar, "w") as tar:
            for name, data in members.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))

    def tearDown(self):
        self.tmpdir.cleanup()

    def test_rechunk_roundtrip(self):
        with open(os.path.join(self.old_dir, "file1.txt"), "w") as f:
            f.write("A" * 2_000_000)  # > 1MB
        with open(os.path.join(self.old_dir, "file2.txt"), "w") as f:
            f.write("B" * 100_000)

        os.makedirs(os.path.join(self.new_dir, "subdir"))
        with open(os.path.join(self.new_dir, "file1.txt"), "w") as f:
            f.write("A" * 2_000_000) # Unchanged
        with open(os.path.join(self.new_dir, "file2.txt"), "w") as f:
            f.write("B" * 50_000)    # Changed (truncated)
        with open(os.path.join(self.new_dir, "subdir", "file3.txt"), "w") as f:
            f.write("C" * 50_000)    # New file

        subprocess.run([sys.executable, self.rechunk_bin, self.old_dir, self.new_dir, self.delta_tar, "--key", self.priv], check=True)

        self.assertTrue(os.path.exists(self.delta_tar))

        self.assertEqual(self._apply(self.pub).returncode, 0)

        with open(os.path.join(self.new_dir, "file1.txt"), "r") as f1, open(os.path.join(self.out_dir, "file1.txt"), "r") as f2:
            self.assertEqual(f1.read(), f2.read())

        with open(os.path.join(self.new_dir, "file2.txt"), "r") as f1, open(os.path.join(self.out_dir, "file2.txt"), "r") as f2:
            self.assertEqual(f1.read(), f2.read())

        with open(os.path.join(self.new_dir, "subdir", "file3.txt"), "r") as f1, open(os.path.join(self.out_dir, "subdir", "file3.txt"), "r") as f2:
            self.assertEqual(f1.read(), f2.read())

    def test_only_the_private_key_can_sign(self):
        with open(os.path.join(self.new_dir, "file1.txt"), "w") as f:
            f.write("Test content")
        sign = [sys.executable, self.rechunk_bin, self.old_dir, self.new_dir, self.delta_tar, "--key"]
        subprocess.run(sign + [self.priv], check=True)
        self.assertEqual(self._apply(self.pub).returncode, 0)
        self.assertIn("does not match", self._apply(self._keypair("other")[1]).stderr)

        # The old scheme: whoever holds the public key could make a signature from it.
        with open(self.pub, "rb") as f:
            pub = f.read()
        def forge(m):
            m["manifest.json"] += b" "
            m["signature.ed25519"] = hashlib.sha256(m["manifest.json"] + pub).digest() * 2
            m["signature.sha256"] = hashlib.sha256(m["manifest.json"] + pub).hexdigest().encode()
        self._repack(forge)
        self.assertIn("does not match", self._apply(self.pub).stderr)
        self._repack(lambda m: m.pop("signature.ed25519"))
        self.assertIn("no signature.ed25519", self._apply(self.pub).stderr)
        self.assertNotEqual(subprocess.run(sign[:-1], capture_output=True).returncode, 0)

    def test_changed_blocks_and_outside_paths_are_refused(self):
        from cryptography.hazmat.primitives.serialization import load_pem_private_key
        with open(os.path.join(self.new_dir, "file1.txt"), "w") as f:
            f.write("Test content")
        sign = [sys.executable, self.rechunk_bin, self.old_dir, self.new_dir, self.delta_tar, "--key", self.priv]
        subprocess.run(sign, check=True)
        self._repack(lambda m: m.update({"data/data_0.zst": b"evil"}))
        self.assertIn("does not match its hash", self._apply(self.pub).stderr)

        with open(self.priv, "rb") as f:
            key = load_pem_private_key(f.read(), password=None)
        for path in ("../escaped", os.path.join(self.tmpdir.name, "escaped")):
            def escape(m, path=path):
                m["manifest.json"] = json.dumps({"files": {path: {"size": 0, "blocks": []}}}).encode()
                m["signature.ed25519"] = key.sign(m["manifest.json"])
            self._repack(escape)
            self.assertIn("unsafe path", self._apply(self.pub).stderr)
        self.assertFalse(os.path.exists(os.path.join(self.tmpdir.name, "escaped")))

if __name__ == "__main__":
    unittest.main()

