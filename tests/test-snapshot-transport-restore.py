#!/usr/bin/env python3
# AI-hint: Automated unit test suite for the offline restore of an encrypted snapshot (task_466, task_2699).
# AI-doc: usr/share/doc/mios/manual/storage.md
# AI-related: usr/libexec/mios/mios-snapshot-restore
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_RESTORE = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-snapshot-restore")


class TestSnapshotRestore(unittest.TestCase):
    """Validates offline recovery of an encrypted snapshot."""

    def setUp(self):
        self.test_dir = tempfile.mkdtemp(prefix="mios-test-zk-")
        self.addCleanup(shutil.rmtree, self.test_dir, ignore_errors=True)
        self.restore_dir = os.path.join(self.test_dir, "restored")

    def write(self, name, data):
        path = os.path.join(self.test_dir, name)
        with open(path, "wb") as f:
            f.write(data)
        return path

    def key(self, domain):
        return self.write(f"{domain}.key", os.urandom(64))

    def snapshot(self, domain, key_file):
        """An encrypted snapshot in the format the restore tool reads: HMAC-SHA256 counter stream, then a tag."""
        plaintext = f"MiOS storage domain snapshot for {domain}, longer than one 32-byte block".encode("utf-8")
        with open(key_file, "rb") as f:
            key = f.read()
        iv = os.urandom(16)
        stream = b"".join(hmac.new(key, iv + n.to_bytes(8, "big"), hashlib.sha256).digest()
                          for n in range(len(plaintext) // 32 + 1))
        ciphertext = bytes(a ^ b for a, b in zip(plaintext, stream))
        meta = {
            "snapshot_id": f"snap-{domain}",
            "domain": domain,
            "key_fingerprint": hashlib.sha256(key).hexdigest()[:16],
            "iv_b64": base64.b64encode(iv).decode("ascii"),
            "payload_sha256": hashlib.sha256(ciphertext).hexdigest(),
            "auth_tag": hmac.new(key, iv + ciphertext, hashlib.sha256).hexdigest(),
        }
        return (plaintext, self.write(f"{domain}.meta.json", json.dumps(meta).encode("utf-8")),
                self.write(f"{domain}.payload.enc", ciphertext))

    def restore(self, meta, payload, key_file):
        res = subprocess.run(
            [sys.executable, _RESTORE, "--meta", meta, "--payload", payload, "--key-file", key_file,
             "--target-dir", self.restore_dir, "--json"],
            capture_output=True, text=True)
        return res.returncode, json.loads(res.stdout)

    def test_tool_exists_and_executable(self):
        self.assertTrue(os.path.isfile(_RESTORE), f"Missing tool: {_RESTORE}")
        self.assertTrue(os.access(_RESTORE, os.X_OK), f"Not executable: {_RESTORE}")

    def test_restore_with_the_right_key(self):
        home_key = self.key("home")
        plaintext, meta, payload = self.snapshot("home", home_key)
        code, data = self.restore(meta, payload, home_key)
        self.assertEqual(code, 0, data)
        self.assertEqual(data.get("status"), "success")
        self.assertTrue(data.get("authenticated"))
        with open(data["restored_file"], "rb") as f:
            self.assertEqual(f.read(), plaintext)

    def test_negative_control_wrong_domain_key_fails(self):
        _, meta, payload = self.snapshot("home", self.key("home"))
        code, data = self.restore(meta, payload, self.key("pgvector"))
        self.assertNotEqual(code, 0, "Restoration must fail when wrong key is provided!")
        self.assertEqual(data.get("status"), "error")
        self.assertIn("Key fingerprint mismatch", data.get("error"))
        self.assertFalse(os.path.exists(self.restore_dir))

    def test_negative_control_tampered_payload_fails(self):
        sys_key = self.key("system_state")
        _, meta, payload = self.snapshot("system_state", sys_key)
        with open(payload, "r+b") as f:
            b = f.read(1)
            f.seek(0)
            f.write(bytes([b[0] ^ 0xFF]))
        code, data = self.restore(meta, payload, sys_key)
        self.assertNotEqual(code, 0, "Restoration must fail on tampered payload!")
        self.assertEqual(data.get("status"), "error")
        self.assertIn("Corrupted payload", data.get("error"))
        self.assertFalse(os.path.exists(self.restore_dir))


if __name__ == "__main__":
    unittest.main()
