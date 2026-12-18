#!/usr/bin/env bash
# AI-hint: The one bash reader of a scalar from the resolved mios.toml for build stages (mios_toml_scalar <table> <key>).
# AI-related: automation/lib/packages.sh, automation/77-composefs-verity.sh, automation/lib/ws7-uki-fapolicyd-build.sh, usr/libexec/mios/mios-toml-get
# AI-functions: mios_toml_scalar
# Needs _resolve_mios_toml (automation/lib/packages.sh). Prints nothing when the key is absent;
# the caller supplies the default, which itself comes from mios.toml.

mios_toml_scalar() {
    local table="$1" key="$2" toml_path
    toml_path="$(_resolve_mios_toml 2>/dev/null || true)"
    [[ -n "$toml_path" && -f "$toml_path" ]] || return 0
    awk -v table="$table" -v key="$key" '
        /^\[/ {
            in_section = 0
            line = $0
            sub(/^\[/, "", line); sub(/\][[:space:]]*$/, "", line)
            gsub(/[[:space:]]/, "", line)
            if (line == table) in_section = 1
            next
        }
        in_section {
            if (match($0, "^[[:space:]]*" key "[[:space:]]*=")) {
                value = $0
                sub(/^[^=]*=[[:space:]]*/, "", value)
                sub(/[[:space:]]*#.*$/, "", value)
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
                gsub(/^"|"$/, "", value)
                print value
                exit 0
            }
        }
    ' "$toml_path"
}
