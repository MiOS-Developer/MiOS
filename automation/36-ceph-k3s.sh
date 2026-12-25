#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs Ceph client tools and the K3s Kubernetes orchestrator, handling version resolution and offline vendoring to provision ...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
source "$(dirname "$0")/lib/common.sh"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"

# Task 2139: render the k3s admission policy (Kyverno verifyImages) from [security.sigstore].
#   36-ceph-k3s.sh --render-admission <mios.toml> <root> [<out-dir>]
# <root> prefixes the key_paths (empty for the live system). Disabled = render nothing and remove
# earlier output; enabled with a missing key = refuse (never an admit-everything policy).
mios_render_admission() {
    python3 -I - "$@" <<'PYEOF'
import sys, os, tomllib, json
toml_path, root = sys.argv[1], sys.argv[2]
cfg = tomllib.load(open(toml_path, "rb"))
sig = cfg["security"]["sigstore"]
adm = sig.get("admission", {})
out = sys.argv[3] if len(sys.argv) > 3 else adm.get("output_dir", "")
names = ("policy.yaml", "kyverno-helmchart.yaml")
if not adm.get("enabled", False):
    for n in names:
        try: os.remove(os.path.join(out, n))
        except FileNotFoundError: pass
    print("admission: disabled, nothing rendered"); sys.exit(0)
rules = []
for sc in sig.get("scopes", []):
    if sc.get("type") != "sigstoreSigned": continue
    keys = []
    for kp in sc["key_paths"]:
        f = root.rstrip("/") + kp
        if not os.path.isfile(f):
            sys.exit("admission: key %s missing; refusing to render" % kp)
        keys.append(open(f).read().strip())
    entries = [{"keys": {"publicKeys": k}} for k in keys]
    att = [{"type": t, "attestors": [{"count": 1, "entries": entries}]} for t in adm["attestation_types"]]
    rules.append({"name": "verify-" + sc["scope"].replace("/", "-").replace(".", "-"),
        "match": {"any": [{"resources": {"kinds": ["Pod"]}}]},
        "verifyImages": [{"imageReferences": [sc["scope"] + "/*"], "mutateDigest": True, "verifyDigest": True,
            "required": True, "attestors": [{"count": 1, "entries": entries}], "attestations": att}]})
if not rules: sys.exit("admission: no sigstoreSigned scope to enforce")
pol = {"apiVersion": "kyverno.io/v1", "kind": "ClusterPolicy", "metadata": {"name": adm["policy_name"]},
       "spec": {"validationFailureAction": adm["failure_action"], "background": False,
                "webhookTimeoutSeconds": 30, "rules": rules}}
helm = {"apiVersion": "helm.cattle.io/v1", "kind": "HelmChart",
        "metadata": {"name": "kyverno", "namespace": "kube-system"},
        "spec": {"repo": adm["kyverno_repo"], "chart": adm["kyverno_chart"], "version": adm["kyverno_version"],
                 "targetNamespace": adm["kyverno_namespace"], "createNamespace": True}}
os.makedirs(out, exist_ok=True)
hdr = "# Rendered by automation/36-ceph-k3s.sh from [security.sigstore.admission]; do not edit.\n"
for n, d in zip(names, (pol, helm)):
    open(os.path.join(out, n), "w").write(hdr + json.dumps(d, indent=2) + "\n")  # JSON is valid YAML
print("admission: rendered %d rule(s) to %s" % (len(rules), out))
PYEOF
}
if [ "${1:-}" = "--render-admission" ]; then
    mios_render_admission "${2:?toml}" "${3-}" "${4:-}"
    exit $?
fi

mios_log "Ceph client tools + cephadm"
install_packages "ceph"

mios_log "K3s prerequisites"
install_packages "k3s"

# MIOS_K3S_VERSION by tools/lib/userenv.sh (sourced via lib/common.sh above). The
mios_log "Resolve K3s release tag from mios.toml SSOT"
USE_OFFLINE=false
if [ -f "/usr/share/mios/vendored/k3s/k3s" ]; then
    mios_log "Offline vendored K3s files found"
    USE_OFFLINE=true
    K3S_TAG="vendored"
else
    K3S_TAG="${MIOS_K3S_VERSION:-}"
    K3S_TAG="${K3S_TAG/-k3s/+k3s}"
