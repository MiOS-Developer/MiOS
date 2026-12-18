#!/usr/bin/env python3
# AI-hint: Task 3453 check -- real source files carry the AI-hint header the template conformance gate requires, and a stripped header is still rejected.
# AI-related: usr/libexec/mios/check-template-conformance, usr/libexec/mios/mios-ai-tag, usr/share/mios/mios.toml [templates]
"""Positive: each recovered source file passes existing_hint; negative: the same text minus its header does not."""
import importlib.machinery
import importlib.util
import py_compile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = [
    "tools/ps5-inventory.sh",
    "usr/bin/mios-winapp",
    "usr/libexec/mios/mios-build-journal",
    "usr/libexec/mios/mios-dev-agents",
    "usr/libexec/mios/mios-k3s-agent-guard",
    "usr/libexec/mios/mios-workspace-peer",
    "usr/lib/mios/agent-pipe/test_mios_conductor.py",
    "usr/lib/mios/agent-pipe/test_mios_agent_selector.py",
    "usr/lib/mios/agent-pipe/test_mios_agent_relay_dir.py",
    "usr/share/mios/ventoy/autorun/mios-stage-icons.ps1",
]


def _tagger():
    path = str(ROOT / "usr/libexec/mios/mios-ai-tag")
    loader = importlib.machinery.SourceFileLoader("mios_ai_tag", path)
    spec = importlib.util.spec_from_loader("mios_ai_tag", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class RecoveredSourceHeaders(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tagger = _tagger()

    def test_headers_present(self):
        for rel in FILES:
            head = (ROOT / rel).read_text(encoding="utf-8", errors="replace")[:8192]
            self.assertTrue(self.tagger.existing_hint(head), f"{rel}: missing AI-hint header")

    def test_negative_stripped_header_rejected(self):
        for rel in FILES:
            text = (ROOT / rel).read_text(encoding="utf-8", errors="replace")[:8192]
            stripped = "\n".join(l for l in text.splitlines() if "AI-hint" not in l and "AI-related" not in l)
            self.assertFalse(self.tagger.existing_hint(stripped), f"{rel}: stripped text still passes")

    def test_shebang_and_bom_preserved(self):
        ps1 = (ROOT / FILES[-1]).read_bytes()
        self.assertTrue(ps1.startswith(b"# AI-hint") or ps1.startswith(b"\xef\xbb\xbf# AI-hint"))
        self.assertNotIn(b"\r\n# AI-hint", ps1)  # header is first, not duplicated mid-file
        for rel in FILES[:6]:
            first = (ROOT / rel).read_bytes().split(b"\n", 1)[0]
            self.assertTrue(first.startswith(b"#!"), rel)

    def test_python_files_still_compile(self):
        with tempfile.TemporaryDirectory() as d:
            for rel in FILES:
                if rel.endswith(".py") or rel in ("usr/bin/mios-winapp", "usr/libexec/mios/mios-build-journal",
                                                  "usr/libexec/mios/mios-k3s-agent-guard",
                                                  "usr/libexec/mios/mios-workspace-peer"):
                    py_compile.compile(str(ROOT / rel), cfile=str(Path(d) / "x.pyc"), doraise=True)


if __name__ == "__main__":
    unittest.main()
