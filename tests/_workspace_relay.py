# AI-hint: Shared by the tmux workspace tests: sends one request to the native workspace program under the vendor policy.
"""Drives `mios-agent-relay --workspace` and `mios-mcp-server` from this checkout."""
import atexit
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
RELAY = [str(ROOT / "tools/lib/native.sh"), "mios-agent-relay"]
SERVER = [*RELAY, "run", "mios-mcp-server"]
DATA = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))

# The resource pane runs btop. Where none is installed it would end at once and take its pane along.
if shutil.which("btop") is None:
    _programs = tempfile.TemporaryDirectory(prefix="adv-programs-")
    atexit.register(_programs.cleanup)
    _btop = Path(_programs.name) / "btop"
    _btop.write_text("#!/bin/sh\nexec sleep 3600\n", encoding="utf-8")
    _btop.chmod(0o755)
    os.environ["PATH"] += os.pathsep + _programs.name


def workspace_call(action, ui=None, **arguments):
    """The result of one workspace request; RuntimeError with the program's own message when refused."""
    ui = ui or {}
    request = {
        "action": action, "adapter": shlex.join(SERVER), "adapter_python": DATA["mcp"]["python"],
        "workspace": DATA["mcp"]["tmux"]["workspace"], "human_socket": DATA["keybindings"]["socket_name"],
        "session": ui.get("session") or DATA["keybindings"]["terminal_session"], "directory": os.getcwd(), **arguments,
    }
    if ui:
        request.update(socket=ui["socket"], head=ui["pane"])
    done = subprocess.run([*RELAY, "--workspace"], input=json.dumps(request), capture_output=True, text=True, timeout=15)
    try:
        receipt = json.loads(done.stdout)
    except ValueError as error:
        raise RuntimeError(f"failed to parse workspace response: {error}; stderr: {done.stderr}") from error
    if done.returncode or not receipt.get("ok"):
        raise RuntimeError(receipt.get("error") or done.stderr)
    return receipt["result"]
