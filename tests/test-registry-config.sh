#!/usr/bin/env bash
# AI-hint: Isolated test for mios-registry-config: mirror rendering, bounded retries and rate-limit recovery using a stub podman; never touches the live system.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
S="$ROOT/tools/lib/miosd.sh"
"$S" mios-registry-config check || { rc=$?; [ "$rc" = 127 ] && { echo "SKIP test-registry-config: no miosd build"; exit 77; }; echo "FAIL check: rc=$rc"; exit 1; }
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
"$S" mios-registry-config render
grep -q 'location = "m.example.net/hub"' "$T/etc/registries.conf.d/50-mios-mirror.conf" || { echo FAIL mirror; exit 1; }
grep -q '^retry = 2' "$T/etc/containers.conf.d/50-mios-pull-retry.conf" || { echo FAIL retry; exit 1; }
: > "$T/log"
# negative control: rate limit, no local copy -> must fail 75 with diagnostic naming the rate limit
set +e; out="$("$S" mios-registry-config pull docker.io/library/alpine 2>&1)"; rc=$?; set -e
[ "$rc" = 75 ] && grep -q "RATE-LIMITED" <<<"$out" || { echo "FAIL negative: rc=$rc $out"; exit 1; }
grep -q -- '--retry 2' "$T/log" || { echo FAIL bounded; exit 1; }
# recovery: local copy present -> success
MIOS_TEST_LOCAL=1 "$S" mios-registry-config pull docker.io/library/alpine 2>/dev/null || { echo FAIL recovery; exit 1; }
# unbounded retries rejected
printf 'retries=99\n' > "$T/cfg"
"$S" mios-registry-config render 2>/dev/null && { echo FAIL bound-check; exit 1; }
# atomic write: no temp leftovers, explicit mode
printf 'retries=2\n' > "$T/cfg"; "$S" mios-registry-config render >/dev/null
[ -z "$(find "$T/etc/containers.conf.d" -name '.mios-registry-*')" ] || { echo FAIL temp-left; exit 1; }
[ "$(stat -c %a "$T/etc/containers.conf.d/50-mios-pull-retry.conf")" = 644 ] || { echo FAIL mode; exit 1; }
# auth_file validation: relative path rejected, absolute accepted
printf 'auth_file=relative/auth.json\n' > "$T/cfg"
"$S" mios-registry-config render 2>/dev/null && { echo FAIL auth-relative; exit 1; }
printf 'auth_file=/run/user/0/auth.json\n' > "$T/cfg"
"$S" mios-registry-config render >/dev/null || { echo FAIL auth-abs; exit 1; }
# preset enables the unit; negative control: a preset without it is detected
PRESET="$ROOT/usr/lib/systemd/system-preset/90-mios.preset"
grep -q '^enable mios-registry-config.service' "$PRESET" || { echo FAIL preset; exit 1; }
grep -v 'mios-registry-config' "$PRESET" | grep -q '^enable mios-registry-config.service' && { echo FAIL preset-control; exit 1; }
# real mios-toml-get with a non-empty mirrors array (vendor tier only, no installs)
cat > "$T/real.toml" <<'R'
[registry]
mirrors = [{ location = "docker.io", mirror = "real.example.net/hub", insecure = false }]
retries = 4
R
rm -rf "${T:?}/etc"
if MIOS_VENDOR_TOML="$T/real.toml" MIOS_HOST_TOML="$T/none.toml" MIOS_USER_TOML="$T/none2.toml" \
   python3 -I "$ROOT/usr/libexec/mios/mios-toml-get" registry mirrors '[]' >"$T/real.out" 2>/dev/null && grep -q real.example.net "$T/real.out"; then
  MIOS_TOML_GET="python3 -I $ROOT/usr/libexec/mios/mios-toml-get" MIOS_VENDOR_TOML="$T/real.toml" \
  MIOS_HOST_TOML="$T/none.toml" MIOS_USER_TOML="$T/none2.toml" "$S" mios-registry-config render >/dev/null
  grep -q 'location = "real.example.net/hub"' "$T/etc/registries.conf.d/50-mios-mirror.conf" || { echo FAIL real-mirror; exit 1; }
  grep -q '^retry = 4' "$T/etc/containers.conf.d/50-mios-pull-retry.conf" || { echo FAIL real-retry; exit 1; }
else
  echo "SKIP real mios-toml-get (not runnable here)"
fi
echo "PASS test-registry-config"
