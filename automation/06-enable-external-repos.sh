#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Enables external DNF repositories (Terra, Kubernetes, CrowdSec) for MiOS by fetching .repo files into...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh"

REPO_DIR=/etc/yum.repos.d
_fver="${MIOS_VERSIONS_FEDORA:?mios.toml [versions].fedora is unset}"

try_fetch() {
    local url="$1" out="$2" label="$3"
    if scurl -fsSL --connect-timeout 20 --max-time 60 "$url" -o "$out" 2>/dev/null; then
        return 0
    fi
    mios_warn "${label}: fetch failed"
    rm -f "$out"
    return 1
}

if [[ ! -f "${REPO_DIR}/terra.repo" ]]; then
    mios_log "Enabling Terra repo"
    if [[ "${MIOS_ONLINE_BUILD:-0}" == "1" ]] || [[ ! -f "/usr/share/mios/repos/terra.repo" ]]; then
        try_fetch "${MIOS_URL_TERRA_REPO:-https://github.com/terrapkg/subatomic-repos/raw/main/terra.repo}" \
                  "${REPO_DIR}/terra.repo" "Terra repo" || true
    else
        mios_log "Using vendored Terra repo"
        cp "/usr/share/mios/repos/terra.repo" "${REPO_DIR}/terra.repo"
    fi
else
    mios_skip "Terra repo already present"
fi

# MIOS_DESKTOP_FLATPAKS / the Flatpak install path, never from an RPM repo. The

if [[ ! -f "${REPO_DIR}/kubernetes.repo" ]]; then
    # Kubernetes repo minor FLOATS from the k3s image-tag SSOT ([image.sidecars].k3s ->
    # MIOS_K3S_VERSION / MIOS_K3S_IMAGE): rancher/k3s v1.36.2-k3s1 -> k8s stable v1.36, kept
    # coordinated so a k3s bump cascades here automatically (no stale hardcoded minor).
    _k8s_src="${MIOS_K3S_VERSION:-${MIOS_K3S_IMAGE:-v1.36.2}}"
    _k8s_minor="$(printf '%s' "$_k8s_src" | grep -oE 'v?[0-9]+\.[0-9]+' | head -1 | tr -d 'v' || true)"
    _k8s_minor="${_k8s_minor:-1.36}"
    mios_log "Enabling Kubernetes stable v${_k8s_minor} repo (floated from k3s SSOT)"
    cat > "${REPO_DIR}/kubernetes.repo" <<EOF
[kubernetes]
name=Kubernetes
baseurl=https://pkgs.k8s.io/core:/stable:/v${_k8s_minor}/rpm/
enabled=1
gpgcheck=1
gpgkey=https://pkgs.k8s.io/core:/stable:/v${_k8s_minor}/rpm/repodata/repomd.xml.key
repo_gpgcheck=1
exclude=kubelet kubeadm cri-tools kubernetes-cni
EOF
else
    mios_skip "Kubernetes repo already present"
fi

# COPR never signs its repo metadata, so the [security.rpm] gate below refuses it. The base
# image leaves its own COPR repo files behind switched off; drop each one no section enables.
prune_disabled_coprs() {
    local dir="$1" f
    for f in "$dir"/_copr:*.repo; do
        [[ -f "$f" ]] || continue
        if grep -q '^enabled=0' "$f" && ! grep -qE '^enabled=(1|true|yes)' "$f"; then
            mios_log "Removing switched-off COPR repo ${f##*/}"
            rm -f "$f"
        fi
    done
}
prune_disabled_coprs "$REPO_DIR"

# Project required dependency repositories natively, without a COPR plugin.
_resolver="${MIOS_RESOLVER_BIN:-/usr/bin/mios-resolver}"
[[ -x "$_resolver" ]] || _resolver=/usr/libexec/mios/mios-resolver
_repo_tmp="$(mktemp "${REPO_DIR}/.mios-external.XXXXXX")"
if ! "$_resolver" --emit=repos > "$_repo_tmp"; then
    rm -f "$_repo_tmp"
    die "Native external repository projection failed"