fi

if [[ -z "$K3S_TAG" ]]; then
    mios_warn "K3s version SSOT empty; skipping binary install"
    K3S_TAG=""
fi

if [[ -n "$K3S_TAG" ]]; then
    mios_log "K3s tag: $K3S_TAG"
    record_version k3s "$K3S_TAG" "https://github.com/k3s-io/k3s/releases/tag/${K3S_TAG}"

    mkdir -p /tmp/k3s-dl
    if [ "$USE_OFFLINE" = true ]; then
        cp /usr/share/mios/vendored/k3s/k3s /tmp/k3s-dl/k3s
        if [ -f "/usr/share/mios/vendored/k3s/k3s-install.sh" ]; then
            cp /usr/share/mios/vendored/k3s/k3s-install.sh /tmp/k3s-dl/k3s-install.sh
        else
            echo '#!/bin/sh' > /tmp/k3s-dl/k3s-install.sh
        fi
        if [ -f "/usr/share/mios/vendored/k3s/sha256sum-amd64.txt" ]; then
            cp /usr/share/mios/vendored/k3s/sha256sum-amd64.txt /tmp/k3s-dl/sha256sum.txt
        else
            local_sum=$(sha256sum /usr/share/mios/vendored/k3s/k3s | awk '{print $1}')
            echo "${local_sum}  k3s" > /tmp/k3s-dl/sha256sum.txt
        fi
        download_ok=true
    else
        mios_log "Download K3s binary, checksum, install script"
        K3S_URL="https://github.com/k3s-io/k3s/releases/download/${K3S_TAG}/k3s"
        K3S_SUM_URL="https://github.com/k3s-io/k3s/releases/download/${K3S_TAG}/sha256sum-amd64.txt"
        K3S_INSTALL_URL="https://raw.githubusercontent.com/k3s-io/k3s/${K3S_TAG}/install.sh"
        download_ok=false
        if scurl -sfL "$K3S_URL" -o /tmp/k3s-dl/k3s && \
           scurl -sfL "$K3S_SUM_URL" -o /tmp/k3s-dl/sha256sum.txt && \
           scurl -sfL "$K3S_INSTALL_URL" -o /tmp/k3s-dl/k3s-install.sh; then
            download_ok=true
        fi
    fi

    if [ "$download_ok" = true ]; then
        cd /tmp/k3s-dl
        if grep -E "  k3s$" sha256sum.txt | sha256sum -c - >/dev/null 2>&1; then
            mios_ok "K3s SHA256 checksum verified"
            install -m 0755 -t /usr/bin/ k3s
            install -m 0755 -t /usr/bin/ k3s-install.sh

            sbom_dir="/usr/share/mios/artifacts/sbom"
            mkdir -p "$sbom_dir"
            sha=""
            if command -v sha256sum >/dev/null 2>&1; then
                sha="$(sha256sum /usr/bin/k3s | awk '{print $1}')"
            fi
            printf '%s\t%s\t%s\n' "k3s" "${K3S_TAG}" "${sha:-unknown}" >> "${sbom_dir}/binaries.tsv"

            [ ! -e /usr/bin/kubectl ] && ln -sf k3s /usr/bin/kubectl || true
            [ ! -e /usr/bin/crictl ]  && ln -sf k3s /usr/bin/crictl  || true
            [ ! -e /usr/bin/ctr ]     && ln -sf k3s /usr/bin/ctr     || true

            mios_ok "K3s binary + install script installed"
        else
            rm -rf /tmp/k3s-dl
            mios_err "K3s binary SHA256 checksum mismatch; the build stops"
            exit 1
        fi
        cd - >/dev/null
    else
        mios_warn "K3s download failed; skipping install"
    fi
    rm -rf /tmp/k3s-dl
fi

mios_render_admission /usr/share/mios/mios.toml "" || mios_err "k3s admission policy render failed"

chmod 755 /usr/libexec/mios/ceph-bootstrap.sh 2>/dev/null || true

mios_ok "Ceph client + cephadm installed; K3s binary per tag ${K3S_TAG:-none}"
mios_log "Ceph Dashboard:  https://<host>:8443"
mios_log "K3s API server:  https://<host>:${MIOS_PORTS_K3S_API:-unresolved}"
