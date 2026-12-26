#!/usr/bin/env python3
"""Project the MiOS agent sources into every supported native agent format.

Sources: usr/share/mios/ai/mios-workspace-agent.md, .agents/agents/<role>.md and the
routing section of usr/share/mios/ai/system.md (ROUTING_POINTER lines expand to it).
"""
import argparse
import json
import runpy
import tomllib
from pathlib import Path

AGENT = "mios-workspace"
DESC = "MiOS AI Workspace head or assigned worker with native MCP tools and verified task handoff."
ROLE = Path("usr/share/mios/ai/mios-workspace-agent.md")
MARK = "Generated from " + ROLE.as_posix() + "; do not edit."
ROLE_DIR = Path(".agents/agents")
SYSTEM = Path("usr/share/mios/ai/system.md")
ROUTING_HEADING = "## MiOS workspace routing"
ROUTING_POINTER = "Follow the MiOS workspace routing in `/usr/share/mios/ai/system.md`."
ROLE_MARK = "Generated from " + ROLE_DIR.as_posix() + "/{name}.md; do not edit."
SUBAGENTS = ".agents/subagents.json"
SUBAGENTS_MARK = "Generated from " + ROLE_DIR.as_posix() + "/*.md; do not edit."
# Native role projections per CLI: directory and file suffix. Codex is not yet
# projected per role (tracked-file budget); it keeps the mios-workspace agent.
ROLE_TARGETS = {"claude": (".claude/agents", ".md")}
# Keys each CLI accepts in an agent file (schema guards in the unit tests).
VIBE_KEYS = frozenset({
    "agent_type", "display_name", "description", "instructions", "system_prompt_id",
    "active_model", "enabled_tools", "disabled_tools", "enabled_skills",
    "disabled_skills", "skill_paths", "tools"})
CODEX_REQUIRED = ("name", "description", "developer_instructions")
WRITE_TOOLS = frozenset({"write_to_file", "replace_file_content"})
SUBAGENT_TOOLS = frozenset({
    "invoke_subagent", "manage_subagents", "mios_tmux_fleet_start", "mios_tmux_worker_launch"})
FRONTMATTER_KEYS = ("name", "aliases", "role", "description", "model", "tools")


def quote(value):
    return json.dumps(value, ensure_ascii=False)


def routing_section(system_text):
    """The `## MiOS workspace routing` section of system.md, heading included."""
    start = system_text.find("\n" + ROUTING_HEADING + "\n")
    if start < 0:
        raise ValueError(f"{SYSTEM.as_posix()} has no '{ROUTING_HEADING}' section")
    rest = system_text[start + 1:]
    end = rest.find("\n## ", len(ROUTING_HEADING))
    return (rest if end < 0 else rest[:end]).rstrip() + "\n"


def expand(body, routing):
    """Replace each ROUTING_POINTER line with the routing section."""
    if routing is None:
        return body
    lines = body.split("\n")
    return "\n".join(routing.rstrip() if line.strip() == ROUTING_POINTER else line
                     for line in lines)


def parse_role(text, source="role"):
    """Parse the restricted YAML frontmatter of a role file. Fails closed."""
    if not text.startswith("---\n"):
        raise ValueError(f"{source}: missing YAML frontmatter")
    head, sep, body = text[4:].partition("\n---\n")
    if not sep:
        raise ValueError(f"{source}: unterminated YAML frontmatter")
    fields, key = {}, None
    for line in head.split("\n"):
        if line.startswith("  - ") and key is not None and isinstance(fields[key], list):
            fields[key].append(line[4:].strip())
        elif ":" in line and not line.startswith(" "):
            key, _, value = line.partition(":")
            key, value = key.strip(), value.strip()
            if key not in FRONTMATTER_KEYS or key in fields:
                raise ValueError(f"{source}: unexpected or repeated key {key!r}")
            fields[key] = value if value else []
        elif line.strip():
            raise ValueError(f"{source}: unparseable frontmatter line {line!r}")
    for key in ("name", "role", "description"):
        if not isinstance(fields.get(key), str) or not fields[key]:
            raise ValueError(f"{source}: frontmatter needs a non-empty {key!r}")
    for key in ("aliases", "tools"):
        if not isinstance(fields.get(key, []), list):
            raise ValueError(f"{source}: {key!r} must be a list")
    return fields, body.lstrip("\n")


