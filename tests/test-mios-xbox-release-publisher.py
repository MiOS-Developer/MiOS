"""Pin the public Xbox release publisher, fail closed on missing or altered DER, and render its Root import only
when [windows.xbox.release_signing].trust_root is true."""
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

    def _setup(self, trust_root):
        fixtures = runpy.run_path(str(ROOT / "tests/test-mios-xbox-build.py"))
        _, doc = fixtures["Fixture"].get()
        if trust_root is not None:
            doc["spec"]["release_signing"]["trust_root"] = trust_root
        with TemporaryDirectory() as root:
            inputs = fixtures["fake_inputs"](root, doc)
            return answer.render_setup_script(doc, inputs, str(ROOT))

    def test_vendor_default_is_on(self):
        # operator decision 2026-12-12: MiOS-Xbox images trust the MiOS-Xbox release publisher
        fixtures = runpy.run_path(str(ROOT / "tests/test-mios-xbox-build.py"))
        _, doc = fixtures["Fixture"].get()
        self.assertIs(doc["spec"]["release_signing"]["trust_root"], True)

    def test_trust_root_false_renders_no_step_and_installers_stand_alone(self):
        script = self._setup(False)
        steps = re.findall(r"Invoke-MiOS(?:Guest)?Step '([^']+)'", script)
        self.assertEqual(steps[0], "environment_probe")
        self.assertNotIn("release_publisher_trust", steps)
        for absent in ("ReleasePublisherReady", "FromBase64String", "'Root', 'LocalMachine'", answer.RELEASE_CERT_THUMBPRINT):
            self.assertNotIn(absent, script)
        self.assertIn("Invoke-MiOSGuestStep 'virtio_win_guest_tools'", script)

    def test_trust_root_false_never_reads_the_certificate(self):
        fixtures = runpy.run_path(str(ROOT / "tests/test-mios-xbox-build.py"))
        _, doc = fixtures["Fixture"].get()
        doc["spec"]["release_signing"]["trust_root"] = False
        with TemporaryDirectory() as root:
            inputs = fixtures["fake_inputs"](root, doc)
            original = answer.release_publisher_trust
            answer.release_publisher_trust = lambda *_: self.fail("certificate read while trust_root is false")
            try:
                answer.render_setup_script(doc, inputs, str(ROOT))
            finally:
                answer.release_publisher_trust = original

    def test_trust_root_true_keeps_probe_first_and_trust_before_installers(self):
        script = self._setup(True)
        steps = re.findall(r"Invoke-MiOS(?:Guest)?Step '([^']+)'", script)
        self.assertEqual(steps[0], "environment_probe")
        self.assertEqual(steps[1], "release_publisher_trust")
        self.assertIn(answer.RELEASE_CERT_THUMBPRINT, script)
        self.assertIn("$publisher.HasPrivateKey", script)
        self.assertLess(script.index("if (-not $ReleasePublisherReady) { throw"),
                        script.index("Invoke-MiOSGuestStep 'virtio_win_guest_tools'"))

    def test_trust_root_must_be_a_bool(self):
        for bad in ("false", 0, None):
            with self.subTest(value=bad):
                fixtures = runpy.run_path(str(ROOT / "tests/test-mios-xbox-build.py"))
                _, doc = fixtures["Fixture"].get()
                doc["spec"]["release_signing"]["trust_root"] = bad
                with TemporaryDirectory() as root:
                    inputs = fixtures["fake_inputs"](root, doc)
                    with self.assertRaisesRegex(answer.PayloadError, "release_signing.trust_root"):
                        answer.render_setup_script(doc, inputs, str(ROOT))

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
