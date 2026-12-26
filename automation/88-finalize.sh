#!/usr/bin/env bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Finalizes the build by applying systemd presets, setting the default boot target, scrubbing credential leaks, purging D...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

# Record the profile this bake IS as MIOS_PROFILES_DEFAULT in os-release file $1:
# mios-gate image-equivalence reads it back from /usr/lib/mios/version and
# /usr/lib/os-release and refuses an image whose records disagree with the
# asserted profile (task_3465). Replaces an existing line, never duplicates it.
# tests/test_image_equivalence_wiring.py sources this.
mios_finalize_record_profile() {
    local osr="$1" profile="$2"
    [[ "$profile" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || die "Profile record: invalid profile name '${profile}'"
    [[ -f "$osr" ]] || die "Profile record: ${osr} is missing"
    if grep -q '^MIOS_PROFILES_DEFAULT=' "$osr"; then
        sed -i "s|^MIOS_PROFILES_DEFAULT=.*|MIOS_PROFILES_DEFAULT=${profile}|" "$osr"
    else
        printf 'MIOS_PROFILES_DEFAULT=%s\n' "$profile" >> "$osr"
    fi
}

[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0

# Apply both managers offline in the image. System presets never enable the
# operator's launcher broker or desktop user units; ignoring this left Day-0
# tools without their broker socket even though the user preset said enabled.
systemctl --no-reload preset-all
systemctl --global --no-reload preset-all

systemctl set-default multi-user.target 2>/dev/null || true

install -d -m 0755 ${MIOS_SHARE_DIR}

mios_log "Scrubbing build-time credentials and override scripts"
rm -f /etc/containers/auth.json \
      /root/.docker/config.json \
      /root/.containers/auth.json \
      /ctx/automation/99-overrides.sh \
      /usr/local/bin/99-overrides.sh \
      /usr/bin/99-overrides.sh 2>/dev/null || true

$DNF_BIN "${DNF_SETOPT[@]}" clean all 2>/dev/null || true
rm -rf /var/cache/libdnf5 /var/cache/dnf /var/log/dnf5.log* 2>/dev/null || true

MIOS_VERSION=$(cat /ctx/VERSION 2>/dev/null || echo "Unknown")
install -d -m 0755 ${MIOS_USR_DIR}
if [[ -n "${SOURCE_DATE_EPOCH:-}" ]]; then
    MIOS_BUILT=$(date -u -d "@${SOURCE_DATE_EPOCH}" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u +%Y-%m-%dT%H:%M:%SZ)
else
    MIOS_BUILT=$(date -u +%Y-%m-%dT%H:%M:%SZ)
fi
_resolved_profile="${BUILD_PROFILE:-${MIOS_PROFILES_DEFAULT:-full}}"
cat > "${MIOS_USR_DIR}/version" <<EOF
MIOS_VERSION=${MIOS_VERSION}
MIOS_BASE=ucore-hci-stable-nvidia
MIOS_BUILT=${MIOS_BUILT}
MIOS_PROFILES_DEFAULT=${_resolved_profile}
EOF
ln -sf "${MIOS_USR_DIR}/version" "${MIOS_USR_DIR}/mios-version"

OSR=/usr/lib/os-release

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
    mios_err "Native miosd is required to finalize os-release (task_962)"
    exit 1
fi

# No blanket success log here: miosd prints what it actually did, including the
# two cases where it projects nothing. Asserting the projection on the strength
# of the exit code is what made the old miosd leg unfalsifiable.
"$_miosd" finalize-osrelease --path "$OSR" --version "$MIOS_VERSION"
mios_finalize_record_profile "$OSR" "$_resolved_profile"

# Capture only the clean baked image's actual desktop package owners and
# Flatpak exports, plus the checked-in overlay desktop entries. Never run this
# system-wide capture on a mutable user machine: later operator apps stay loose.
if [[ -f /usr/libexec/mios/mios-dock-app-inventory ]]; then
    /usr/bin/python3 /usr/libexec/mios/mios-dock-app-inventory --capture-bundle --source-root "$_here"
fi

mios_ok "Finalized"
