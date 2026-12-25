#!/usr/bin/env python3
"""Task 2094: webtools/searxng quadlets float loopback host and crawl4ai healthz port."""
import atexit, os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
QD = ROOT / "usr/share/containers/systemd"
FILES_NEEDED = "mios-webtools-crawl4ai.container"


def _render_outputs():
    """The pod quadlets are build outputs (task 3655): render them to a scratch dir when absent."""
    if (QD / FILES_NEEDED).is_file():
        return QD
    gen = os.environ.get("MIOS_GEN") or shutil.which("mios-gen") or "/usr/bin/mios-gen"
    out = Path(tempfile.mkdtemp(prefix="mios-quadlets-"))
    atexit.register(shutil.rmtree, out, True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env["MIOS_POD_OUT"] = str(out)
    p = subprocess.run([gen, "pod-quadlets", "--root", str(ROOT)], env=env, text=True,
                       capture_output=True, timeout=60)
    if p.returncode != 0:
        raise AssertionError("mios-gen pod-quadlets failed:\n" + p.stderr)
    return out


QD = _render_outputs()
FILES = ["mios-webtools-crawl4ai.container", "mios-webtools-firecrawl-api.container",
         "mios-webtools-firecrawl-worker.container", "mios-searxng.container"]
LOOP = "${MIOS_NETWORK_LOOPBACK:-127.0.0.1}"
RAW = re.compile(r"127\.0\.0\.1")


def lines(name):
    return (QD / name).read_text().splitlines()


def raw_hits(text_lines):
    return [l for l in text_lines if not l.lstrip().startswith("#")
            and RAW.search(l.replace(LOOP, ""))]


class WebtoolsFloat(unittest.TestCase):
    def test_no_raw_loopback(self):
        for f in FILES:
            self.assertEqual(raw_hits(lines(f)), [], f)

    def test_loopback_floated_where_used(self):
        for f in FILES:
            self.assertIn(LOOP, "\n".join(lines(f)), f)

    def test_crawl4ai_healthz_uses_internal_port(self):
        t = "\n".join(lines("mios-webtools-crawl4ai.container"))
        self.assertIn("${MIOS_PORTS_CRAWL4AI_INTERNAL:-11235}/healthz", t)
        self.assertNotIn("localhost:11235/", t)

    def test_negative_detector(self):
        self.assertTrue(raw_hits(["Environment=HOST=127.0.0.1"]))
        self.assertTrue(raw_hits(["Environment=U=redis://127.0.0.1:6380"]))
        self.assertFalse(raw_hits(["Environment=HOST=" + LOOP]))
        self.assertFalse(raw_hits(["# 127.0.0.1 comment"]))


if __name__ == "__main__":
    unittest.main()
