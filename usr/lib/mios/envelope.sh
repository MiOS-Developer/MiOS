#!/usr/bin/env bash
# AI-hint: The one JSON result envelope the mios-flatpak and mios-winget verbs print: mios_emit_envelope <PREFIX> <verb> [id], reading <PREFIX>_RC, <PREFIX>_OUT and <PREFIX>_ERR.
# AI-related: usr/libexec/mios/mios-flatpak, usr/libexec/mios/mios-winget
# AI-functions: mios_emit_envelope
mios_emit_envelope() {
    local prefix="$1" verb="$2" id="${3:-}"
    local rc_var="${prefix}_RC" out_var="${prefix}_OUT" err_var="${prefix}_ERR"
    MIOS_ENV_OUT="${!out_var-}" MIOS_ENV_ERR="${!err_var-}" python3 - "$verb" "$id" "${!rc_var:-0}" <<'PYEOF'
import json, os, sys
verb, ident, rc = sys.argv[1], sys.argv[2], int(sys.argv[3])
print(json.dumps({
    "ok": rc == 0,
    "verb": verb,
    "id": ident or None,
    "exit_code": rc,
    "stdout": os.environ.get("MIOS_ENV_OUT", ""),
    "stderr": os.environ.get("MIOS_ENV_ERR", ""),
}))
PYEOF
}
