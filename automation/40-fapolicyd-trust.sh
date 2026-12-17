#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures fapolicyd to use file-based trust (fs-verity) to enable secure, immutable application whitelisting on ComposeFS systems without boot delays, and enrolls the native (non-RPM) /usr/libexec/mios binaries in a generated trust.d drop-in.
# AI-related: fapolicyd.service, usr/lib/fapolicyd/mios-native-trust, /usr/share/mios/mios.toml [security.fapolicyd_trust] [build.native], tools/drift-checks.py fapolicyd-trust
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

"$_miosd" harden
mios_ok "Fapolicyd trust configured via miosd"

# Native binaries COPY'd from the rust-builder stage are not in the rpmdb, so with
# trust = file,rpmdb fapolicyd denies their execve unless a trust.d file lists them.
# The list comes from the SSOT [build.native] catalog, never a hand-kept copy; a
# required binary that is absent fails the build here, before boot (task_1692).
# `miosd harden --refresh-trust` at the end of the Containerfile re-hashes the
# whole final payload into [security.fapolicyd_trust].manifest_path as well.
_trust_root="${MIOS_FAPOLICYD_TRUST_ROOT:-/}"
_trust_helper=""
for _c in "${_here}/usr/lib/fapolicyd/mios-native-trust" /usr/lib/fapolicyd/mios-native-trust; do
    if [[ -r "$_c" ]]; then _trust_helper="$_c"; break; fi
done
if [[ -z "$_trust_helper" ]]; then
    mios_err "usr/lib/fapolicyd/mios-native-trust is missing: native /usr/libexec/mios binaries cannot be enrolled"
    exit 1
fi
python3 "$_trust_helper" write --root "$_trust_root"
python3 "$_trust_helper" verify --root "$_trust_root"
mios_ok "Native /usr/libexec/mios binaries enrolled in fapolicyd file trust"

if [[ "$(systemctl is-enabled fapolicyd.service 2>/dev/null)" == masked ]]; then
    mios_skip "fapolicyd.service is masked here (its deploy type gates it off): trust configured, unit left masked"
else
    systemctl enable fapolicyd.service
    mios_ok "Trust = file,rpmdb set in fapolicyd.conf, fapolicyd.service enabled"
fi
