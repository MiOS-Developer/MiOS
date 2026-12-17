<!-- AI-hint: Windows-host reference for the desktop-control Hermes skill: window-management verb table, multi-window arrangements, windows_desktop_* element/click/type/key verbs, the reliable click loop and hardening, all routed through the Win32 helper via the launcher broker.
     AI-related: /usr/share/mios/hermes/skills/desktop-control/SKILL.md, list_windows, focus_window, move_window_to_region, place_window_at_pixel, resize_window, windows_desktop_click_element -->

# desktop-control: Windows host

Both families here are deterministic and routed through the launcher
broker against the Win32 API. No vision model and no screenshots are
involved.

## Window management

Every window-state intent maps to one native verb. The verb resolves a
title substring by Win32 enumeration; supply enough of the title to
disambiguate. Ambiguous matches pick the first and log alternatives to
stderr.

| Intent | Verb | Notes |
| --- | --- | --- |
| "what windows are open" | `list_windows()` | title / pid / hwnd / x,y,w,h for every visible top-level window |
| "where is X" / "X's state" | `window_state(title=X)` | read-only position, size and min/max/normal state |
| "what does my monitor layout look like" | `screen_layout()` | monitor bounds and work areas; call it first when computing pixel targets |
| "focus X" / "bring X to front" | `focus_window(title=X)` | `position=as-is` skips the default golden-ratio re-layout |
| "move X to left/right/center/top-left/..." | `move_window_to_region(title=X, region=<pos>)` | semantic regions for snap-style positioning |
| "move X to (a,b)" | `place_window_at_pixel(title=X, x=a, y=b)` | literal pixel coordinates; pair with `screen_layout()` |
| "resize X to WxH" | `resize_window(title=X, width=W, height=H)` | does not move the window |
| "minimize X" / "hide X" | `minimize_window(title=X)` | hides to the taskbar |
| "maximize X" / "fullscreen X" | `maximize_window(title=X)` | maximizes on the containing monitor |
| "restore X" | `restore_window(title=X)` | returns to the last normal geometry |
| "close X" / "quit X" | `close_window(title=X, mode="graceful")` | WM_CLOSE lets apps prompt for unsaved state; `mode="force"` kills |

### Multi-window arrangements

The planner emits a DAG of these verbs for layouts:

```
# "tile chrome on the left and discord on the right"
place_window_at_pixel(title="chrome",  x=0,    y=0)
resize_window(        title="chrome",  width=960,  height=1080)
place_window_at_pixel(title="Discord", x=960,  y=0)
resize_window(        title="Discord", width=960,  height=1080)

# "fullscreen vscode and minimize everything else"
list_windows()   # enumerate first, then act on each title
maximize_window(title="Visual Studio Code")
minimize_window(title="Discord")
minimize_window(title="Telegram")
```

## Desktop control (click, type, keys)

| Intent | Verb | Notes |
| --- | --- | --- |
| "what can I click in X" | `windows_desktop_list_elements(title=X)` | named UI Automation elements (buttons, fields, menu items); discover names before clicking |
| "find the <name> button/field" | `windows_desktop_find_element_by_name(title=X, name=...)` | whether it exists and where |
| "click the <name> button" | `windows_desktop_click_element(title=X, name=...)` | preferred: targets the accessibility name, robust to layout shifts |
| "click at (a,b)" | `windows_desktop_click(x=a, y=b)` | literal pixels; last resort for unnamed targets |
| "type 'hello' here" | `windows_desktop_type_text(text="hello")` | types into the focused window |
| "press Enter" / "hit Escape" | `windows_desktop_press_key(key="Enter")` | a single key or a combo string (`"Ctrl+S"`, `"Alt+F4"`) into the focused window |

### The reliable click loop

1. `focus_window(title=X)` so the target is foreground.
2. `windows_desktop_list_elements(title=X)` (or
   `windows_desktop_find_element_by_name`) to learn the element's name.
3. `windows_desktop_click_element(title=X, name=...)`.
4. Fall back to `windows_desktop_click(x, y)` only when the target has no
   programmatic name (a canvas hit-spot, a borderless dialog).

### Typing example

```
focus_window(title="Notepad")
windows_desktop_type_text(text="hello")
windows_desktop_press_key(key="Ctrl+S")
```

## Hardening

The write-class window verbs (`minimize_window`, `maximize_window`,
`restore_window`, `resize_window`, `place_window_at_pixel`,
`move_window_to_region`, `close_window`) and the desktop input verbs are
governed by `[security].firewall_high_privilege_verbs`. A tainted session
gets them refused at dispatch with a `firewall_block` event; the operator
clears the chain by starting a fresh session. The interop uses the
operator's filtered token, so elevated commands need the operator to
elevate the parent process. For web content prefer the `browser_*`
toolset; these verbs are for native Win32 GUIs and canvas apps.
