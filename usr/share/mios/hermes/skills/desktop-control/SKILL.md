---
name: desktop-control
description: |
  Drive a MiOS desktop: manage Windows-host windows (list, focus, move,
  place at pixels, resize, minimize, maximize, restore, close, read
  geometry and monitor layout) and control desktop content on Windows
  (windows_desktop_* click/type/keys by element name) or on a Linux /
  Wayland desktop (linux_desktop_* screenshot, window list, AT-SPI
  element lookup, vision fallback, click/type/keys) on bare-metal GNOME
  or KDE, WSLg or a federated remote MiOS node. Load it for "move X to
  the right", "make X fullscreen", "resize X to 1920x1080", "list
  windows", "click the OK button", "type 'hello' here", "press Ctrl+S",
  "what's on screen". One verb per intent; windows resolve by title and
  elements by name, never by guessed hwnds or pixels. Launching apps is
  the find-and-launch skill.
metadata:
  hermes:
    requires_tools:
      - list_windows
      - window_state
      - screen_layout
      - focus_window
      - move_window_to_region
      - place_window_at_pixel
      - resize_window
      - minimize_window
      - maximize_window
      - restore_window
      - close_window
      - windows_desktop_click
      - windows_desktop_click_element
      - windows_desktop_find_element_by_name
      - windows_desktop_list_elements
      - windows_desktop_type_text
      - windows_desktop_press_key
      - linux_desktop_screenshot
      - linux_desktop_window_list
      - linux_desktop_find_element_by_name
      - linux_desktop_locate_element
      - linux_desktop_click
      - linux_desktop_type_text
      - linux_desktop_press_key
      - linux_desktop_press_key_combo
      - tool_search
---
<!-- AI-hint: Hermes skill for desktop control under MiOS: Windows-host window management and windows_desktop_* input through the Win32 broker, and Linux/Wayland linux_desktop_* control (AT-SPI first, vision fallback, WSLg and federated remote nodes); per-OS detail lives in references/windows.md and references/linux.md.
     AI-related: /usr/share/mios/hermes/skills/desktop-control/SKILL.md._, /etc/mios/ai/v1/mcp.json, /etc/mios/ai/v1/a2a-peers.json, mios-computer-use, mios-pc-control, mios-pc-vision, mios-grounding, mios-computer-use-server, mios-env-probe
     AI-functions: list_windows, window_state, screen_layout, focus_window, move_window_to_region, place_window_at_pixel, resize_window, minimize_window, maximize_window, restore_window, close_window, windows_desktop_click_element, linux_desktop_locate_element, linux_desktop_click -->

# Desktop control on MiOS

> _MiOS-managed: the canonical desktop-control surface map, seeded from
> /usr/share/mios/hermes/skills/desktop-control/SKILL.md. Hermes's native
> skill_manage can append learned specifics to a separate skill (e.g.
> `learned-desktop-control`) without editing this file. Delete this marker
> to take ownership._

Per-OS verb tables, arrangements, worked examples and the remote-node
setup are in `references/windows.md` and `references/linux.md`
(`skill_view name=desktop-control file_path=references/<os>.md`).

## Which family?

| Target | Verbs | Reference |
| --- | --- | --- |
| The Windows host (MiOS-on-WSL2, the desktop the distro lives inside) | window verbs (`list_windows`, `focus_window`, `move_window_to_region`, ...) and `windows_desktop_*` | `references/windows.md` |
| A Linux/Wayland desktop (bare metal, a VM, WSLg, a remote MiOS node) | `linux_desktop_*` | `references/linux.md` |
| A web page | `open_url` and the page/DOM (`browser_*`) tools | none: DOM/aria grounding beats desktop clicking |

If unsure which desktop the operator means, check the environment first
(`sys_env_snapshot`, or `skill_view name=mios-environment`). A pure Linux
deployment has no Windows host. The Linux executor self-delegates to the
Windows-host executor under WSLg, so `linux_desktop_*` is the safe default
for "this machine's desktop". You never pick the backend; the executor does.

## Windows host in brief

- One window verb per intent; pass a `title=` substring, never an hwnd.
  Ambiguous titles pick the first match and log the alternatives.
- Call `screen_layout()` before computing pixel targets for
  `place_window_at_pixel`. Use `move_window_to_region` for snap-style
  regions (left, right, center, top-left, ...).
- `close_window(title=X, mode="graceful")` sends WM_CLOSE; `mode="force"`
  kills.
- Reliable click loop: `focus_window` -> `windows_desktop_list_elements`
  (or `windows_desktop_find_element_by_name`) -> `windows_desktop_click_element`
  by name. `windows_desktop_click(x, y)` is the last resort for targets
  with no programmatic name.
- Typing and keys go to the focused window: `focus_window` first, then
  `windows_desktop_type_text` / `windows_desktop_press_key` (single key or a
  combo such as `"Ctrl+S"`).

## Linux desktop in brief

- Semantic first: `linux_desktop_locate_element query="Save button"`
  returns `{x, y, confidence, source}` from the AT-SPI tree with no
  screenshot and no model call; then `linux_desktop_click x= y=`.
- Vision is the fallback for apps without an accessibility tree (canvas,
  Chromium/Electron without a11y): `linux_desktop_locate_element` takes a
  screenshot and asks the grounding VLM itself. The model and endpoint are
  SSOT (`[ai].vision_grounding_model`, `[computer_use].grounding_model`);
  never hardcode them.
- `linux_desktop_window_list` answers "what windows are open".
- Input verbs: `linux_desktop_type_text`, `linux_desktop_press_key`,
  `linux_desktop_press_key_combo`, `linux_desktop_click` (left, right or
  middle button).

## Rules for both

- Read-class verbs (lists, state, layout, screenshots, element lookup) run
  freely. Write-class verbs (window moves, resize, min/max/restore, close,
  every click/type/key verb) go through the DoD / approval gate and
  `[security].firewall_high_privilege_verbs`: a tainted session (one that
  loaded untrusted content such as a web fetch, an external `open_url` or a
  system-file `read_file`) gets them refused with a `firewall_block` event
  until the operator starts a fresh session.
- Do not drive window management with key shortcuts (Win+Up, Alt+Space):
  keys go to the focused window, which may not be the target.
- Do not shell out to `wmctrl`, `xdotool`, `ydotool`, `nircmd`, PowerShell
  `Set-ForegroundWindow` or raw `SendInput`; that bypasses the broker, the
  firewall and the signed audit trail.
- Do not guess hwnds or coordinates; pixels are the documented last resort.
- `Ctrl+Alt+Del` is unavailable (Windows reserves the secure attention
  sequence). Nothing here elevates to admin/UAC.
- Need a capability these verbs lack: `tool_search(...)`; never invent a
  tool name.
