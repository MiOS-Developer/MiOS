#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Records every MiOS program in the fapolicyd trust list of a machine that was installed from the repository. fapolicyd refuses all other programs from the next boot on. An image build records them in the Containerfile, after the last file is in place.
# AI-related: src/mios-rs/miosd/src/main.rs, automation/40-fapolicyd-trust.sh, /usr/share/mios/mios.toml [security.fapolicyd_trust]
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

if [[ "${MIOS_LIVE_APPLY:-0}" != 1 ]]; then
    mios_skip "The Containerfile records the programs of an image"
elif [[ "$(systemctl is-enabled fapolicyd.service 2>/dev/null)" == masked ]]; then
    mios_skip "fapolicyd is masked on this machine"
else
    "${MIOS_MIOSD_BIN:-/usr/libexec/mios/miosd}" harden --refresh-trust-only
    fapolicyd-cli --update >/dev/null 2>&1 || true # only a running daemon answers; it reads the list when it starts
    mios_ok "fapolicyd trusts the installed MiOS programs"
fi
