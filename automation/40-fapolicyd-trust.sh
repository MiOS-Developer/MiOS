#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures fapolicyd to use file-based trust (fs-verity) to enable secure, immutable application whitelisting on ComposeFS systems without boot delays.
# AI-related: fapolicyd.service
set -euo pipefail

# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "Set fapolicyd trust = file,rpmdb in /usr/lib and /etc fapolicyd.conf"

source "$(dirname "$0")/lib/common.sh"

# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# nothing puts on PATH at bake time, so the lookup this replaced could never
# succeed and the branch below it was dead on every build (task_962).
_miosd=""
_here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "${_here}/src/mios-rs/target/release/miosd" \
          "${_here}/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done

if [[ -z "$_miosd" ]]; then
    mios_err "Native miosd is required for fapolicyd trust configuration (task_962)"
    exit 1
fi

# MIOS_FAPOLICYD_ROOT lets a fixture tree stand in for / (task_1692).
_froot="${MIOS_FAPOLICYD_ROOT:-/}"
"$_miosd" harden --root "$_froot" --refresh-trust
mios_ok "Fapolicyd trust configured via miosd"

# Every native /usr/libexec/mios binary must be in the generated trust manifest:
# COPY'd binaries are not in the rpmdb, so an unlisted one is denied at exec.
[[ "$_froot" == / ]] && command -v fapolicyd-cli >/dev/null 2>&1 && fapolicyd-cli --update || true
_check="${_here}/usr/lib/fapolicyd/mios-native-trust-check.sh"
[[ -x "$_check" ]] || _check=/usr/lib/fapolicyd/mios-native-trust-check.sh
if ! _missing="$("$_check" "$_froot")"; then
    mios_err "native binaries missing from the fapolicyd trust manifest (denied at exec): ${_missing//$'\n'/ }"
    exit 1
fi
mios_ok "every native /usr/libexec/mios binary is enrolled in the fapolicyd trust manifest"

# fapolicyd refuses to start when BOTH the legacy monolithic ruleset
# (/etc/fapolicyd/fapolicyd.rules -- MiOS renders its complete policy there)
# and a populated /etc/fapolicyd/rules.d/ exist ("both old and new rule
# locations exist"). The fapolicyd RPM drops four generic Fedora defaults into
# rules.d; remove exactly those so the MiOS monolithic policy stands alone, as
# on a healthy blade. MiOS's own rule fragments live under
# /usr/lib/fapolicyd/rules.d and are never touched here.
if [[ "$_froot" == / ]]; then
    for _fr in 10-languages 20-dracut 21-updaters 30-patterns; do
        rm -f "/etc/fapolicyd/rules.d/${_fr}.rules"
    done
    mios_ok "removed the Fedora default fapolicyd rules.d fragments; monolithic policy stands alone"
fi

if [[ "$(systemctl is-enabled fapolicyd.service 2>/dev/null)" == masked ]]; then
    mios_skip "fapolicyd.service is masked here (its deploy type gates it off): trust configured, unit left masked"
else
    systemctl enable fapolicyd.service
    mios_ok "Trust = file,rpmdb set in fapolicyd.conf, fapolicyd.service enabled"
fi
