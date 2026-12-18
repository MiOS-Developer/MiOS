#!/bin/bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Runs Syft to generate CycloneDX + SPDX SBOM manifests into ${MIOS_USR_DIR}/artifacts/sbom.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -uo pipefail   # deliberately NOT -e

# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/packages.sh" 2>/dev/null || true
source "$(dirname "$0")/lib/common.sh"   2>/dev/null || true

mios_log "SBOM generation"

# MIOS_USR_DIR may be unset in some build contexts -> default it (was an unbound
ARTIFACT_DIR="${MIOS_USR_DIR:-/usr/share/mios}/artifacts/sbom"
if ! mkdir -p "$ARTIFACT_DIR"; then
    mios_warn "Cannot create $ARTIFACT_DIR"
    exit 0
fi

if ! command -v syft &>/dev/null; then
    # Fedora ships no syft RPM. Install the newest release from the upstream tarball,
    # proven by that release's own checksums file ([security.toolchain.syft]); no
    # installer script is ever piped to a shell. Failure here is non-fatal (SBOM skipped).
    mios_log "Syft not found; checksum-verified release install"
    _here_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    _toml_get="${MIOS_TOML_GET:-$_here_root/usr/libexec/mios/mios-toml-get}"
    _tc() { MIOS_TOML_ROOT="$_here_root" "$_toml_get" --vendor security.toolchain.syft "$1" "" 2>/dev/null; }
    (
        # Run under `||` below, so set -e is inert in here: every step is chained with `|| exit`.
        # shellcheck source=automation/lib/upstream-latest.sh
        source "$(dirname "$0")/lib/upstream-latest.sh" || exit 1
        url="$(_tc release_url)"; re="$(_tc tag_re)"; asset="$(_tc asset)"; sums="$(_tc checksums)"
        [[ -n "$url" && -n "$re" && -n "$asset" && -n "$sums" ]] || { mios_err "SSOT [security.toolchain.syft] incomplete"; exit 1; }
        case "$(uname -m)" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac
        tag="$(mios_latest_git_tag_matching "${url%/releases/download*}.git" "$re")" || exit 1
        asset="${asset//\{arch\}/$arch}"; asset="${asset//\{tag\}/$tag}"; asset="${asset//\{bare\}/${tag#v}}"
        sums="${sums//\{tag\}/$tag}"; sums="${sums//\{bare\}/${tag#v}}"
        tmp="$(mktemp -d)" || exit 1; trap 'rm -rf -- "$tmp"' EXIT
        scurl -fsSL "${url}/${tag}/${sums}" -o "$tmp/sums" || exit 1
        sha="$(mios_sha256_from_sums "$tmp/sums" "$asset")" || exit 1
        mios_fetch_verified "${url}/${tag}/${asset}" "$tmp/$asset" "$sha" "syft ${tag}" || exit $?
        tar -xzf "$tmp/$asset" -C "$tmp" syft || exit 1
        install -D -m 0755 "$tmp/syft" /usr/local/bin/syft || exit 1
        mios_record_resolved syft "$tag" "https://github.com/anchore/syft/releases/tag/${tag}" "$sha"
    ) || { _rc=$?; [ "$_rc" -eq 3 ] && exit 3; mios_warn "Syft install failed (fetch error)"; }
fi
if ! command -v syft &>/dev/null; then
    mios_warn "Syft unavailable"
    exit 0
fi

VERSION="$(cat /ctx/VERSION 2>/dev/null || true)"
if [ -z "$VERSION" ]; then
    VERSION="$(grep -m1 -E '^[[:space:]]*mios_version' "${MIOS_TOML:-/ctx/usr/share/mios/mios.toml}" 2>/dev/null \
        | sed -E 's/[^"]*"([^"]*)".*/\1/' 2>/dev/null || true)"
fi
VERSION="${VERSION:-unknown}"

mios_log "Scanning root filesystem with syft"

# One scan, every format: a scan of / takes ~12 min of bake. 92-export-sbom.sh
# exports the SPDX JSON cache below rather than rescanning, and
# 91-strip-build-toolchain.sh deletes that cache when it changes the tree.
SBOM_SCAN_CACHE=/tmp/mios-sbom-scan.spdx.json
rm -f "$SBOM_SCAN_CACHE"
syft scan dir:/ --source-name mios --source-version "${VERSION}" \
    --output "cyclonedx-json=${ARTIFACT_DIR}/mios-sbom-${VERSION}.cyclonedx.json" \
    --output "spdx-tag-value=${ARTIFACT_DIR}/mios-sbom-${VERSION}.spdx.txt" \
    --output "spdx-json=${SBOM_SCAN_CACHE}" \
    --exclude "./ctx/**" --exclude "./var/cache/**" \
    || { rm -f "$SBOM_SCAN_CACHE"; mios_warn "SBOM generation failed"; }

mios_log "SBOM artifacts in ${ARTIFACT_DIR}:"
ls -lh "$ARTIFACT_DIR" 2>/dev/null || true

mios_ok "Done"
exit 0
