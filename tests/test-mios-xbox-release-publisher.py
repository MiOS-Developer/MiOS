"""Pin the public Xbox release publisher and fail closed on missing or altered DER."""
import base64
import hashlib
from pathlib import Path
import re
import runpy
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/libexec/mios/win/xbox"))
import answer


class ReleasePublisherTests(unittest.TestCase):
    def test_exact_public_certificate_in_the_common_setup_step(self):
        block = "\n".join(answer.release_publisher_trust(str(ROOT)))
        encoded = re.search(r"FromBase64String\('([^']+)'\)", block).group(1)
        cert = (ROOT / answer.RELEASE_CERT).read_bytes()
        self.assertEqual(base64.b64decode(encoded, validate=True), cert)
        self.assertEqual(hashlib.sha256(cert).hexdigest(), answer.RELEASE_CERT_SHA256)
        self.assertIn(answer.RELEASE_CERT_THUMBPRINT, block)
        self.assertIn("'Root', 'LocalMachine'", block)
        self.assertIn("1.3.6.1.5.5.7.3.3", block)
        self.assertIn("if (-not $ReleasePublisherReady) { throw", block)

    def test_real_setup_keeps_probe_first_and_trust_before_installers(self):
        fixtures = runpy.run_path(str(ROOT / "tests/test-mios-xbox-build.py"))
        _, doc = fixtures["Fixture"].get()
        with TemporaryDirectory() as root:
            inputs = fixtures["fake_inputs"](root, doc)
            script = answer.render_setup_script(doc, inputs, str(ROOT))
        steps = re.findall(r"Invoke-MiOS(?:Guest)?Step '([^']+)'", script)
        self.assertEqual(steps[0], "environment_probe")
        self.assertEqual(steps[1], "release_publisher_trust")
        self.assertLess(script.index("if (-not $ReleasePublisherReady) { throw"),
                        script.index("Invoke-MiOSGuestStep 'virtio_win_guest_tools'"))

    def test_missing_certificate_fails(self):
        with TemporaryDirectory() as root, self.assertRaisesRegex(answer.PayloadError, "certificate missing"):
            answer.release_publisher_trust(root)

    def test_altered_certificate_fails(self):
        with TemporaryDirectory() as root:
            dst = Path(root) / answer.RELEASE_CERT
            dst.parent.mkdir(parents=True)
            dst.write_bytes((ROOT / answer.RELEASE_CERT).read_bytes() + b"\x00")
            with self.assertRaisesRegex(answer.PayloadError, "digest mismatch"):
                answer.release_publisher_trust(root)


if __name__ == "__main__":
    unittest.main()
