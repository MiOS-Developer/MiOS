#!/usr/bin/env python3
# AI-hint: task_2496 -- a retired-port reference fails the drift check naming the port and its [ports] replacement, sourced from the SSOT.
# AI-related: usr/share/mios/mios.toml [docs].retired_port_successors, tools/drift-checks.py check_doc_port_scheme
import contextlib, importlib.util, io, os, re, shutil, sys, tempfile, tomllib, unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("drift_checks", ROOT / "tools" / "drift-checks.py")
MOD = importlib.util.module_from_spec(spec)
spec.loader.exec_module(MOD)
SSOT = ROOT / "usr/share/mios/mios.toml"


def run(root):
    out = io.StringIO()
    with mock.patch.dict(os.environ, MIOS_DRIFT_ROOT=str(root)):
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = MOD.check_doc_port_scheme()
    return code, out.getvalue()


class RetiredPortSuccessors(unittest.TestCase):
    def scratch(self, toml_edit=None, doc="Use the SSOT keys.\n"):
        tmp = tempfile.TemporaryDirectory(prefix="mios-2496-")
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        text = SSOT.read_text(encoding="utf-8")
        if toml_edit:
            text = toml_edit(text)
        (root / "usr/share/mios").mkdir(parents=True)
        (root / "usr/share/mios/mios.toml").write_text(text, encoding="utf-8")
        data = tomllib.loads(text)
        for rel in data["docs"]["port_clean"]:
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_text("clean\n", encoding="utf-8")
        (root / "README.md").write_text(doc, encoding="utf-8")
        return root

    def test_ssot_maps_every_retired_port_to_a_live_key(self):
        d = tomllib.loads(SSOT.read_text(encoding="utf-8"))
        succ = d["docs"]["retired_port_successors"]
        for p in d["docs"]["retired_ports"]:
            self.assertIn(d["docs"]["retired_port_successors"].get(str(p)), d["ports"], p)
        self.assertEqual(set(succ), {str(p) for p in d["docs"]["retired_ports"]})

    def test_reference_names_port_and_replacement(self):
        code, out = run(self.scratch(doc="The agent gateway listens on :8640.\n"))
        self.assertEqual(code, 1)
        self.assertRegex(out, r"README\.md:1 \(8640 is retired; use \[ports\]\.agent_pipe\)")

    def test_code_reference_names_replacement(self):
        root = self.scratch()
        f = root / "usr/libexec/mios/x.sh"
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text("#!/bin/sh\ncurl localhost:8899\n", encoding="utf-8")
        code, out = run(root)
        self.assertEqual(code, 1)
        self.assertIn("use [ports].searxng", out)

    def test_negative_clean_tree_passes_or_fails_only_on_the_tree(self):
        code, out = run(self.scratch())
        self.assertNotIn("is retired; use", out)

    def test_negative_missing_or_dead_successor_fails(self):
        drop = lambda t: re.sub(r"8640 = \"agent_pipe\", ", "", t, count=1)
        code, out = run(self.scratch(drop))
        self.assertEqual(code, 1)
        self.assertIn("no live [ports] key for retired port 8640", out)
        dead = lambda t: t.replace('8888 = "searxng"', '8888 = "no_such_key"', 1)
        code, out = run(self.scratch(dead))
        self.assertIn("no live [ports] key for retired port 8888", out)


if __name__ == "__main__":
    unittest.main()
