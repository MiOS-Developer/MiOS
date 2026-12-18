#!/usr/bin/env python3
"""Task 1738: every libexec tool in [cli_contract].tools answers --help and
--version through the shared mios_cli scaffold (exit 0, non-empty output).

Tools are only executed after a static check that they call the scaffold, so
running this against a tree without the change never launches a real tool.
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
LIBEXEC = ROOT / "usr/libexec/mios"
CFG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")).get("cli_contract", {})
TOOLS = CFG.get("tools", [])


def run(tool, flag, scratch):
    env = {"PATH": "/usr/bin:/bin", "HOME": scratch, "MIOS_VERSION_FILE": str(ROOT / "VERSION"),
           "PYTHONDONTWRITEBYTECODE": "1"}
    return subprocess.run([sys.executable, str(LIBEXEC / tool), flag], env=env, cwd=scratch,
                          capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL)


class CliContract(unittest.TestCase):
    def test_scaffold_and_list_present(self):
        self.assertTrue((ROOT / CFG.get("scaffold", "missing")).is_file())
        self.assertGreaterEqual(len(TOOLS), 27)

    def test_every_tool_adopts_scaffold(self):
        for t in TOOLS:
            src = (LIBEXEC / t).read_text(encoding="utf-8")
            self.assertIn("mios_cli.standard_flags(", src, t)

    def test_help_and_version_contract(self):
        ver = (ROOT / "VERSION").read_text().strip()
        with tempfile.TemporaryDirectory() as scratch:
            for t in TOOLS:
                src = (LIBEXEC / t).read_text(encoding="utf-8")
                if "mios_cli.standard_flags(" not in src:
                    self.fail("%s does not use the scaffold; not executed" % t)
                h = run(t, "--help", scratch)
                self.assertEqual(h.returncode, 0, "%s --help: %s" % (t, h.stderr[-300:]))
                self.assertTrue(h.stdout.strip(), t + " --help printed nothing")
                v = run(t, "--version", scratch)
                self.assertEqual(v.returncode, 0, "%s --version: %s" % (t, v.stderr[-300:]))
                self.assertIn(ver, v.stdout, t)

    def test_negative_non_flags_fall_through(self):
        sys.path.insert(0, str(LIBEXEC))
        try:
            import mios_cli
        finally:
            sys.path.pop(0)
        # after "--" the flag is data, not a request; library import never exits
        mios_cli.standard_flags(argv=["--", "--help"])
        mios_cli.standard_flags(argv=["--helpful", "--versions"])
        with self.assertRaises(SystemExit):
            # module-level call from a __main__ frame is the only trigger
            exec(compile("import mios_cli\nmios_cli.standard_flags(argv=['--version'])", "x", "exec"),
                 {"__name__": "__main__", "__file__": "x"})


if __name__ == "__main__":
    unittest.main()