def md(body, frontmatter, name=AGENT, description=DESC, mark=MARK):
    fields = {"name": name, "description": description, **frontmatter}

    def scalar(value):
        return "true" if value is True else "false" if value is False else quote(value)
    header = "\n".join(f"{key}: {scalar(value)}" for key, value in fields.items())
    return f"---\n{header}\n---\n<!-- {mark} -->\n\n{body}"


def render(body, routing=None):
    """The MiOS Workspace agent projections (one agent, every CLI)."""
    body = expand(body, routing)
    command = (
        "Use the native MiOS Workspace agent for the authorized task, or read the "
        "native agent inventory if no task was supplied. Do not start another CLI "
        "or change the selected provider. Report unsupported local routing and quota limits.\n\n"
        "Operator request: $ARGUMENTS"
    )
    # OpenCode v2 names this field subagent; v1 uses subtask. Neither
    # slash command may move a verified tmux head into a background child.
    opencode_foreground = "subagent: false\nsubtask: false\n"
    return {
        ".agents/agents/mios-workspace/agent.md": md(body, {
            "subagent": True, "mainAgent": True, "model": "inherit", "commandExecutionPolicy": "sandbox"}),
        ".claude/agents/mios-workspace.md": md(body, {"model": "inherit"}),
        ".codex/agents/mios-workspace.toml": f"# {MARK}\nname = {quote(AGENT)}\n"
            f"description = {quote(DESC)}\ndeveloper_instructions = {quote(body)}\n",
        ".gemini/agents/mios-workspace.md": md(body, {}),
        ".opencode/agents/mios-workspace.md": md(body, {"mode": "primary"}),
        ".github/agents/mios-workspace.agent.md": md(body, {}),
        # Vibe rejects any agent-file key outside VIBE_KEYS, including `name`;
        # the file name is the agent id.
        ".vibe/agents/mios-workspace.toml": f"# {MARK}\ndescription = {quote(DESC)}\n"
            'agent_type = "agent"\ndisplay_name = "MiOS Workspace"\n'
            f"instructions = {quote(body)}\n",
        ".opencode/commands/agent.md":
            f'---\ndescription: {quote(DESC)}\nagent: "{AGENT}"\n{opencode_foreground}---\n<!-- {MARK} -->\n\n{command}\n',
        ".opencode/commands/agents.md":
            f'---\ndescription: "Show native MiOS Workspace agent status"\n{opencode_foreground}---\n<!-- {MARK} -->\n\n'
            "Discover mios_agent_observe in the scoped MiOS MCP inventory. Report worker, "
            "process, pane and available mailbox evidence without taking a head lease. "
            "Report missing access; do not substitute an internal child session list. "
            "Do not start, stop, or refill workers or change tool access from this inventory command.\n",
    }


def render_roles(roles, routing=None):
    """Projections of the specialist roles: subagents.json plus each CLI's native agent file.

    roles: {name: source text}. The Claude projection drops the agy-only `tools`
    list so the subagent keeps Claude's default tools.
    """
    out, entries = {}, []
    for name in sorted(roles):
        fields, body = parse_role(roles[name], f"{ROLE_DIR.as_posix()}/{name}.md")
        if fields["name"] != name:
            raise ValueError(f"{ROLE_DIR.as_posix()}/{name}.md: name {fields['name']!r} must match the file name")
        body = expand(body, routing)
        tools = fields.get("tools", [])
        entries.append({
            "name": name,
            "aliases": fields.get("aliases", []),
            "role": fields["role"],
            "description": fields["description"],
            "tools": tools,
            "enable_write_tools": bool(WRITE_TOOLS & set(tools)),
            "enable_subagent_tools": bool(SUBAGENT_TOOLS & set(tools)),
            "system_prompt": body.strip(),
        })
        directory, suffix = ROLE_TARGETS["claude"]
        out[f"{directory}/{name}{suffix}"] = md(
            body, {"model": fields.get("model") or "inherit"}, name=name,
            description=fields["description"], mark=ROLE_MARK.format(name=name))
    out[SUBAGENTS] = json.dumps({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": SUBAGENTS_MARK,
        "title": "MiOS Subagents Configuration",
        "description": "Canonical MiOS subagent personas, capabilities and constraints, "
                       "projected from the role files in .agents/agents/.",
        "version": "3.0.0",
        "subagents": entries,
    }, ensure_ascii=False, indent=2) + "\n"
    return out


