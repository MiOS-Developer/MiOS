<!-- AI-hint: Chapter 28: Dynamic Network and Firewall Management. Covers managing port firewalls via firewalld command hooks. Explains how ports are dynamically resolved and bound. Documents Tailscale integration with system firewall rules. -->

# Chapter 28: Dynamic Network and Firewall Management

> Part VI: Storage, Network & Web Planes of the [MiOS manual](../manual.md).

This chapter covers the documentation for **Dynamic Network and Firewall Management** under MiOS.

### <a name="28_firewalld_rule_generation"></a>28.Firewalld Rule Generation: Firewalld Rule Generation

> Path Reference: `/usr/share/doc/mios/manual.md#28_firewalld_rule_generation`

#### Overview

Firewall rules isolate host services and control outbound networks.

## Rules
- **Tool**: Configured via firewalld policies.
- **Gating**: `mios-gen egress-firewall` projects the outbound rules from SSOT; its [native implementation](../../../../../tools/native/mios-gen/src/main.rs) supports off, audit and enforce modes.
- **Logs**: Blocked network events are logged in system journals.

## Service ports are tailnet only
- **What opens**: every `[firewall].open_ports` key (SSH, Cockpit, Open WebUI, Guacamole and the rest) opens as the firewalld service `mios-services`, from the tailnet alone: the zone that holds `tailscale0`, or rich rules for `[remote.rdp].tailscale_cidrs`.
- **WSL guest**: MiOS-DEV also admits the Windows host's portproxy address; the Windows side scopes that proxy to the tailnet (`[firewall.windows].tailnet_only`).
- **Scrubbed**: a plain opening of any of those ports, in any zone, is removed at every boot (`mios-firewall-ports.service`).
- **DNS**: `[ports].adguard_dns` stays open on the default zone, because the Blade resolves for its own LAN clients.
- **Break-glass**: while Tailscale is down, reach a Blade through its console (NanoKVM or a local keyboard and display). No LAN exception is opened for SSH.

## Container isolation
- **What it checks**: which MiOS ports each containerised service may reach on its own machine (`[network.firewall.container_matrix]`). The MiOS pods share the host network, so the kernel tells services apart by their systemd cgroup: each listed container's unit fills an nftables set (`NFTSet=`) when it starts.
- **Modes**: `observe` (shipped) logs a connection the matrix does not allow and blocks nothing; `enforce` refuses it; `off` removes the rules. `mios-firewall.service` loads them at boot.
- **Never touched**: k3s, the Forgejo runner, the Portal, agent-pipe, forwarded traffic and every program that is not a listed container.
- **Before enforcing**: run in `observe`, then read `journalctl -k -g mios-isolation` and `miosd security status`. A line there is either a missing row or a service reaching where it should not.

## What is really in force
`miosd security status` measures each security feature on the running machine: boot chain, image signature, attestation, container isolation, the settings watch, graphics memory and the security services. `mios-security-report.timer` writes it to `/run/mios/security.json` every hour, after attaching the services that run to the isolation rules: container files on a machine that was not installed from an image may predate the rules, and then systemd does not attach them. `miosd security config-watch report` names the program and the person behind each change to the MiOS settings files. `Off` with "not possible here" means the machine cannot do it: the WSL kernel has no nftables socket match, so container isolation cannot run there, and it refuses audit rules.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="28_dynamic_port_allocation"></a>28.Dynamic Port Allocation: Dynamic Port Allocation

> Path Reference: `/usr/share/doc/mios/manual.md#28_dynamic_port_allocation`

#### Overview

Ports are allocated dynamically during build and boot phases.

## Allocation
- **Script**: Handled by [35-render-ports.sh](automation/35-render-ports.sh).
- **Mappings**: Maps host interfaces to container ports.
- **Validation**: Enforces unique allocations to prevent startup collisions.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="28_vpn_and_tailscale_routing"></a>28.VPN and Tailscale Routing: VPN and Tailscale Routing

> Path Reference: `/usr/share/doc/mios/manual.md#28_vpn_and_tailscale_routing`

#### Overview

VPN integrations secure communication across network devices.

## Settings
- **Interface**: Uses Tailscale virtual adapters.
- **Routing**: Resolves local addresses through private tunnels.
- **Firewall**: Integrates VPN paths with local rules.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.
