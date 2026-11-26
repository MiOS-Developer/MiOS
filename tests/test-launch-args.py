# AI-hint: A test script for validating the `server._build_dispatch_cmd` logic by iterating through various app launch scenarios to verify that the correct command strings are generated for the agent-pipe.
# AI-related: /usr/lib/mios/agent-pipe
import sys, asyncio
import _agentpipe_path  # noqa: F401
import server

cases = [
    ("launch_app", {"path": "/usr/bin/nautilus"}),
    ("launch_app", {"path": "/mnt/c/Windows/notepad.exe"}),
    ("launch_app", {"path": "/usr/share/applications/firefox.desktop"}),
    ("launch_app", {"name": "epiphany"}),
    ("launch_app", {"name": "mios_apps"}),   # defensive reject
    ("launch_app", {}),                       # no name+no path
    ("open_app",   {"path": "/usr/bin/code", "position": "left"}),
    ("open_app",   {"name": "steam://rungameid/284160"}),
    ("open_app",   {"name": "dark\u2011theme editor"}),
]
for tool, args in cases:
    cmd = server._build_dispatch_cmd(tool, args)
    print(f"  {tool}({args}) -> {cmd!r}")
    if args.get("name") == "steam://rungameid/284160":
        assert cmd and "steam://rungameid/284160" in cmd, f"URI truncated: {cmd!r}"
    if args.get("name") == "dark\u2011theme editor":
        assert cmd and "dark-theme editor" in cmd, f"Unicode dash not normalized: {cmd!r}"
