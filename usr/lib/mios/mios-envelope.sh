#!/bin/bash
# AI-hint: The ONE JSON envelope emitter for the agent-facing package CLIs (mios-flatpak, mios-winget): mios_emit_envelope VERB ID RC STDOUT STDERR (WS-DEDUP task_3479).
# AI-related: usr/libexec/mios/mios-flatpak, usr/libexec/mios/mios-winget
mios_emit_envelope() {
    local verb="$1" id="${2:-}" rc="${3:-0}"
    _MIOS_ENV_OUT="${4:-}" _MIOS_ENV_ERR="${5:-}" python3 - "$verb" "$id" "$rc" <<'PYEOF'
import json, os, sys
verb, ident, rc = sys.argv[1], sys.argv[2], int(sys.argv[3])
print(json.dumps({
    "ok": rc == 0,
    "verb": verb,
    "id": ident or None,
    "exit_code": rc,
    "stdout": os.environ.get("_MIOS_ENV_OUT", ""),
    "stderr": os.environ.get("_MIOS_ENV_ERR", ""),
}))
PYEOF
}
