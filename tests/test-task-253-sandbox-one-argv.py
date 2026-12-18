#!/usr/bin/env python3
"""task_253: the confined bwrap flag set is defined once (the wrapper)."""
import re, subprocess, sys, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / "usr/libexec/mios/mios-sandbox-exec"
POLICY = ROOT / "usr/lib/mios/agent-pipe/mios_pipe/access/sandbox.py"
DOCS = [ROOT / "usr/share/doc/mios/manual/ch62-sandbox-seccomp.md",
        ROOT / "usr/share/doc/mios/concepts/aios-engineering-blueprint.md"]
BWRAP_FLAGS = ["--unshare-all", "--cap-drop", "--ro-bind", "--share-net",
               "--die-with-parent", "--new-session", "--seccomp", "--unshare-net"]


def argv(*extra):
    r = subprocess.run(["bash", str(WRAPPER), "--print-argv", *extra],
                       capture_output=True, text=True, timeout=30)
    return r.returncode, r.stdout.split("\n")[:-1], r.stderr


def flags_in(text):
    return {f for f in BWRAP_FLAGS if f in text}


class OneArgv(unittest.TestCase):
    def test_policy_module_has_no_flag_list(self):
        src = POLICY.read_text()
        self.assertNotIn("build_bwrap_argv", src)
        self.assertEqual(flags_in(src), set(), "policy module restates bwrap flags")

    def test_no_other_python_builder(self):
        for p in (ROOT / "usr/lib/mios/agent-pipe").rglob("*.py"):
            if p.name.startswith("test_"):
                continue
            self.assertNotIn("build_bwrap_argv", p.read_text(), str(p))

    def test_wrapper_dry_run(self):
        rc, a, err = argv("--workspace", "/ws")
        self.assertEqual(rc, 0, err)
        for f in ("--unshare-all", "--cap-drop", "ALL", "--die-with-parent",
                  "--new-session", "--seccomp", "9"):
            self.assertIn(f, a)
        self.assertNotIn("--share-net", a)
        _, n, _ = argv("--net", "--workspace", "/ws")
        self.assertIn("--share-net", n)
        _, o, _ = argv("--level", "observe", "--workspace", "/ws")
        self.assertNotIn("--seccomp", o)

    def test_docs_match_wrapper(self):
        _, a, _ = argv("--net", "--workspace", "/ws")
        real = flags_in("\n".join(a))
        for d in DOCS:
            text = d.read_text()
            self.assertNotIn("build_bwrap_argv", text, d.name)
        doc = DOCS[0].read_text()
        sect = doc[doc.index("62_two_argv_builders"):]
        sect = sect[:sect.index("```", sect.index("```") + 3)]
        self.assertEqual(flags_in(sect) - {"--unshare-net"}, real - {"--unshare-net"})
        self.assertNotIn("--unshare-net", real)  # wrapper never names it

    def test_negative_second_list_detected(self):
        fake = 'out = [bwrap, "--unshare-all", "--cap-drop"]'
        self.assertTrue(flags_in(fake))
        self.assertFalse(flags_in("def resolve_profile(): pass"))


if __name__ == "__main__":
    unittest.main()
