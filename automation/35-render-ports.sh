#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Renders every [ports] entry from mios.toml into install.env as MIOS_PORT_* via miosd, resolved by absolute path.
# AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/main.rs, automation/lib/globals.sh
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

# nohc mode (task_2116): the bare-port block of [security.nohc_allowlist].exempt_patterns is
# generated from the [ports] keys named in loopback_port_keys.
#   --nohc-print [toml]   print the generated block   --nohc-check [toml]   exit 1 on drift
#   --nohc-write [toml]   rewrite the block in place (source tree only; never run at bake time)
case "${1:-}" in
    --nohc-print|--nohc-check|--nohc-write)
        _mode="${1#--nohc-}"; _t="${2:-$(dirname "${BASH_SOURCE[0]}")/../usr/share/mios/mios.toml}"
        exec python3 - "$_mode" "$_t" <<'PY'
import re, sys, tomllib
mode, path = sys.argv[1:3]
text = open(path, encoding="utf-8").read()
data = tomllib.loads(text)
keys = data["security"]["nohc_allowlist"]["loopback_port_keys"]
ports = data["ports"]
missing = [k for k in keys if not isinstance(ports.get(k), int)]
if missing:
    sys.exit("nohc: loopback_port_keys not in [ports]: " + ", ".join(missing))
seen, lines = set(), []
for k in keys:
    if ports[k] not in seen:
        seen.add(ports[k]); lines.append('    ":%d(?![0-9])",' % ports[k])
rx = re.compile(r"(    # BEGIN GENERATED nohc-ports[^\n]*\n)(.*?)(    # END GENERATED nohc-ports)", re.S)
m = rx.search(text)
if not m:
    sys.exit("nohc: BEGIN/END GENERATED nohc-ports markers missing in " + path)
gen = "\n".join(lines) + "\n"
if mode == "print":
    sys.stdout.write(gen)
elif mode == "check":
    if m.group(2) != gen:
        sys.stderr.write("nohc: exempt_patterns drift; run 35-render-ports.sh --nohc-write\n")
        sys.exit(1)
    print("nohc: exempt_patterns match [ports]")
else:
    open(path, "w", encoding="utf-8").write(text[:m.start(2)] + gen + text[m.end(2):])
PY
        ;;
esac

TOML_FILE="/usr/share/mios/mios.toml"
ENV_FILE="/etc/mios/install.env"
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

mios_log "Extract ports from $TOML_FILE to $ENV_FILE"

mkdir -p "$(dirname "$ENV_FILE")"
touch "$ENV_FILE"

# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# is not on PATH at bake time, so the lookup this replaced could never succeed
# and the branch below it was dead on every build (task_962).
_miosd=""
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "$_here/../src/mios-rs/target/release/miosd" \
          "$_here/../src/mios-rs/target/debug/miosd"; do
    if [ -n "$_c" ] && [ -x "$_c" ]; then _miosd="$_c"; break; fi
done

if [ -z "$_miosd" ]; then
    mios_err "miosd not found -- cannot render ports. Build it: cd src/mios-rs && cargo build --release --locked -p miosd"
    exit 2
fi

"$_miosd" render-ports --toml "$TOML_FILE" --out "$ENV_FILE"
mios_ok "Wrote MIOS_PORT_* to $ENV_FILE via miosd"
