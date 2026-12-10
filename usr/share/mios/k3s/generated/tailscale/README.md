<!-- AI-hint: Where the Tailscale Kubernetes operator front-door manifests (HelmChart, HA ProxyGroup, per-name Ingress/Service) rendered from [k3s.tailscale_operator] land, and why the folder holds no .yaml while the operator is off. -->

# Tailscale front doors for K3s (generated)

`mios-k3s-tailscale-frontdoors` writes this folder from `[k3s.tailscale_operator]` in `mios.toml` (ADR-0031 decision 4). Do not edit the `.yaml` files by hand.

| File | What |
|---|---|
| `mios-tailscale-operator.yaml` | The Tailscale Kubernetes operator chart, as a k3s `HelmChart` |
| `mios-tailscale-proxygroup.yaml` | One HA `ProxyGroup` of type `ingress` that publishes every name below |
| `mios-tailscale-svc-<name>.yaml` | The `svc:<name>` front door: an `Ingress` (HTTPS) or a `LoadBalancer` `Service` (L3) |

While `[k3s.tailscale_operator].enabled = false` the folder holds no `.yaml`: K3s applies every `.yaml` under its manifests folder, subfolders included.

A name has one publisher. A name the operator publishes must have `[tailscale.services.<name>].enabled = false`, so that `tailscale serve` on the nodes does not publish it too. The tool refuses anything else.

The OAuth client never goes in `mios.toml`. Put `client_id` and `client_secret` in the folder that `oauth_secret_dir` names, with mode 0600, on every node that may run the operator.

Check for drift with `mios-k3s-tailscale-frontdoors --check`.