def load_roles(root):
    return {path.stem: path.read_text(encoding="utf-8")
            for path in sorted((root / ROLE_DIR).glob("*.md")) if path.is_file()}


def generated(text):
    return any(mark in text for mark in (MARK, SUBAGENTS_MARK, "Generated from " + ROLE_DIR.as_posix() + "/"))


def project_plugin(root, check):
    """Use the same bound tool declarations as the runtime client projector."""
    vendor = root / "usr/share/mios/mios.toml"
    if not vendor.exists() and root != Path(__file__).resolve().parents[1]:
        # Role-only exports have no system configuration or runtime.
        return
    with vendor.open("rb") as stream:
        python = tomllib.load(stream)["mcp"]["python"]
    launcher = Path(__file__).resolve().parents[1] / "usr/lib/mios/mios_worker_launch.py"
    entry = runpy.run_path(str(launcher))["agy_mcp_entry"](python)
    path = root / ".agents/plugins/mios-mcp/mcp_config.json"
    if path.resolve() != path:
        raise ValueError(f"refusing symlinked path: {path.relative_to(root)}")
    expected = json.dumps({"mcpServers": {"mios-control": entry}}, indent=2) + "\n"
    prior = path.read_text(encoding="utf-8") if path.exists() else None
    if prior == expected:
        return
    if check:
        raise ValueError(f"outdated asset: {path.relative_to(root)}")
    # Only migrate the original transport or a known generated declaration.
    # An operator's deny list, other servers or custom tool policies must survive.
    if prior is not None:
        legacy = {k: v for k, v in entry.items() if k != "tools"}
        if json.loads(prior) not in ({"mcpServers": {"mios-control": value}} for value in (legacy, entry)):
            raise ValueError(f"refusing to overwrite an operator asset: {path.relative_to(root)}")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(expected, encoding="utf-8", newline="\n")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    root = args.root.resolve(strict=True)
    try:
        routing = routing_section((root / SYSTEM).read_text(encoding="utf-8"))
        outputs = render((root / ROLE).read_text(encoding="utf-8"), routing)
        outputs.update(render_roles(load_roles(root), routing))
    except ValueError as error:
        ap.error(str(error))
    entries = {root / name: text for name, text in outputs.items()}
    # A role projection whose source role was removed is stale.
    stale = []
    for directory, suffix in ROLE_TARGETS.values():
        for path in sorted((root / directory).glob(f"*{suffix}")):
            if path not in entries and path.is_file() and "Generated from " + ROLE_DIR.as_posix() + "/" \
                    in path.read_text(encoding="utf-8"):
                stale.append(path)
    if args.check and stale:
        ap.error(f"stale projection without a source role: {stale[0].relative_to(root)}")
    for path, expected in entries.items():
        if path.resolve() != path:
            ap.error(f"refusing symlinked path: {path.relative_to(root)}")
        existing = path.read_text(encoding="utf-8") if path.is_file() else None
        if args.check and existing != expected:
            ap.error(f"outdated asset: {path.relative_to(root)}")
        if existing not in (None, expected) and not generated(existing):
            ap.error(f"refusing to overwrite an operator asset: {path.relative_to(root)}")
    try:
        project_plugin(root, args.check)
    except (KeyError, ValueError) as error:
        ap.error(str(error))
    if not args.check:
        for path in stale:
            path.unlink()
        for path, text in entries.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists() or path.read_text(encoding="utf-8") != text:
                path.write_text(text, encoding="utf-8", newline="\n")
    print(f"{len(entries)} MiOS agent assets {'verified' if args.check else 'projected'}")


if __name__ == "__main__":
    main()
