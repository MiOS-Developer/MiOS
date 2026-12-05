#!/bin/bash
# AI-hint: Advisory greenboot check of native K3s (mios-k3s.service, ADR-0032): the unit is active and, on a server, this machine's node is Ready. An agent has no admin kubeconfig and passes once its unit is active. Never triggers a rollback on a machine where K3s is off.
# AI-related: mios-greenboot, mios-k3s.service, /usr/libexec/mios/mios-k3s
set -euo pipefail

TIMEOUT=60
UNIT=mios-k3s.service
KUBECONFIG_FILE=/etc/rancher/k3s/k3s.yaml

if ! systemctl is-enabled --quiet "$UNIT" 2>/dev/null; then
    echo "[mios-greenboot] K3s not enabled on this machine"
    exit 0
fi

deadline=$(( $(date +%s) + TIMEOUT ))
until systemctl is-active --quiet "$UNIT" 2>/dev/null; do
    if [[ $(date +%s) -ge $deadline ]]; then
        echo "[mios-greenboot] WARNING: $UNIT did not become active within ${TIMEOUT}s" >&2
        exit 1
    fi
    sleep 3
done
echo "[mios-greenboot] $UNIT is active"

if [[ ! -r "$KUBECONFIG_FILE" ]]; then
    echo "[mios-greenboot] no admin kubeconfig: this machine is a K3s agent"
    exit 0
fi

# The node name is in the config mios-k3s wrote: node-name: "<tailnet name>".
node="$(sed -n 's/^node-name: "\(.*\)"$/\1/p' /etc/rancher/k3s/config.yaml 2>/dev/null || true)"
if [[ -n "$node" ]] && /usr/bin/k3s kubectl --kubeconfig "$KUBECONFIG_FILE" get node "$node" \
        -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}' 2>/dev/null | grep -qx True; then
    echo "[mios-greenboot] K3s node $node is Ready"
    exit 0
fi
echo "[mios-greenboot] WARNING: K3s node ${node:-?} is not Ready yet" >&2
exit 1
