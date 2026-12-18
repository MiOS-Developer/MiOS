#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Configures the [versions].fedora repository metadata (checked against the base image's release) and enforces priority 98 for base repos to ensure stable package resolution on ucore.
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/repo-hygiene.sh"

# A packit COPR project lives only as long as the upstream pull request it was
# built for. A .repo for one inherited from the base 404s on every metadata
# refresh afterwards, so it goes before the first dnf call of the build. A live
# host's repositories are the operator's: they are reported, not removed.
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    while IFS= read -r _packit_repo; do
        [[ -n "$_packit_repo" ]] && mios_warn "ephemeral packit COPR repo left in place on a live host: ${_packit_repo}"
    done < <(mios_ephemeral_repo_files "")
else
    mios_log "Remove ephemeral packit COPR repos"
    mios_purge_ephemeral_repos ""
fi

mios_log "Elevate base repos to priority 98"
if [[ -d /etc/yum.repos.d ]]; then
    for repo in /etc/yum.repos.d/fedora*.repo /etc/yum.repos.d/ublue-os*.repo; do
        if [[ -f "$repo" ]] && ! grep -q '^priority=' "$repo"; then
            sed -i '/^\[.*\]/a priority=98' "$repo"
        fi
    done
fi

# The release comes from mios.toml [versions].fedora (globals.sh projects it),
# never a literal: the repos must match the base image, and a fallback number
# silently pulls packages from another release once the base moves on.
_fver="${MIOS_VERSIONS_FEDORA:-}"
if [[ ! "$_fver" =~ ^[0-9]+$ ]]; then
    mios_err "mios.toml [versions].fedora is not a release number: [${_fver}]"
    exit 1
fi

# The base image's own release. By this stage 01-system-files-overlay has
# already replaced /usr/lib/os-release with MiOS's own, whose PLATFORM_ID is a
# projection of [versions].fedora -- comparing against it would compare the
# SSOT with itself. The base's RPM database is not overlaid: the package that
# provides system-release carries the base's release as its version.
# mios_base_release (lib/repo-hygiene.sh) reads it, falling back to an
# unmodified Fedora os-release when the RPM database has no answer.
_base_fver="$(mios_base_release "")"
if [[ -z "$_base_fver" ]]; then
    mios_warn "neither the RPM database nor a Fedora os-release names the base's release; using [versions].fedora=${_fver} unchecked"
elif [[ "$_base_fver" != "$_fver" ]]; then
    mios_err "the base image is Fedora ${_base_fver} but mios.toml [versions].fedora is ${_fver}; set it to ${_base_fver}"
    exit 1
fi

# $releasever is pinned to the base's release: the overlaid os-release carries
# the MiOS project version in VERSION_ID, and PackageKit resolves $releasever
# from that field. The RPM answer wins; [versions].fedora stands in only when
# the base named no release and the check above could not run. A live host
# follows [bootstrap.linux].pin_releasever.
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 && "${MIOS_BOOTSTRAP_LINUX_PIN_RELEASEVER:-true}" != true ]]; then
    mios_skip "\$releasever is not pinned ([bootstrap.linux].pin_releasever is off)"
else
    mios_pin_releasever "" "${_base_fver:-$_fver}"
    mios_ok "Pinned dnf \$releasever to ${_base_fver:-$_fver} (/etc/dnf/vars/releasever)"
fi

mios_log "Import Fedora ${_fver} GPG key"
GPG_KEY_PATH="/usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-${_fver}-x86_64"
if [[ ! -f "$GPG_KEY_PATH" ]]; then
    $DNF_BIN "${DNF_SETOPT[@]}" install -y --skip-unavailable fedora-gpg-keys \
        || warn "[01-repos] fedora-gpg-keys import failed; continuing"
fi

mios_log "Add Fedora ${_fver} repository"
# Absolute path, never `command -v`: miosd installs to /usr/libexec/mios, which
# nothing puts on PATH at bake time, so the lookup this replaced could never
# succeed and the branch below it was dead on every build (task_962).
_miosd=""
_r05="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
for _c in "${MIOS_MIOSD_BIN:-}" \
          /usr/libexec/mios/miosd \
          "${_r05}/src/mios-rs/target/release/miosd" \
          "${_r05}/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done

if [[ -z "$_miosd" ]]; then
    mios_err "Native miosd is required to render repos (task_962)"
    exit 1
fi

_online_flag=()
if [[ "${MIOS_ONLINE_BUILD:-0}" == "1" ]]; then
    _online_flag=(--online)
fi
"$_miosd" render-repos --fedora-version "$_fver" "${_online_flag[@]}"
mios_ok "Rendered fedora-${_fver}.repo via miosd"

# Record the Fedora RPM signing key fingerprint the repos verify against (task_2146).
_rpmkey="/usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-${_fver}-x86_64"
if [[ -r "$_rpmkey" ]] && command -v gpg >/dev/null 2>&1; then
    mkdir -p "${MIOS_SBOM_DIR:-artifacts/sbom}"
    gpg --show-keys --with-colons "$_rpmkey" 2>/dev/null | awk -F: '/^fpr/{print $10}' \
        > "${MIOS_SBOM_DIR:-artifacts/sbom}/rpm-gpg-fingerprint-fedora-${_fver}.txt" || true
fi

if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    # distro-sync would replace locally built packages (the patched compositor) with the repository
    # release, and new driver userspace would not match the running kernel's module. A live host
    # takes upgrades through its own update path.
    mios_skip "installed packages are not upgraded on a live host"
else
    mios_step "Phase 1: pre-upgrade core systemd/filesystem"
    $DNF_BIN "${DNF_SETOPT[@]}" upgrade -y --allowerasing --skip-unavailable \
        dnf rpm fedora-release fedora-repos filesystem systemd glibc dbus-broker 2>&1 || {
        mios_warn "Dnf upgrade of systemd/glibc/dbus-broker/filesystem returned non-zero; continuing"
    }

    _THIRD_PARTY_EXCLUDES="shim-*,kernel*,tailscale*,crowdsec*,crowdsec-firewall-bouncer*"

    mios_step "Phase 2: distro-upgrade and userspace alignment"
    $DNF_BIN "${DNF_SETOPT[@]}" \
        --setopt=excludepkgs="${_THIRD_PARTY_EXCLUDES}" \
        upgrade --refresh -y --skip-unavailable || {
        mios_warn "Upgrade"
    }
    _dsync_ok=0
    for _attempt in 1 2; do
        if $DNF_BIN "${DNF_SETOPT[@]}" \
                --setopt=excludepkgs="${_THIRD_PARTY_EXCLUDES}" \
                distro-sync -y --allowerasing --skip-unavailable; then
            _dsync_ok=1; break
        fi
        mios_warn "Distro-sync attempt $_attempt failed"
        $DNF_BIN clean metadata 2>/dev/null || true
    done
    if [[ $_dsync_ok -eq 0 ]]; then
        mios_warn "Distro-sync failed after 2 attempts"
        mios_log "Continuing; individual package installs will use available repos"
    fi
fi

$DNF_BIN clean metadata 2>/dev/null || true

mios_log "Query installed versions of systemd glibc dbus-broker filesystem via rpm -q"
rpm -q systemd glibc dbus-broker filesystem || true

# Every image profile includes repos; the virt phase does not run in core.
# Install selected build and service dependencies before native-build (phase
# 55). Core also omits the browser-bake phase that otherwise installs ai.
mios_log "Install selected MiOS self-development dependencies"
for _build_section in containers build-toolchain self-build devcontainer ai utils; do
    install_packages_strict "$_build_section"
done
