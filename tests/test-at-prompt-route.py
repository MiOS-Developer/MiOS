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

    def test_a_name_against_the_at_routes_to_its_cli(self):
        agents = set(self.third)
        for name in self.third:
            cmd = self.at.route("explain this file", agents, name)
            self.assertEqual(cmd[1:], ["agent", name, "explain this file"], name)
            # Typed with a capital letter, the name still routes.
            self.assertEqual(self.at.route("hi", agents, name.upper())[2], name)

    def test_agent_name_alone_opens_that_cli(self):
        name = self.third[0]
        self.assertEqual(self.at.route("", set(self.third), name)[1:], ["agent", name])

    def test_at_space_never_routes_to_an_agent(self):
        # "@ Claude Shannon ..." is a question, whatever its first word is.
        agents = set(self.third)
        for name in self.third:
            prompt = f"{name.capitalize()} Shannon invented what?"
            self.assertEqual(self.at.route(prompt, agents)[1:], ["--no-tools", prompt], name)

    def test_plain_prompt_goes_to_mios_ai_not_a_verb(self):
        agents = set(self.third)
        # A one-word prompt that is also a mios verb must still be a question.
        for prompt in ("status", "update", "why is the fan loud"):
            self.assertEqual(self.at.route(prompt, agents)[1:], ["--no-tools", prompt])

    def test_own_agents_and_unknown_words_against_the_at_are_prompt_text(self):
        agents = set(self.third)
        for word in self.own + ["hello"]:
            cmd = self.at.route("there", agents, word)
            self.assertEqual(cmd[1:], ["--no-tools", f"{word} there"], word)

    def test_reads_the_layered_ssot(self):
        self.assertEqual(self.at.third_party_agents(), set(self.third))

    def test_exec_end_to_end_with_stub_mios(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub = pathlib.Path(tmp) / "mios"
            stub.write_text("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done\n")
            stub.chmod(0o755)
            env = dict(os.environ, MIOS_AT_MIOS_BIN=str(stub))
            name = self.third[0]
            def run(*args, stdin=None):
                return subprocess.run([sys.executable, str(AT), *args], input=stdin, env=env,
                                      capture_output=True, text=True, check=True).stdout.splitlines()
            self.assertEqual(run(f"--agent={name}", "do it"), ["agent", name, "do it"])
            self.assertEqual(run(f"{name} do it"), ["--no-tools", f"{name} do it"])
            self.assertEqual(run(stdin="status\n"), ["--no-tools", "status"])

    def test_the_shell_keeps_the_space_after_at_meaningful(self):
        name = self.third[0]
        profile = ROOT / "etc" / "profile.d" / "50-mios.sh"
        script = (f'lines=("$@"); set --; source {profile} >/dev/null 2>&1; '
                  'for line in "${lines[@]}"; do READLINE_LINE="$line"; __mios_at_dispatch; '
                  'eval "set -- $READLINE_LINE"; shift; printf "%s|" "$@"; echo; done')
        out = subprocess.run(["bash", "-ic", script, "x", f"@{name} fix this",
                              f"@ {name} fix this", "@ status"],
                             capture_output=True, text=True, env=dict(os.environ, HOME=tempfile.gettempdir())).stdout
        self.assertEqual(out.strip().splitlines()[-3:],
                         [f"--agent={name}|fix this|", f"{name} fix this|", "status|"], out)


if __name__ == "__main__":
    unittest.main()
