#!/usr/bin/env bash
# AI-hint: Offline regression test for firewall port projection validation before miosd is invoked.
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/automation/lib"
cp "$root/automation/44-firewall-ports.sh" "$tmp/automation/44-firewall-ports.sh"
cat > "$tmp/automation/lib/common.sh" <<'EOF'
mios_log() { :; }
mios_ok() { :; }
mios_err() { printf '%s\n' "$*" >&2; }
EOF

stub="$tmp/miosd"
calls="$tmp/calls"
cat > "$stub" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$MIOS_TEST_CALLS"
EOF
chmod +x "$stub"

run_script() {
    MIOS_MIOSD_BIN="$stub" MIOS_TEST_CALLS="$calls" "$@" bash "$tmp/automation/44-firewall-ports.sh" >/dev/null 2>&1
}

expect_rejected_without_backend() {
    local label="$1"
    shift
    if run_script "$@"; then
        echo "FAIL: $label unexpectedly succeeded" >&2
        exit 1
    fi
    if [[ -e "$calls" ]]; then
        echo "FAIL: $label invoked miosd" >&2
        exit 1
    fi
    echo "PASS: $label rejected before miosd"
}

expect_rejected_without_backend "missing required projection" env -u MIOS_FIREWALL_OPEN_PORTS
expect_rejected_without_backend "malformed TCP key" env MIOS_FIREWALL_OPEN_PORTS='ssh,bad;key' MIOS_PORTS_SSH=22
expect_rejected_without_backend "missing TCP port value" env -u MIOS_PORTS_SSH MIOS_FIREWALL_OPEN_PORTS=ssh
expect_rejected_without_backend "malformed UDP key" env MIOS_FIREWALL_OPEN_PORTS='' MIOS_FIREWALL_OPEN_UDP_PORTS='node,bad;key' MIOS_PORTS_NODE=8650
expect_rejected_without_backend "zero TCP port" env MIOS_FIREWALL_OPEN_PORTS=ssh MIOS_PORTS_SSH=0
expect_rejected_without_backend "TCP port above range" env MIOS_FIREWALL_OPEN_PORTS=ssh MIOS_PORTS_SSH=65536
expect_rejected_without_backend "zero UDP port" env MIOS_FIREWALL_OPEN_PORTS='' MIOS_FIREWALL_OPEN_UDP_PORTS=node MIOS_PORTS_NODE=0
expect_rejected_without_backend "UDP port above range" env MIOS_FIREWALL_OPEN_PORTS='' MIOS_FIREWALL_OPEN_UDP_PORTS=node MIOS_PORTS_NODE=65536

run_script env MIOS_FIREWALL_OPEN_PORTS='ssh,cockpit' MIOS_PORTS_SSH=1 MIOS_PORTS_COCKPIT=65535
if [[ "$(cat "$calls")" != firewall-ports ]]; then
    echo "FAIL: valid input changed the backend argv" >&2
    exit 1
fi
echo "PASS: valid projection preserves miosd firewall-ports argv"
