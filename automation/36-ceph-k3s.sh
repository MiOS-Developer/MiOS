#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs the Ceph client tools and native K3s: the newest patch of the [versions].k3s channel, resolved at build time from the K3s channel server and installed only after its sha256 matches the release checksum file.
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "$0")/lib/common.sh"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"

mios_log "Ceph client tools + cephadm"
install_packages "ceph"

mios_log "K3s prerequisites"
install_packages "k3s"

# K3s runs natively (mios-k3s.service, ADR-0032 D1). [versions].k3s is a minor channel such as
# v1.36: the newest patch of that channel is resolved here, at build time, from the K3s channel
# server ([k3s].channel_url), downloaded from the release ([k3s].download_url) and installed only
# when its sha256 matches the release's checksum file. kubectl, crictl and ctr point at it.
mios_log "Resolve the newest K3s patch of channel ${MIOS_VERSIONS_K3S:-<unset>}"
K3S_TAG=""
case "$(uname -m)" in
    x86_64)  K3S_ASSET="k3s";       K3S_SUMS="sha256sum-amd64.txt" ;;
    aarch64) K3S_ASSET="k3s-arm64"; K3S_SUMS="sha256sum-arm64.txt" ;;
    *)       K3S_ASSET="";          K3S_SUMS="" ;;
esac
if [[ -z "${MIOS_VERSIONS_K3S:-}" || -z "${MIOS_K3S_CHANNEL_URL:-}" || -z "${MIOS_K3S_DOWNLOAD_URL:-}" || -z "$K3S_ASSET" ]]; then
    mios_warn "K3s channel, release address or architecture unknown; K3s is not installed"
else
    # The channel answers with a redirect to the release page of its newest patch.
    _k3s_release="$(scurl -sS -o /dev/null -w '%{redirect_url}' "${MIOS_K3S_CHANNEL_URL}/${MIOS_VERSIONS_K3S}" || true)"
    K3S_TAG="${_k3s_release##*/}"
    if [[ ! "$K3S_TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+\+k3s[0-9]+$ || "$K3S_TAG" != "${MIOS_VERSIONS_K3S}".* ]]; then
        mios_warn "K3s channel ${MIOS_VERSIONS_K3S} answered '${_k3s_release}'; K3s is not installed"
        K3S_TAG=""
    fi
fi

if [[ -n "$K3S_TAG" ]]; then
    mios_log "K3s ${K3S_TAG}"
    record_version k3s "$K3S_TAG" "$_k3s_release"
    _k3s_dl="$(mktemp -d)"
    _k3s_url="${MIOS_K3S_DOWNLOAD_URL}/${K3S_TAG//+/%2B}"
    if scurl -sfL "${_k3s_url}/${K3S_ASSET}" -o "${_k3s_dl}/k3s" && \
       scurl -sfL "${_k3s_url}/${K3S_SUMS}" -o "${_k3s_dl}/sha256sum.txt"; then
        _k3s_want="$(awk -v a="$K3S_ASSET" '$2 == a {print $1}' "${_k3s_dl}/sha256sum.txt")"
        _k3s_have="$(sha256sum "${_k3s_dl}/k3s" | awk '{print $1}')"
        if [[ -n "$_k3s_want" && "$_k3s_want" == "$_k3s_have" ]]; then
            mios_ok "K3s ${K3S_TAG} sha256 verified"
            install -m 0755 "${_k3s_dl}/k3s" /usr/bin/k3s
            sbom_dir="/usr/share/mios/artifacts/sbom"
            mkdir -p "$sbom_dir"
            printf '%s\t%s\t%s\n' "k3s" "${K3S_TAG}" "${_k3s_have}" >> "${sbom_dir}/binaries.tsv"
            [ ! -e /usr/bin/kubectl ] && ln -sf k3s /usr/bin/kubectl || true
            [ ! -e /usr/bin/crictl ]  && ln -sf k3s /usr/bin/crictl  || true
            [ ! -e /usr/bin/ctr ]     && ln -sf k3s /usr/bin/ctr     || true
            mios_ok "K3s binary installed"
        else
            mios_err "K3s ${K3S_TAG} sha256 does not match its release checksum; not installed"
        fi
    else
        mios_warn "K3s ${K3S_TAG} download failed; not installed"
    fi
    rm -rf "$_k3s_dl"
fi

chmod 755 /usr/libexec/mios/ceph-bootstrap.sh 2>/dev/null || true

mios_ok "Ceph client + cephadm installed; K3s binary per tag ${K3S_TAG:-none}"
mios_log "Ceph Dashboard:  https://<host>:8443"
mios_log "K3s API server:  https://<host>:${MIOS_PORTS_K3S_API:-unresolved}"