fi
chmod 0644 "$_repo_tmp"
mv -f "$_repo_tmp" "${REPO_DIR}/mios-external.repo"

if [[ ! -f "${REPO_DIR}/tailscale.repo" ]]; then
    mios_log "Enabling Tailscale official repo"
    try_fetch "${MIOS_URL_TAILSCALE_REPO:-https://pkgs.tailscale.com/stable/fedora/tailscale.repo}" \
              "${REPO_DIR}/tailscale.repo" "Tailscale repo" || true
else
    mios_skip "Tailscale repo already present"
fi

if [[ ! -f "${REPO_DIR}/crowdsec.repo" ]]; then
    mios_log "Enabling CrowdSec repo"
    _fver="${MIOS_VERSIONS_FEDORA:?mios.toml [versions].fedora is unset}"
    try_fetch "${MIOS_URL_CROWDSEC_REPO:-https://packagecloud.io/crowdsec/crowdsec/config_file.repo?os=fedora&dist=${_fver}&source=script}" \
              "${REPO_DIR}/crowdsec.repo" "CrowdSec repo" || true
else
    mios_skip "CrowdSec repo already present"
fi

# RPM signature policy gate ([security.rpm], task_2146): no repo file may set gpgcheck=0 (or
# repo_gpgcheck=0) outside the SSOT allowlist. Warn-only until [security.rpm].enforce = true.
rpm_gpg_gate() {
    local repo_dir="${1:-$REPO_DIR}" here root toml
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"; root="$here/.."
    toml="${MIOS_SSOT_TOML:-}"
    if [[ -z "$toml" ]]; then
        for toml in "$HOME/.config/mios/mios.toml" /etc/mios/mios.toml /usr/share/mios/mios.toml "$root/usr/share/mios/mios.toml"; do
            [[ -r "$toml" ]] && grep -q '^\[security\.rpm\]' "$toml" && break
            toml=""
        done
    fi
    [[ -n "$toml" ]] || { mios_warn "rpm_gpg_gate: no mios.toml carries [security.rpm]; skipped"; return 0; }
    python3 -I - "$toml" "$repo_dir" "${MIOS_RPM_GPG_ENFORCE:-}" <<'PY'
import configparser, glob, os, sys, tomllib
toml, d, force = sys.argv[1:4]
pol = tomllib.load(open(toml, "rb")).get("security", {}).get("rpm", {})
if not pol.get("require_gpgcheck", True):
    sys.exit(0)
def allowed(rid, lst):
    return any(rid == a or (a.endswith("-") and rid.startswith(a)) for a in lst)
bad = []
for f in sorted(glob.glob(os.path.join(d, "*.repo"))):
    cp = configparser.RawConfigParser(strict=False, interpolation=None)
    try:
        cp.read(f)
    except configparser.Error:
        continue
    for rid in cp.sections():
        for key, lst in (("gpgcheck", pol.get("gpgcheck_allow", [])),
                         ("repo_gpgcheck", pol.get("repo_gpgcheck_allow", []))):
            if cp.get(rid, key, fallback="").strip() == "0" and not allowed(rid, lst):
                bad.append(f"{os.path.basename(f)}[{rid}] {key}=0")
enforce = pol.get("enforce", False) or force == "1"
for b in bad:
    print(("ERROR" if enforce else "WARN") + ": rpm-gpg policy violation: " + b)
sys.exit(1 if bad and enforce else 0)
PY
}
rpm_gpg_gate "$REPO_DIR" || die "RPM GPG policy ([security.rpm]) violated"

mios_log "External repos enabled; refreshing metadata"
if ! $DNF_BIN "${DNF_SETOPT[@]}" makecache -y 2>&1 | tail -20; then
    die "Dnf metadata refresh failed for the selected repositories"
fi

mios_log "Installing CrowdSec packages"
$DNF_BIN "${DNF_SETOPT[@]}" install -y --skip-unavailable crowdsec crowdsec-firewall-bouncer-nftables 2>&1 || mios_warn "CrowdSec packages install deferred"

mios_ok "External repos enabled"
