#!/usr/bin/env python3
# AI-hint: Sibling unit tests for tools/render-mios-workspace-agent.py: per-CLI agent schemas (Vibe keys, Codex fields, Claude role frontmatter), subagents.json projection, single-source routing injection and the OpenCode workspace commands.
# AI-related: tools/render-mios-workspace-agent.py, .agents/agents/, usr/share/mios/ai/mios-workspace-agent.md, usr/share/mios/ai/system.md, tests/test-workspace-supervision.py
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
_SPEC = importlib.util.spec_from_file_location(
    "render_mios_workspace_agent", Path(__file__).resolve().parent / "render-mios-workspace-agent.py")
render = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(render)
ROLE_NAMES = sorted(p.stem for p in (ROOT / ".agents/agents").glob("*.md"))
ROLE_SAMPLE = (
    "---\nname: probe\naliases:\n  - probe-alias\nrole: Probe Role\n"
    "description: Probe description.\nmodel: inherit\ntools:\n  - view_file\n  - write_to_file\n"
    "---\n\n# probe\n\n" + render.ROUTING_POINTER + "\n\nBody.\n"
)
ROUTING = "## MiOS workspace routing\n\nSingle routing source.\n"


def _frontmatter(text):
    """Top-level keys of a generated Markdown agent's frontmatter."""
    assert text.startswith("---\n"), text[:40]
    head = text[4:].split("\n---\n", 1)[0]
    return {line.split(":", 1)[0]: line.split(":", 1)[1].strip()
            for line in head.splitlines() if line and not line.startswith(" ")}


