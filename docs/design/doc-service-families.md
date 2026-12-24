<!-- AI-hint: Design for minimal Fedora service families: isolated units, auth, and versioned OCI/RPM sources. Not a single privileged mega-container. -->
# Design: minimal Fedora service families

Status: source contract with tests. Runtime units stay as they are.

MiOS keeps Fedora host services and Quadlets as separate fault domains. A family is a
declaration of related members, their authentication boundary, and their versioned
source (RPM unit or OCI image). Families are not a license to pack every daemon into
one privileged container.

## Families

| Family | Isolation | Auth | Source |
|---|---|---|---|
| identity | login database Quadlet plus host account units | shared login database | OCI `mios-login-db` and RPM units |
| dns | AdGuard Quadlet | host DNS, not the login DB | OCI image pin |
| mesh | Headscale Quadlet and tailscaled | mesh membership | OCI / RPM |
| storage | RADOS gateway Quadlet | Ceph credentials stay with storage | OCI |
| cluster | k3s Quadlet or host `k3s.service` | cluster token | OCI / RPM |
| remote-desktop | Guacamole and guacd Quadlets | Portal / Guacamole auth | OCI |
| datastore | pgvector Quadlet | database roles | OCI |
| inference | llm-light Quadlet | local endpoint | OCI |
| forge | Forgejo and runner Quadlets | Forgejo auth; runner stays separate | OCI |

k3s remains the only cluster substrate that is privileged for CNI and kubelet mounts.
AdGuard, pgvector, Guacamole and the login database stay distinct containers even when
a pod groups start order.

## Invariants

1. Each member belongs to one family.
2. Privileged members already appear on `[security.privileged_quadlets].root`.
3. A family never sets privilege to `all-privileged`.
4. Identity and cluster never share a member.
5. Datastore is not the k3s container.
6. Every Quadlet member names an `Image`.

Gate: `tests/test-service-families.py`.
