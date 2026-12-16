#!/usr/bin/env python3
"""Project one MiOS Workspace role into supported native agent formats."""
import argparse
import json
from pathlib import Path

AGENT = "mios-workspace"
DESC = "MiOS AI Workspace head or assigned worker with native MCP tools and verified task handoff."
ROLE = Path("usr/share/mios/ai/mios-workspace-agent.md")
MARK = "Generated from " + ROLE.as_posix() + "; do not edit."


def quote(value):
    return json.dumps(value, ensure_ascii=False)


def md(body, frontmatter):
    fields = {"name": AGENT, "description": DESC, **frontmatter}
    def scalar(value):
        return "true" if value is True else "false" if value is False else quote(value)
    header = "\n".join(f"{key}: {scalar(value)}" for key, value in fields.items())
    return f"---\n{header}\n---\n<!-- {MARK} -->\n\n{body}"


def render(body):
    toml = f"# {MARK}\nname = {quote(AGENT)}\ndescription = {quote(DESC)}\n"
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
        ".codex/agents/mios-workspace.toml": toml + f"developer_instructions = {quote(body)}\n",
        ".gemini/agents/mios-workspace.md": md(body, {}),
        ".opencode/agents/mios-workspace.md": md(body, {"mode": "primary"}),
        ".github/agents/mios-workspace.agent.md": md(body, {}),
        ".vibe/agents/mios-workspace.toml": toml + 'agent_type = "agent"\ndisplay_name = "MiOS Workspace"\n'
            + f"instructions = {quote(body)}\n",
        ".opencode/commands/agent.md":
            f'---\ndescription: {quote(DESC)}\nagent: "{AGENT}"\n{opencode_foreground}---\n<!-- {MARK} -->\n\n{command}\n',
        ".opencode/commands/agents.md":
            f'---\ndescription: "Show native MiOS Workspace agent status"\n{opencode_foreground}---\n<!-- {MARK} -->\n\n'
            "Discover mios_agent_observe in the scoped MiOS MCP inventory. Report worker, "
            "process, pane and available mailbox evidence without taking a head lease. "
            "Report missing access; do not substitute an internal child session list. "
            "Do not start, stop, or refill workers or change tool access from this inventory command.\n",
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    root = args.root.resolve(strict=True)
    body = (root / ROLE).read_text(encoding="utf-8")
    entries = {root / name: text for name, text in render(body).items()}
    for path, expected in entries.items():
        if path.resolve() != path:
            ap.error(f"refusing symlinked path: {path.relative_to(root)}")
        existing = path.read_text(encoding="utf-8") if path.is_file() else None
        if args.check and existing != expected:
            ap.error(f"outdated asset: {path.relative_to(root)}")
        if existing not in (None, expected) and MARK not in existing:
            ap.error(f"refusing to overwrite an operator asset: {path.relative_to(root)}")
    if not args.check:
        for path, text in entries.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists() or path.read_text(encoding="utf-8") != text:
                path.write_text(text, encoding="utf-8", newline="\n")
    print(f"{len(entries)} MiOS Workspace assets {'verified' if args.check else 'projected'}")


if __name__ == "__main__":
    main()
