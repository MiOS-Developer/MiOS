#!/usr/bin/env bash
# AI-hint: Isolated test for mios-registry-config: mirror rendering, bounded retries and rate-limit recovery using a stub podman; never touches the live system.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
S="$ROOT/usr/libexec/mios/mios-registry-config"
# stub toml-get: key -> value from env-provided file
cat > "$T/toml-get" <<'G'
#!/usr/bin/env bash
v="$(grep -m1 "^$2=" "$MIOS_TEST_CFG" | cut -d= -f2-)"; printf '%s\n' "${v:-${3:-}}"
G
cat > "$T/podman" <<'P'
#!/usr/bin/env bash
echo "$@" >> "$MIOS_TEST_LOG"
case "$1" in
  image) [ "${MIOS_TEST_LOCAL:-0}" = 1 ];;
  pull) echo "toomanyrequests: You have reached your pull rate limit" >&2; exit 125;;
esac
P
chmod +x "$T/toml-get" "$T/podman"
export MIOS_TOML_GET="bash $T/toml-get" MIOS_PODMAN="bash $T/podman" MIOS_CONTAINERS_ETC="$T/etc" MIOS_TEST_CFG="$T/cfg" MIOS_TEST_LOG="$T/log"
printf 'mirrors=[{"location":"docker.io","mirror":"m.example.net/hub"}]\nretries=2\nretry_delay=1s\n' > "$T/cfg"
python3 -I "$S" render
grep -q 'location = "m.example.net/hub"' "$T/etc/registries.conf.d/50-mios-mirror.conf" || { echo FAIL mirror; exit 1; }
grep -q '^retry = 2' "$T/etc/containers.conf.d/50-mios-pull-retry.conf" || { echo FAIL retry; exit 1; }
: > "$T/log"
# negative control: rate limit, no local copy -> must fail 75 with diagnostic naming the rate limit
set +e; out="$(python3 -I "$S" pull docker.io/library/alpine 2>&1)"; rc=$?; set -e
[ "$rc" = 75 ] && grep -q "RATE-LIMITED" <<<"$out" || { echo "FAIL negative: rc=$rc $out"; exit 1; }
grep -q -- '--retry 2' "$T/log" || { echo FAIL bounded; exit 1; }
# recovery: local copy present -> success
MIOS_TEST_LOCAL=1 python3 -I "$S" pull docker.io/library/alpine 2>/dev/null || { echo FAIL recovery; exit 1; }
# unbounded retries rejected
printf 'retries=99\n' > "$T/cfg"
python3 -I "$S" render 2>/dev/null && { echo FAIL bound-check; exit 1; }
echo "PASS test-registry-config"