class TestRenderProjections(unittest.TestCase):
    def test_render_outputs_expected_targets(self):
        out = render.render("Body text.\n")
        self.assertEqual(len(out), 9)
        for content in out.values():
            self.assertIn(render.MARK, content)
        self.assertTrue(any("Body text." in c for c in out.values()))

    def test_routing_has_one_source_and_is_injected(self):
        system = (ROOT / render.SYSTEM).read_text(encoding="utf-8")
        section = render.routing_section(system)
        self.assertTrue(section.startswith("## MiOS workspace routing\n"))
        self.assertNotIn("\n## ", section[3:])
        for source in [ROOT / render.ROLE] + [ROOT / ".agents/agents" / f"{n}.md" for n in ROLE_NAMES]:
            self.assertNotIn("## MiOS workspace routing", source.read_text(encoding="utf-8"), source)
        out = render.render("A\n" + render.ROUTING_POINTER + "\nB\n", ROUTING)
        for text in out.values():
            self.assertNotIn(render.ROUTING_POINTER, text)
        self.assertIn("Single routing source.", out[".claude/agents/mios-workspace.md"])
        roles = render.render_roles({"probe": ROLE_SAMPLE}, ROUTING)
        self.assertIn("Single routing source.", roles[".claude/agents/probe.md"])
        self.assertIn("Single routing source.", json.loads(roles[render.SUBAGENTS])["subagents"][0]["system_prompt"])

    def test_vibe_agent_uses_only_allowed_keys(self):
        parsed = tomllib.loads(render.render("Body.\n")[".vibe/agents/mios-workspace.toml"])
        self.assertLessEqual(set(parsed), render.VIBE_KEYS)
        self.assertNotIn("name", parsed)
        self.assertTrue(parsed["description"])

    def test_codex_agent_has_required_fields(self):
        parsed = tomllib.loads(render.render("Body.\n")[".codex/agents/mios-workspace.toml"])
        for key in render.CODEX_REQUIRED:
            self.assertTrue(parsed.get(key), key)

    def test_claude_role_projection_schema(self):
        out = render.render_roles({"probe": ROLE_SAMPLE})
        text = out[".claude/agents/probe.md"]
        fields = _frontmatter(text)
        self.assertEqual(set(fields), {"name", "description", "model"})
        self.assertEqual(fields["name"], '"probe"')
        self.assertEqual(fields["description"], '"Probe description."')
        self.assertEqual(fields["model"], '"inherit"')
        self.assertNotIn("tools", fields)
        self.assertNotIn("aliases", fields)
        self.assertIn("# probe", text)
        rendered = render.render_roles(
            {n: (ROOT / ".agents/agents" / f"{n}.md").read_text(encoding="utf-8") for n in ROLE_NAMES}, "")
        for name in ROLE_NAMES:
            tracked = rendered[f".claude/agents/{name}.md"]
            fields = _frontmatter(tracked)
            self.assertEqual(fields["name"], json.dumps(name))
            self.assertTrue(fields["description"].strip('"'))
            self.assertNotIn("tools", fields)
            self.assertNotIn(":", json.loads(fields["name"]))

    def test_subagents_json_is_projected_from_roles(self):
        data = json.loads(render.render_roles({"probe": ROLE_SAMPLE})[render.SUBAGENTS])
        entry = data["subagents"][0]
        self.assertEqual(entry["name"], "probe")
        self.assertEqual(entry["aliases"], ["probe-alias"])
        self.assertEqual(entry["role"], "Probe Role")
        self.assertEqual(entry["tools"], ["view_file", "write_to_file"])
        self.assertTrue(entry["enable_write_tools"])
        self.assertFalse(entry["enable_subagent_tools"])
        self.assertIn("Body.", entry["system_prompt"])
        tracked = json.loads((ROOT / render.SUBAGENTS).read_text(encoding="utf-8"))
        self.assertEqual([s["name"] for s in tracked["subagents"]], ROLE_NAMES)
        for sa in tracked["subagents"]:
            fields, body = render.parse_role((ROOT / ".agents/agents" / f"{sa['name']}.md").read_text(encoding="utf-8"))
            self.assertEqual(sa["tools"], fields["tools"])
            self.assertEqual(sa["description"], fields["description"])

    def test_role_frontmatter_fails_closed(self):
        with self.assertRaises(ValueError):
            render.parse_role("no frontmatter\n")
        with self.assertRaises(ValueError):
            render.parse_role(ROLE_SAMPLE.replace("model: inherit", "permissionMode: bypass"))
        with self.assertRaises(ValueError):
            render.render_roles({"other": ROLE_SAMPLE})

    def test_devcontainer_projects_canonical_workflows_to_opencode(self):
        setup = ROOT / ".devcontainer/setup-devcontainer.sh"
        sources = sorted((ROOT / ".agents/workflows").glob("*.md"))
        self.assertTrue(sources)
        with tempfile.TemporaryDirectory(prefix="mios-opencode-output-") as directory:
            root = Path(directory)
            (root / ".devcontainer").mkdir()
            shutil.copy2(setup, root / ".devcontainer/setup-devcontainer.sh")
            source_bytes = {}
            for source in sources:
                relative = source.relative_to(ROOT)
                target = root / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                content = source.read_bytes()
                source_bytes[relative] = content
                target.write_bytes(content)
            result = subprocess.run(
                ["bash", str(root / ".devcontainer/setup-devcontainer.sh"), "--render-shims"],
                text=True, capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for relative, content in source_bytes.items():
                self.assertEqual((root / relative).read_bytes(), content)
                self.assertEqual((root / ".claude/commands" / relative.name).read_bytes(), content)
                self.assertEqual((root / ".opencode/commands" / relative.name).read_bytes(), content)

    def test_opencode_workspace_dispatch_stays_in_current_visible_session(self):
        outputs = render.render("Canonical workspace role.\n")
        agent = outputs[".opencode/agents/mios-workspace.md"].split("---")[1]
        command = outputs[".opencode/commands/agent.md"].split("---")[1]
        self.assertIn('mode: "primary"', agent)
        self.assertNotIn('mode: "subagent"', agent)
        self.assertIn('agent: "mios-workspace"', command)
        self.assertIn("subagent: false", command)
        self.assertIn("subtask: false", command)
        self.assertIn("$ARGUMENTS", outputs[".opencode/commands/agent.md"])

    def test_opencode_status_stays_in_current_session_and_is_read_only(self):
        command = render.render("Canonical role.\n")[".opencode/commands/agents.md"]
        self.assertIn("subagent: false", command)
        self.assertIn("subtask: false", command)
        self.assertIn("mios_agent_observe", command)
        self.assertIn("Do not start, stop, or refill", command)
        self.assertNotIn("restore", command)



if __name__ == "__main__":
    unittest.main(verbosity=2)
