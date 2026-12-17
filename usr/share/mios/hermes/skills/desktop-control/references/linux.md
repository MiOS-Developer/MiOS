<!-- AI-hint: Linux/Wayland reference for the desktop-control Hermes skill: environment-adaptive linux_desktop_* backends, the AT-SPI semantic path and the vision fallback, write-class input verbs, decision tree, worked examples and driving a federated remote desktop over MCP or A2A.
     AI-related: /usr/share/mios/hermes/skills/desktop-control/SKILL.md, /etc/mios/ai/v1/mcp.json, /etc/mios/ai/v1/a2a-peers.json, usr/share/doc/mios/concepts/computer-use-federation.md, mios-computer-use-server, mios-pc-vision, mios-grounding -->

# desktop-control: Linux / Wayland

The `linux_desktop_*` verbs are environment-adaptive: on bare-metal or VM
GNOME/KDE they use the RemoteDesktop and Screenshot portals; on WSLg they
delegate to the Windows-host executor; and when a remote desktop's
`executor_endpoint` is configured they route the operation there.

## Path A: semantic (no vision, no screenshots), preferred

AT-SPI2 exposes every GTK/Qt widget's role, name and on-screen coordinates
without a pixel or a model call.

* "click the Save button" / "where is the OK button":
  `linux_desktop_locate_element query="Save button"` (AT-SPI first, returns
  `{x,y}`), then `linux_desktop_click x=<x> y=<y>`
* "what UI elements match X" / "find the address bar":
  `linux_desktop_find_element_by_name query="address"`
* "what windows are open": `linux_desktop_window_list`

`linux_desktop_locate_element` returns
`{"x":..,"y":..,"confidence":0.99,"source":"atspi"}` when the tree has the
element: deterministic, instant and offline.

## Path B: vision (screenshot to coordinates), fallback

Only when AT-SPI returns nothing (Chromium/Electron without accessibility,
canvas apps, custom-rendered UIs). `linux_desktop_locate_element` does it
automatically: with no a11y match it screenshots and calls the grounding
VLM.

```
linux_desktop_screenshot path=/tmp/screen.png
linux_desktop_locate_element query="the blue Submit button"
  -> {"x":814,"y":562,"confidence":0.9,"source":"atspi|vision","reasoning":"..."}
linux_desktop_click x=814 y=562
linux_desktop_screenshot path=/tmp/after.png    # verify
linux_desktop_locate_element query="did the Submit button disappear?"
```

The grounding model defaults to `qwen3-vl:4b` on the local inference lane
(JSON coordinates). When the gated `mios-grounding` lane (UI-TARS-1.5-7B)
is enabled, `mios-pc-vision` switches to the UI-TARS Action-DSL parser
behind the same interface. Both are SSOT (`[ai].vision_grounding_model`,
`[computer_use].grounding_model`).

## Write-class input verbs

They send real input through the RemoteDesktop portal (GNOME/KDE) or a
MiOS-owned uinput device (wlroots, headless seat), never the ydotool
daemon, and they go through the approval gate.

* `linux_desktop_type_text text="hello world"`: literal text
* `linux_desktop_press_key key=Enter`: one key (Enter, Tab, F5, Up, ...)
* `linux_desktop_press_key_combo combo="Ctrl+S"`: modifier combo
* `linux_desktop_click x=200 y=140 button=right`: left, right or middle

## Decision tree

```
Operator wants to control the Linux desktop
    +-- "what's on screen / what windows"      -> linux_desktop_window_list
    +-- "find / where is <element>"            -> linux_desktop_locate_element (AT-SPI, vision fallback)
    +-- "click <named element>"                -> linux_desktop_locate_element -> linux_desktop_click
    +-- "type / press <keys>"                  -> linux_desktop_type_text / _press_key / _press_key_combo
    +-- "click <thing only visible as pixels>" -> linux_desktop_screenshot + linux_desktop_locate_element
    +-- target is a WEBPAGE                    -> open_url (DOM/aria, no vision)
    +-- target is the WINDOWS host             -> references/windows.md
```

## Worked examples

```
# Click a button by name, no vision model
linux_desktop_locate_element query="the Save button"
  -> {"x":640,"y":480,"confidence":0.99,"source":"atspi"}
linux_desktop_click x=640 y=480

# Canvas app the a11y tree cannot see
linux_desktop_screenshot path=/tmp/canvas.png
linux_desktop_locate_element query="the red record button"   # AT-SPI empty -> vision
  -> {"x":512,"y":700,"confidence":0.88,"source":"vision"}
linux_desktop_click x=512 y=700
```

## Driving a remote desktop (federation)

A second MiOS/Linux machine runs `mios-computer-use-server` (MCP and A2A).
Register it once in the operator overlay:

* As an MCP server in `/etc/mios/ai/v1/mcp.json`: its desktop tools appear
  in the agent loop as `mcp.<node>.*`.
* As an A2A peer in `/etc/mios/ai/v1/a2a-peers.json`: its `desktop-control`
  skill appears at `/v1/a2a/skills`; delegate a whole desktop task with
  `delegate_subtask_to_peer_agent` and a shared `contextId`.

Overlay shapes: `usr/share/doc/mios/concepts/computer-use-federation.md`.
Nothing special happens in chat; the node's tools sit beside the local
`linux_desktop_*` verbs.
