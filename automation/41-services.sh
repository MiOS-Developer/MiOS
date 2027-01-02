#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures systemd services, enforces cgroup v2 compliance, fixes unit file permissions, and applies environment-specific gatin...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "Service configuration ${MIOS_VERSION:-}"

for unit_file in \
    /usr/lib/systemd/system/var-home.mount \
    /usr/lib/systemd/system/var-lib-containers.mount \
    /usr/lib/systemd/system/mios-ceph-bootstrap.service \
    /usr/lib/systemd/system/cockpit.socket.d/listen.conf \
; do
    [ -f "$unit_file" ] && chmod 644 "$unit_file"
done
echo "[20-services] Fixed systemd unit file permissions"

_mios_src_root="$(cd "$(dirname "$0")/.." && pwd)"
source "${_mios_src_root}/automation/lib/common.sh"
mios_project_config "$_mios_src_root" cockpit
mios_project_config "$_mios_src_root" ha-backend-preset
# On a live host the tree is the root: source and target are one file.
[[ "${_mios_src_root}/etc/cockpit/cockpit.conf" -ef /etc/cockpit/cockpit.conf ]] || install -D -m 0644 "${_mios_src_root}/etc/cockpit/cockpit.conf" /etc/cockpit/cockpit.conf
echo "[20-services] projected /etc/cockpit/cockpit.conf from mios.toml [cockpit] SSOT"

echo "[20-services] WSL2/OCI service-skip drop-ins delivered via system_files overlay"

# ttyd -I page from [ttyd].version; fails if the anchor moved, the page differs from its golden, or the package version differs.
# The page belongs with the package: a build profile without the [packages.<s>] section that carries
# ttyd has no binary to match (ADR-0025, task 3467), so only then is the bake skipped. Inside it, or when
# BUILD_PROFILE_SECTIONS selects every section, the version equality is still enforced.
_ttyd_section="$("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" --from "${MIOS_TOML:-${_mios_src_root}/usr/share/mios/mios.toml}" --rows packages @ 'pkgs?' \
    | awk -F'\t' '$2 ~ /[[,]"ttyd"[],]/ { n++; found = found " " $1 }
        END { if (n == 1) print substr(found, 2); else { print "exactly one [packages.<s>] section must carry ttyd, found:" found >"/dev/stderr"; exit 1 } }')"
_ttyd_sel="${BUILD_PROFILE_SECTIONS:-}"
if [[ -n "${_ttyd_sel// }" && "${_ttyd_sel// }" != "*" && " ${_ttyd_sel} " != *" ${_ttyd_section} "* ]]; then
    echo "[20-services] SKIP ttyd page: [packages.${_ttyd_section}] outside profile ${MIOS_PROFILES_DEFAULT:-unknown}"
else
    _portal_edge=(env MIOS_TOML_ROOT="$_mios_src_root" "$_mios_src_root/tools/lib/native.sh" mios-agent-relay run mios-portal-edge)
    _ttyd_url="$("${_portal_edge[@]}" --ttyd-url)"
    _ttyd_src="$(mktemp)"
    curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 20 --max-time 120 "$_ttyd_url" -o "$_ttyd_src"
    "${_portal_edge[@]}" --ttyd-page "$_ttyd_src" --installed-version "$(rpm -q --qf '%{VERSION}' ttyd)"
    rm -f "$_ttyd_src"
    echo "[20-services] patched ttyd page baked from ${_ttyd_url}"
fi

# Keep the power mode chosen on this machine: a profile that is not from MiOS gives way to the MiOS profile of that mode.
_mode="$(cat /etc/tuned/ppd_base_profile 2>/dev/null || true)"
grep -qs '^mios-host' /etc/tuned/active_profile || tuned-adm profile "$(sed -n "0,/^${_mode:-balanced}=/s///p" /etc/tuned/ppd.conf)" 2>/dev/null || true

echo "[20-services] chmod 644 applied to unit files; TuneD profile: $(cat /etc/tuned/active_profile 2>/dev/null)"
