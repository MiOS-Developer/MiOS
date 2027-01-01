# AI-hint: Asks usr/lib/mios/desktop_inventory.py which dock folder each desktop file belongs to; settings and files come as JSON on stdin.
# AI-related: usr/lib/mios/desktop_inventory.py, src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs
import json
import sys
from pathlib import Path

sys.path.insert(0, "usr/lib/mios")
import desktop_inventory  # noqa: E402

ask = json.load(sys.stdin)
files = [(Path(path).name, Path(path)) for path in ask["files"]]
print(json.dumps(desktop_inventory.inventory(files, ask["settings"], source_ids=ask["source"], origins=ask["origins"])))
