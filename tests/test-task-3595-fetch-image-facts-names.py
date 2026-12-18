#!/usr/bin/env python3
"""Task 3595: fetch-image-facts names the failed ref + HTTP status, no traceback."""
import os, stat, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "tools" / "fetch-image-facts.sh"

STUB = r'''#!/usr/bin/env bash
case "$1" in
  list-tags) %s ;;
  inspect) %s ;;
esac
'''


def run(list_body, inspect_body):
    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        (d / "bin").mkdir()
        stub = d / "bin" / "skopeo"
        stub.write_text(STUB % (list_body, inspect_body))
        stub.chmod(stub.stat().st_mode | stat.S_IEXEC)
        getter = d / "get"
        getter.write_text("#!/usr/bin/env bash\necho registry.invalid/os/machine\n")
        getter.chmod(0o755)
        env = dict(os.environ, PATH=f"{d/'bin'}:{os.environ['PATH']}", MIOS_TOML_GET=str(getter))
        r = subprocess.run(["bash", str(SCRIPT), str(d)], env=env, capture_output=True, text=True)
        out = d / ".artifacts" / "image-facts.json"
        return r, out.exists()


class FetchImageFacts(unittest.TestCase):
    def test_list_tags_http_failure_names_ref_and_status(self):
        r, wrote = run('echo "received unexpected HTTP status: 502 Bad Gateway" >&2; exit 1', "exit 1")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("registry.invalid/os/machine", r.stderr)
        self.assertIn("502", r.stderr)
        self.assertNotIn("Traceback", r.stderr)
        self.assertFalse(wrote)

    def test_non_json_body_is_not_a_traceback(self):
        r, _ = run('echo "<html>CDN error</html>"', "exit 1")
        self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("Traceback", r.stderr)
        self.assertNotIn("JSONDecodeError", r.stderr)
        self.assertIn("registry.invalid/os/machine", r.stderr)

    def test_inspect_failure_names_tag_ref(self):
        r, _ = run('echo \'{"Tags":["5.1"]}\'', 'echo "HTTP status: 503" >&2; exit 2')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("registry.invalid/os/machine:5.1", r.stderr)
        self.assertIn("503", r.stderr)
        self.assertNotIn("Traceback", r.stderr)

    def test_success_still_writes_facts(self):
        r, wrote = run('echo \'{"Tags":["5.1","latest"]}\'',
                       'echo \'{"config":{"Labels":{"com.coreos.stream":"stable"}}}\'')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(wrote)


if __name__ == "__main__":
    unittest.main()
