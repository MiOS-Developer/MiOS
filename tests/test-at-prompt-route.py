#!/usr/bin/env python3
# AI-hint: Checks /usr/bin/@ routing: "@ <prompt>" reaches MiOS AI's chat path (never a mios verb), "@<agent> <prompt>" reaches that third-party agent CLI, with the agent list read from mios.toml [agent_cli].tools.
# AI-related: usr/bin/@, etc/profile.d/50-mios.sh, usr/share/mios/mios.toml

import importlib.machinery
import importlib.util
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
AT = ROOT / "usr" / "bin" / "@"
sys.path.insert(0, str(ROOT / "usr" / "lib" / "mios"))


def _load_at():
    loader = importlib.machinery.SourceFileLoader("mios_at", str(AT))
    spec = importlib.util.spec_from_loader("mios_at", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _ssot_tools():
    import tomllib
    with open(ROOT / "usr" / "share" / "mios" / "mios.toml", "rb") as fh:
        return tomllib.load(fh)["agent_cli"]["tools"]


class AtRouteTests(unittest.TestCase):
    def setUp(self):
        self.at = _load_at()
        tools = _ssot_tools()
        self.third = sorted(r["name"] for r in tools if not r.get("system_owned"))
        self.own = sorted(r["name"] for r in tools if r.get("system_owned"))
        self.assertTrue(self.third, "SSOT lists no third-party agent CLI")

    def test_every_third_party_agent_routes_to_its_cli(self):
        agents = set(self.third)
        for name in self.third:
            cmd = self.at.route(f"{name} explain this file", agents)
            self.assertEqual(cmd[1:], ["agent", name, "explain this file"], name)
            # Typed with a capital letter, the name still routes.
            self.assertEqual(self.at.route(f"{name.upper()} hi", agents)[2], name)

    def test_agent_name_alone_opens_that_cli(self):
        name = self.third[0]
        self.assertEqual(self.at.route(name, set(self.third))[1:], ["agent", name])

    def test_plain_prompt_goes_to_mios_ai_not_a_verb(self):
        agents = set(self.third)
        # A one-word prompt that is also a mios verb must still be a question.
        for prompt in ("status", "update", "why is the fan loud"):
            self.assertEqual(self.at.route(prompt, agents)[1:], ["--no-tools", prompt])

    def test_own_agents_and_unknown_words_are_prompt_text(self):
        agents = set(self.third)
        for word in self.own + ["notanagent"]:
            cmd = self.at.route(f"{word} hello", agents)
            self.assertEqual(cmd[1:], ["--no-tools", f"{word} hello"], word)

    def test_reads_the_layered_ssot(self):
        self.assertEqual(self.at.third_party_agents(), set(self.third))

    def test_exec_end_to_end_with_stub_mios(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub = pathlib.Path(tmp) / "mios"
            stub.write_text("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done\n")
            stub.chmod(0o755)
            env = dict(os.environ, MIOS_AT_MIOS_BIN=str(stub))
            name = self.third[0]
            out = subprocess.run([sys.executable, str(AT), f"{name} do it"], env=env,
                                 capture_output=True, text=True, check=True).stdout
            self.assertEqual(out.splitlines(), ["agent", name, "do it"])
            out = subprocess.run([sys.executable, str(AT)], input="status\n", env=env,
                                 capture_output=True, text=True, check=True).stdout
            self.assertEqual(out.splitlines(), ["--no-tools", "status"])


if __name__ == "__main__":
    unittest.main()
