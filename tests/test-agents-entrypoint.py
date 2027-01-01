#!/usr/bin/env python3
# AI-hint: Asserts both halves of the agents/IDE split run what they claim: the mios-agents war-room image's final ENTRYPOINT is the foreground tmux server with an empty CMD and mios-agents.service passes nothing after the image (no code-server flag, no port), while the IDE image starts code-server under the base image's subreaper and the generated mios-ide user Quadlet hands it only code-server flags and the workspace -- so podman never execs a flag (exit 127) in either.
# AI-related: usr/share/mios/agents/Containerfile, usr/lib/systemd/system/mios-agents.service, usr/share/mios/ide/Containerfile, usr/share/mios/mios.toml
# AI-doc: usr/share/doc/mios/manual/tests.md
import json
import re
import shlex
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AGENTS_CF = ROOT / "usr/share/mios/agents/Containerfile"
AGENTS_UNIT = ROOT / "usr/lib/systemd/system/mios-agents.service"
AGENTS_IMAGE = "localhost/mios-agents:latest"
IDE_CF = ROOT / "usr/share/mios/ide/Containerfile"
IDE_QUADLET = ROOT / "usr/share/containers/systemd/users/mios-ide.container"


def final_stage(text: str) -> list[str]:
    lines = [l for l in text.splitlines() if l.strip() and not l.lstrip().startswith("#")]
    last_from = max(i for i, l in enumerate(lines) if l.upper().startswith("FROM "))
    return lines[last_from:]


def instruction(lines: list[str], name: str):
    found = [l.split(None, 1)[1] if len(l.split(None, 1)) > 1 else "" for l in lines
             if l.split(None, 1)[0].upper() == name]
    return found[-1] if found else None


def exec_start(text: str) -> list[str]:
    joined = re.sub(r"\\\n", " ", text)
    m = re.search(r"^ExecStart=(.*)$", joined, re.M)
    return shlex.split(m.group(1))


class AgentsWarRoom(unittest.TestCase):
    def test_final_stage_entrypoint_is_the_war_room_tmux_server(self):
        stage = final_stage(AGENTS_CF.read_text(encoding="utf-8"))
        ep = instruction(stage, "ENTRYPOINT")
        self.assertIsNotNone(ep, "final stage has no ENTRYPOINT: podman would exec the base CMD")
        self.assertEqual(json.loads(ep), ["/usr/bin/tmux", "-D"])
        self.assertEqual(json.loads(instruction(stage, "CMD") or "null"), [],
                         "the base image's CMD must be cleared")

    def test_the_war_room_carries_no_editor(self):
        text = AGENTS_CF.read_text(encoding="utf-8")
        body = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
        self.assertNotRegex(body, r"code-server|mios-vscode-custom-css",
                            "code-server belongs to the IDE image (usr/share/mios/ide/Containerfile)")

    def test_unit_passes_nothing_after_the_image_and_reaps(self):
        argv = exec_start(AGENTS_UNIT.read_text(encoding="utf-8"))
        self.assertEqual(argv[-1], AGENTS_IMAGE, f"arguments after the image: {argv[argv.index(AGENTS_IMAGE) + 1:]}")
        self.assertIn("--init", argv, "nothing reaps what `podman exec` leaves without --init")
        unit = AGENTS_UNIT.read_text(encoding="utf-8")
        self.assertNotIn("--bind-addr", unit)
        self.assertNotIn("mios-credential apply", unit, "the code_server login is the IDE's")


class IdeEditor(unittest.TestCase):
    def test_final_stage_runs_code_server_under_tini(self):
        stage = final_stage(IDE_CF.read_text(encoding="utf-8"))
        self.assertEqual(json.loads(instruction(stage, "ENTRYPOINT")),
                         ["/usr/bin/tini-static", "-s", "--", "/usr/bin/code-server"])
        self.assertEqual(json.loads(instruction(stage, "CMD") or "null"), [])

    def test_quadlet_passes_only_editor_arguments(self):
        text = IDE_QUADLET.read_text(encoding="utf-8")
        m = re.search(r"^Exec=(.*)$", text, re.M)
        self.assertIsNotNone(m, "the IDE Quadlet has no Exec=")
        args = shlex.split(m.group(1))
        self.assertTrue(args[0].startswith("--"), f"first argument {args[0]!r} would replace the entrypoint's role")
        self.assertIn("--socket", args)
        self.assertIn("--config", args)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
