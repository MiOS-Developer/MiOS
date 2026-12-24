# AI-hint: Minimal Fedora service families: each daemon stays its own unit or Quadlet, with auth, fault isolation, and versioned OCI/RPM sources.
# AI-related: usr/share/mios/mios.toml [services.families], [security.privileged_quadlets], [pods]
# AI-functions: load, problems
"""Service-family contract. Families group related units; they never collapse every daemon into one privileged container."""

from __future__ import annotations

PRIVILEGED_HINTS = ("--privileged", "Privileged=true")


def load(merged):
    table = ((merged.get("services") or {}).get("families")
             if isinstance(merged, dict) else None)
    if not isinstance(table, dict) or not table:
        raise ValueError("services.families missing")
    families = {}
    for name, spec in table.items():
        if name in ("doc",) or not isinstance(spec, dict):
            continue
        members = spec.get("members")
        if not isinstance(members, list) or not members:
            raise ValueError(f"{name}: members required")
        families[name] = {
            "members": [str(m) for m in members],
            "isolation": str(spec.get("isolation") or ""),
            "auth": str(spec.get("auth") or ""),
            "privilege": str(spec.get("privilege") or ""),
            "source": str(spec.get("source") or ""),
        }
    if not families:
        raise ValueError("services.families has no families")
    return families


def _container(merged, member):
    containers = merged.get("containers") or {}
    key = member[:-10] if member.endswith(".container") else member
    spec = containers.get(key) or containers.get(member)
    if isinstance(spec, dict) and isinstance(spec.get("Container"), dict):
        return spec["Container"]
    return None


def problems(merged):
    """Return contract violations. Empty list means the SSOT still isolates families."""
    bad = []
    families = load(merged)
    seen = {}
    privileged = set((merged.get("security") or {}).get("privileged_quadlets", {}).get("root") or [])
    pods = merged.get("pods") or {}
    all_members = []
    for name, spec in families.items():
        if not spec["isolation"] or not spec["auth"] or not spec["source"]:
            bad.append(f"{name}: isolation, auth and source are required")
        if spec["privilege"] == "all-privileged":
            bad.append(f"{name}: family privilege must not mark every daemon privileged")
        for member in spec["members"]:
            all_members.append(member)
            if member in seen:
                bad.append(f"{member}: listed in {seen[member]} and {name}")
            seen[member] = name
            container = _container(merged, member)
            if container is None:
                continue
            image = container.get("Image")
            if not isinstance(image, str) or not image:
                bad.append(f"{member}: missing versioned OCI Image")
            args = " ".join(str(container.get(k, "")) for k in ("PodmanArgs", "Privileged"))
            unit = member if member.endswith(".container") else member + ".container"
            if any(h in args for h in PRIVILEGED_HINTS) and unit not in privileged:
                bad.append(f"{member}: privileged without roster")
    if len(all_members) != len(set(all_members)):
        bad.append("a member is shared across families")
    # Pods may order start-up; they must not become one privileged container for every family.
    for pod_name, pod in pods.items():
        if not isinstance(pod, dict):
            continue
        members = [str(m) for m in (pod.get("members") or [])]
        if len(members) == 1 and members[0] in ("mios-all", "mios-system-all"):
            bad.append(f"{pod_name}: one container must not own every family")
    cluster = families.get("cluster", {}).get("members") or []
    identity = families.get("identity", {}).get("members") or []
    if set(cluster) & set(identity):
        bad.append("cluster and identity families share a member")
    datastore = families.get("datastore", {}).get("members") or []
    if any("k3s" in m for m in datastore):
        bad.append("datastore family must not be the k3s container")
    return bad
