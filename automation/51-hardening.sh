#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Enables and symlinks security services (usbguard, auditd, fapolicyd) into the multi-user.target.wants directory and pr...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

chmod 0600 /usr/lib/usbguard/usbguard-daemon.conf 2>/dev/null || true

# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# nothing puts on PATH at bake time, so the lookup this replaced could never
# succeed and the branch below it was dead on every build (task_962). Same
# `miosd harden` stage 40 calls; it is idempotent, and 40 runs first.
_miosd=""
_h51="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "${_h51}/src/mios-rs/target/release/miosd" \
          "${_h51}/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done

if [[ -z "$_miosd" ]]; then
    mios_err "Native miosd is required for hardening services (task_962)"
    exit 1
fi

"$_miosd" harden
mios_ok "Hardening services enabled via miosd"

# fapolicyd integrity from the SSOT ([security.fapolicyd_trust].integrity, default sha256), applied to
# BOTH the /usr/lib and /etc copies (USR-OVER-ETC parity). Degrade-open: a missing conf never fails the bake.
_integ="$(sed -n '/^\[security\.fapolicyd_trust\]/,/^\[/{s/^integrity *= *"\([a-z0-9]*\)".*/\1/p}' "${_h51}/usr/share/mios/mios.toml" 2>/dev/null | head -n1)"
_integ="${_integ:-sha256}"
for _fc in /usr/lib/fapolicyd/fapolicyd.conf /etc/fapolicyd/fapolicyd.conf; do
    [[ -f "$_fc" ]] || continue
    if grep -q '^integrity *=' "$_fc"; then sed -i "s/^integrity *=.*/integrity = ${_integ}/" "$_fc" || true
    else printf 'integrity = %s\n' "${_integ}" >> "$_fc" || true; fi
done

# fapolicyd report_interval from the SSOT ([security.fapolicyd_trust].report_interval, default 2), on both copies like
# integrity above. 0 leaves held opens waiting for as long as the machine stays busy.
_rpt="$(sed -n '/^\[security\.fapolicyd_trust\]/,/^\[/{s/^report_interval *= *\([0-9][0-9]*\).*/\1/p}' "${_h51}/usr/share/mios/mios.toml" 2>/dev/null | head -n1)"
_rpt="${_rpt:-2}"
for _fc in /usr/lib/fapolicyd/fapolicyd.conf /etc/fapolicyd/fapolicyd.conf; do
    [[ -f "$_fc" ]] || continue
    if grep -q '^report_interval *=' "$_fc"; then sed -i "s/^report_interval *=.*/report_interval = ${_rpt}/" "$_fc" || true
    else printf 'report_interval = %s\n' "${_rpt}" >> "$_fc" || true; fi
done

if command -v fagenrules &>/dev/null; then
    mios_log "Pre-generate fapolicyd trust database"
    # The package's own ownership: root owns the policy and trust, the daemon reads them as group
    # fapolicyd. A daemon-owned tree would let fapolicyd rewrite its own rules, and miosd harden
    # refuses to write the native trust manifest under it.
    chown -R root:fapolicyd /etc/fapolicyd 2>/dev/null || true
    # fapolicyd.service runs fagenrules before every start and fails with it, so a rule set it
    # refuses must fail the bake, not each boot.
    _frules=/etc/fapolicyd/fapolicyd.rules; [[ -f "$_frules" ]] || _frules=/etc/fapolicyd/compiled.rules
    if ! _fout="$(fagenrules 2>&1 && fapolicyd-cli --check-rules "$_frules" 2>&1)"; then
        mios_err "fapolicyd refuses its rules and could never start: ${_fout//$'\n'/ }"
        exit 1
    fi
    fapolicyd-cli --update 2>/dev/null || true
fi

mios_ok "Hardening services wired"
# Install the committed [security.luks] projection, never re-derive it, so /etc
# carries exactly the bytes check_clevis_luks diffed.
_clevis_env="$(dirname "${BASH_SOURCE[0]}")/../etc/mios/clevis-luks.env"
[[ -f "${_clevis_env}" ]] || { mios_err "clevis-luks.env absent: ${_clevis_env}"; exit 1; }
[[ "${_clevis_env}" -ef /etc/mios/clevis-luks.env ]] || install -D -m 0644 "${_clevis_env}" /etc/mios/clevis-luks.env
mios_ok "Installed the committed clevis-luks.env projection"

# Declarative Flatpak permission lockdown profile (task_433)
_fp_override="$(dirname "${BASH_SOURCE[0]}")/../usr/share/flatpak/overrides/global"
if [[ -f "${_fp_override}" ]]; then
    [[ "${_fp_override}" -ef /usr/share/flatpak/overrides/global ]] || install -D -m 0644 "${_fp_override}" /usr/share/flatpak/overrides/global 2>/dev/null || true
    mios_ok "Installed global Flatpak lockdown profile"
fi
