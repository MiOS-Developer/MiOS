<!-- AI-hint: Chapter 29: Web Management and Configurator UI. Covers configuration editing via the static index HTML form. Details how the UI panel maps active container metrics. Explains TOML serialization and service reload hooks. -->

# Chapter 29: Web Management and Configurator UI

> Part VI: Storage, Network & Web Planes of the [MiOS manual](../manual.md).

This chapter covers the documentation for **Web Management and Configurator UI** under MiOS.

### <a name="29_mios_html_toml_editor"></a>29.Mios HTML TOML Editor: MiOS HTML TOML Editor

> Path Reference: `/usr/share/doc/mios/manual.md#29_mios_html_toml_editor`

#### Overview

The configuration dashboard allows graphical form editing of system parameters.

## Details
- **Where**: Settings in the MiOS Portal. The same page is a file for a machine without one: [mios.html](usr/share/mios/configurator/mios.html).
- **What is on it**: every table and value of `mios.toml`, with its comment as the explanation. `[settings_page]` adds the groups, the start page, words for people, allowed values and ranges.
- **Precedence**: a save writes only what was changed to the person's own file (`~/.config/mios/mios.toml`).
- **Source**: `usr/lib/mios/ts/portal/`; `node usr/lib/mios/ts/portal/bundle.ts` builds both the Portal's `home.js` and the file.

**Without a password:** the login page offers to show a number. The person enters it on a device that is already signed in (the menu with their name, then Devices), or on the machine itself at `http://localhost:<[ports].agent_pipe>/portal/devices`. That device then stays signed in for `[portal].device_ttl`. The same page signs out a lost device. A published default password works on the machine itself only.

Tailscale says which device asks, and the page shows it. It does not let anyone in: the owner's Tailscale login is also on cloud machines, and a machine with a tag belongs to nobody.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="29_host_to_container_portal"></a>29.Host-to-Container Portal: Host-to-Container Portal

> Path Reference: `/usr/share/doc/mios/manual.md#29_host_to_container_portal`

#### Overview

The web panel monitors resource usages and active containers.

## Metrics
- **Resource Monitoring**: Tracks system usage (VRAM, CPU, RAM).
- **Service Management**: Allows quick container restarts.
- **Host View**: Integrates with Cockpit metrics interfaces.

#### One login for MiOS services

The Portal is the login of the other MiOS services. Through the tailnet, every request to the Portal needs it.

A service on the same machine asks the Portal about each of its requests: `GET /portal/session` on `[ports].agent_pipe`.

| Caller | Send | Accepted |
|---|---|---|
| A page under the Portal's own `https` name | its `Cookie` header | the Portal's session |
| A program that uses another address, such as `ai.<tailnet>.ts.net/mcp` | its `Authorization` header and `?host=<that address>` | a token made for that address only. One for `/mcp` does not open `/mcp/computer` |

`200 {"signed_in": true, "user": "..."}` names an enabled PostgreSQL user. Refuse the request on every other answer. Take `host` from configuration, never from the request.

A program gets its token through the MCP authorization flow (OAuth 2.1 with PKCE). It starts at `/.well-known/oauth-authorization-server` on the Portal. The person signs in once and allows each program once. The code works once and for one minute.

Every request from the tailnet asks PostgreSQL. A login and all tokens made under it end when the person logs out, is disabled or gets a new password. A terminal or stream that is already open ends within 5 seconds. When PostgreSQL does not answer, nobody gets in through the tailnet; the login on the machine itself, `http://localhost:<[ports].agent_pipe>`, still works.

**Without a password:** the login page offers to show a number. The person enters it on a device that is already signed in (the menu with their name, then Devices), or on the machine itself at `http://localhost:<[ports].agent_pipe>/portal/devices`. That device then stays signed in for `[portal].device_ttl`. The same page signs out a lost device. A published default password works on the machine itself only.

Tailscale says which device asks, and the page shows it. It does not let anyone in: the owner's Tailscale login is also on cloud machines, and a machine with a tag belongs to nobody.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="29_settings_sync_mechanisms"></a>29.Settings Sync Mechanisms: Settings Sync Mechanisms

> Path Reference: `/usr/share/doc/mios/manual.md#29_settings_sync_mechanisms`

#### Overview

Config settings are synchronized back to target system files on save.

## Mechanisms
- **Sync script**: Syncing handled by Python and PowerShell tools.
- **Update Checks**: Validates configuration integrity before reboot.
- **State Merging**: Merges updates without breaking custom changes.

**Without a password:** the login page offers to show a number. The person enters it on a device that is already signed in (the menu with their name, then Devices), or on the machine itself at `http://localhost:<[ports].agent_pipe>/portal/devices`. That device then stays signed in for `[portal].device_ttl`. The same page signs out a lost device. A published default password works on the machine itself only.

Tailscale says which device asks, and the page shows it. It does not let anyone in: the owner's Tailscale login is also on cloud machines, and a machine with a tag belongs to nobody.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.
