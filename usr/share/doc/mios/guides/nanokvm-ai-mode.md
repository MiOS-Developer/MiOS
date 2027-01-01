<!-- AI-hint: How a NanoKVM's AI Mode panel is driven from the MiOS SSOT: the [nanokvm] tables, what mios-nanokvm-render renders into /etc/mios/nanokvm-ai.json on the device (endpoints, models, design-language geometry, glass, motion, Portal links), the hard rule that AI Mode never opens or switches the KVM video stream (frames come from the device's built-in MCP screenshot tool), and how the Portal shows NanoKVM devices.
     AI-related: usr/libexec/mios/mios-nanokvm-render, usr/share/mios/mios.toml [nanokvm] [nanokvm.ai_mode] [nanokvm.ai_mode.layout], src/mios-rs/mios-runtime/src/port/mios_nanokvm_render.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py -->
# NanoKVM AI Mode

A NanoKVM is a MiOS Node of role "device": it runs no MiOS image, so MiOS renders
its AI Mode panel's configuration and pushes it.

## Configuration

`mios.toml` holds three tables:

| Table | What it sets |
|---|---|
| `[nanokvm]` | which tailnet devices are NanoKVMs, the ssh user, where the rendered file lands |
| `[nanokvm.ai_mode]` | title, port, auth, the endpoint failover order (`svc:` names and `[ports]` keys), models, limits, whether a vision fallback may stay on the device |
| `[nanokvm.ai_mode.layout]` | the panel arrangement (one floating glass panel over the desktop), its panes, refresh interval and screenshot quality |

Geometry is not set there. `mios-nanokvm-render` takes the bar, inset, gap, radius and
corner curve from the design language (`[theme.shell]`,
`[desktop.hyprland.config.decoration]`), the glass from the same tables plus
`[desktop.portal].surface_opacity_pct`, the open and close motion from
`[desktop.hyprland].animations`, the default size from `[desktop.hyprland.placement]`
and the Portal browser's panel behaviour from `[desktop.portal.gecko.layout]`. The
panel therefore matches every MiOS window and the Portal.

```
mios-nanokvm-render                  # print the rendered JSON
mios-nanokvm-render --out FILE       # write it
mios-nanokvm-render --push           # install it on every [nanokvm].devices host and restart AI Mode
```

Endpoints are built from the tailnet: `svc:` entries become MagicDNS URLs, and each
`[ports]` key yields one URL per online lane host (Blades first, filtered by
`lane_tags`). A NanoKVM has no MagicDNS, so the per-host addresses are what it uses.

## The video stream rule

AI Mode never opens, proxies or switches the KVM's video stream, and never reads the
EDID. Taking frames from the MJPEG stream switches the device's video mode: the
viewer then shows "Another video mode is playing", stutters and goes black. Frames
for the agent and for the panel background come only from the device's built-in MCP
server (`/api/mcp`, tool `screenshot`, about 1 s per 1920x1080 frame), read with the
device's own key on the device. Handing control between the person and the agent
passes input only.

## The Portal

The Portal's Remote desktops page lists each `[nanokvm].devices` host as a device with
two pages: MiOS AI Mode and the NanoKVM viewer. No `miosd` call is made for a device.
`[nanokvm]` is edited on the Settings page under Remote access.
