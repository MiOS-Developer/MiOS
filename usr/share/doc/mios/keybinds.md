<!-- AI-hint: The one global binding table (row schema, device columns, token grammar, intent x device matrix), Guide and controller touchpads, the ownership contract, the controller and keyboard maps, the native bridge and verification. -->
<!-- AI-related: usr/share/mios/mios.toml [keybindings.global], usr/share/mios/hyprland/hyprland.lua, tools/native/mios-resolver/src/keybindings.rs, src/mios-rs/mios-gate/src/keybinds.rs, tools/native/mios-gen/src/global_bindings.rs, tools/native/mios-unit-gen/src/tmux_os.rs, tools/native/mios-controls, tools/native/mios-inputd, usr/share/mios/quickshell/DockHotZone.qml, usr/share/mios/tmux/mios-keys.tmux.conf -->
# MiOS global input bindings

One table binds every global action on every device:
`[[keybindings.global.bindings]]` in `/usr/share/mios/mios.toml`. A row is one
action. Its columns say how each device reaches it: keyboard, mouse,
touchscreen, touchpad, controller, the text console and remote clients.
`"none"` in a column means that device has no binding for the action.

| Reader | What it does with the rows |
|---|---|
| `mios-gate keybind-collisions` | validates every row and column, and compares them with the generated session and with the matrix in this file |
| `mios-gen` | renders the compositor binds, the touchpad gestures and the Super+Escape keymap overlay into `hyprland.lua` |
| `mios-unit-gen` | renders the Tmux OS root keys from `console.tmux` into `mios-keys.tmux.conf` |
| the shell (`DockHotZone.qml`) | senses the one touchscreen gesture and reports it to the session policy |
| `mios-controls` | lists and edits the columns |
| `mios-inputd` | reads the keyboard rows and their actions. For the controller it reads `[keybindings.global.controller]`, which stays the source (see "Controller column") |

Everything else in this file describes behavior around the table: who owns input
(section 1), the full controller map (section 3), the keyboard and Tmux OS keys
(section 4) and the bridge (section 6).

Desktop keyboard bindings remain native Hyprland bindings. The input daemon never
grabs keyboards and never replaces terminal line discipline.

**Status.** The table and its matrix describe this branch as built. Nothing here
has run on a real machine: the Quickshell touch strip, the compositor gestures
and the controller touchpad replay were checked by tests and against upstream
source only. Items that are decided but not built are listed under "Pending".

## The binding table

### Row schema

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | unique name of the row |
| `label` | no | the name shown in the keymap overlay and in the Tmux OS key list |
| `tier` | yes | 1 desktop and window manager, 2 VM and remote clients, 3 terminal, 4 controller. Metadata only |
| `action` | yes | `<namespace>:<verb>`, with a namespace from `action_namespaces` |
| `chord` | yes | the keyboard chord |
| `also` | no | a list of more keyboard chords for the same action |
| `bypass` | no | a keyboard chord on `bypass_mod` (Super+Ctrl) that still works over a captured app or a VM |
| `trigger` | no | `press` (default) or `release`. `release` is for a modifier-only chord (the Tmux OS launcher) |
| `contexts` | no | where the keyboard chords apply. Missing means every graphical context |
| `passthrough` | no | contexts where the keyboard chords are left to the focused window |
| `realized_by` | no | `"hyprland"`: the generated session must bind this row, and the gate checks that it does |
| `scope` | no | `host` (default), or `app` for a shortcut the focused application owns. An `app` row documents; it installs nothing |
| `note` | no | free text |
| `mouse`, `touch`, `touchpad` | host rows | a device chord, or `"none"` |
| `controller` | host rows | a controller token, a list of tokens, or `"none"` |
| `console` | host rows | `{ tmux, native, plain }`, or `"none"` for all three |
| `remote` | no | `{ rdp_touch, portal_web, android, windows }` |

A host row must carry all five device columns (`mouse`, `touch`, `touchpad`,
`controller`, `console`). The gate reports a missing one, so an unbound device is
always a stated `"none"`, never an omission.

**Mouse, touch and touchpad columns.** The short form is a string. The long
form is a table:

```toml
mouse = "SUPER+CTRL+mouse_up"
touchpad = { chord = "touchpad:swipe:4:up", passthrough = ["vm-passthrough"] }
```

The table takes `chord`, `bypass`, `passthrough` and `contexts`. A device chord
states its own `passthrough`: the row's `passthrough` covers the keyboard chords
only. A device chord that is active in VM passthrough must either list
`vm-passthrough` in its own `passthrough` or start with `bypass_mod`.

**Controller column.** This column documents the binding. `mios-inputd` reads
the controller from `[keybindings.global.controller]` (the Guide keys, the
`system_layer`, `nav` and `room` tables), and the shipped daemon rejects unknown
keys there. The gate compares each token with those tables and reports a column
that claims a binding the tables do not have. To change what a button does, edit
the controller tables, then make the column agree.

**Console column.**

| Key | Where | Value |
|---|---|---|
| `tmux` | every Tmux OS client: a terminal on the desktop, a bare console, SSH | one tmux key with Ctrl (`C-`) or Alt (`M-`). It is bound in the tmux root table and runs the row's `native` verb, so `native` must be a `tmux:` verb |
| `native` | a bare console (VT) whose client is tmux | a verb that needs no compositor: `tmux:`, `key:`, `mios:graphical-vt` or `"none"`. It must equal the entry for the row's action in `controller.nav.console_actions` |
| `plain` | a bare console without tmux | `key:`, `mios:graphical-vt` or `"none"` |

**Remote column.** `rdp_touch` is `"touch"` (touch over remote desktop arrives
as touchscreen input, so it follows the `touch` column) or `"none"`.
`portal_web`, `android` and `windows` take a chord or `"none"`. Every shipped
row has `"none"` for those three: no remote projection reads them yet.

### Token grammar

`"none"` is the only unbind word in every column. An empty string is refused.

| Column | Token | Limits |
|---|---|---|
| keyboard | modifiers + one key, such as `SUPER+CTRL+Space`. Steps of a sequence are separated by `chord_sep` (a space): `CTRL+x CTRL+e` | modifiers are ordered `SUPER`, `CTRL`, `ALT`, `SHIFT`; key names compare in lower case |
| `mouse` | modifiers + `mouse:N` | `N` is a pointer button code from 272 to 279: 272 left, 273 right, 274 middle |
| `mouse` | modifiers + `mouse_up`, `mouse_down`, `mouse_left`, `mouse_right` | the wheel. A mouse chord needs at least one modifier: a bare click or wheel turn belongs to the application |
| `touch` | `touch:edge:<left\|right\|top\|bottom>:<up\|down\|left\|right>` | a swipe that starts at a screen edge. It may not point off the screen |
| `touch` | `touch:swipe:<3-5>:<direction>`, `touch:tap:<2-5>`, `touch:hold:<2-5>` | accepted by the grammar, but nothing realizes them: see below |
| `touchpad` | `touchpad:swipe:<3-5>:<up\|down\|left\|right>` | one- and two-finger motion stays with the application |
| `touchpad` | `touchpad:pinch:<2-5>:<in\|out>` | |
| `touchpad` | `touchpad:hold:<3-5>` | accepted by the grammar, but nothing realizes it |
| `controller` | `guide:tap`, `guide:double`, `guide:hold` | the Guide button alone |
| `controller` | `guide:<key>` | Guide held + a system-layer key: a button (`BTN_TL`) or a stick flick (`LS_UP`) |
| `controller` | `BTN_X`, `BTN_X:tap`, `BTN_X:hold`, `BTN_A+BTN_B` | a button, an edge of it, or a button chord |
| `console.tmux` | a tmux key name with `C-` or `M-`, such as `M-Space` | not the tmux prefix, not the agent accept chord, not a `reserved_terminal` chord, and not a key another row took |

A gesture needs something that senses it. The gate reports a row that declares
one nothing senses:

- **Touchscreen.** The compositor binds no touchscreen gestures. The shell
  senses exactly one, `touch:edge:bottom:up`, without modifiers. Any other
  touch token is a finding, so it stays `"none"`.
- **Touchpad.** The compositor binds swipes and pinches. A hold is a finding.

One gesture has one row. The compositor registers a gesture once, so a second
row on the same fingers, modifiers and direction is a finding in every context.
Up and down on the same fingers are two gestures.

### The matrix: action by device

This table restates the shipped rows. The gate compares the code spans in each
cell with the registry, so a cell that drifts from `mios.toml` fails
`mios-gate keybind-collisions`. Words outside the code spans are free.

| Id | Intent | Keyboard | Mouse | Touch | Touchpad | Controller | Console |
|---|---|---|---|---|---|---|---|
| `app-drawer` | Dock | `SUPER+Space`, `SUPER+r`; over a capture `SUPER+CTRL+Space` | Super + middle click `SUPER+mouse:274` | swipe up from the bottom edge `touch:edge:bottom:up` | 4 fingers up `touchpad:swipe:4:up` | Guide tap `guide:tap` | Tmux OS key `M-Space`; VT with tmux: Tmux OS launcher `tmux:menu` |
| `terminal` | Terminal | `SUPER+Return`, `SUPER+q`; over a capture `SUPER+CTRL+Return` | none | none | none | Guide + West `guide:BTN_WEST` | VT with tmux: new terminal float `tmux:desktop new` |
| `close-window` | Close window | `SUPER+c` | none | none | none | Guide + East `guide:BTN_EAST` | VT with tmux: close the float `tmux:desktop close` |
| `toggle-placement` | Toggle floating window | `SUPER+v` | none | none | none | none | none |
| `fullscreen` | Fullscreen | `SUPER+F11`; over a capture `SUPER+CTRL+F11` | none | none | none | none | none |
| `hypr3d-toggle` | 3D mode | `SUPER+F12` | Super+Shift + middle click `SUPER+SHIFT+mouse:274` | none | 4 fingers down `touchpad:swipe:4:down` | Guide double tap `guide:double`, or hold Guide alone `guide:hold` | none |
| `keymap` | Keybind map | `SUPER+Escape`; over a capture `SUPER+CTRL+Escape` | none | none | none | hold Select `BTN_SELECT:hold` | VT with tmux: keymap popup `tmux:keymap` |
| `workspace-prev` | Previous workspace | `SUPER+Prior` | none | none | 3 fingers left `touchpad:swipe:3:left` | Guide + LB `guide:BTN_TL` | VT with tmux: previous session `tmux:session-prev` |
| `workspace-next` | Next workspace | `SUPER+Next` | none | none | 3 fingers right `touchpad:swipe:3:right` | Guide + RB `guide:BTN_TR` | VT with tmux: next session `tmux:session-next` |
| `tmux-os-launcher` | Tmux OS launcher | `SUPER+CTRL+Super_L` (on release) | none | none | none | none | none |
| `session-scale-up` | Scale up | `SUPER+CTRL+equal` | Super+Ctrl + wheel up `SUPER+CTRL+mouse_up` | none | none | none | none |
| `session-scale-down` | Scale down | `SUPER+CTRL+minus` | Super+Ctrl + wheel down `SUPER+CTRL+mouse_down` | none | none | none | none |
| `session-scale-reset` | Scale reset | `SUPER+CTRL+0` | none | none | none | none | none |
| `screenshot-region` | Screenshot region | `Print`; over a capture `SUPER+CTRL+Print` | none | none | none | none | none |
| `vm-passthrough-toggle` | VM passthrough | `SUPER+CTRL+p` | none | none | none | Guide + R3 `guide:BTN_THUMBR` | none |
| `vm-fullscreen` | VM fullscreen | `SUPER+CTRL+f` | none | none | none | none | none |
| `vm-command-modifier` | VM command key | `SUPER+CTRL+m` | none | none | none | none | none |

How to read the columns:

- **Keyboard.** "Over a capture" is the row's `bypass`: it works while an app
  or a VM owns the keyboard. `Prior` and `Next` are the PageUp and PageDown
  keys. Rows whose chord already starts with Super+Ctrl (session scale, the VM
  keys, the Tmux OS launcher) work over a capture as they are. The Dock's
  Super+Space also works there, because its action is in
  `always_active_actions`.
- **Mouse.** A compositor bind. It follows the row's contexts like a keyboard
  chord. Super + middle click and Super+Shift + middle click do nothing over a
  captured app or a VM. The session-scale wheel chords are on Super+Ctrl, so
  they work there.
- **Touch** (touchscreen). The swipe must start on the strip under the Dock and
  travel up at least the height of the Dock.
- **Touchpad.** Fires once, when the fingers lift, and never for a swipe the
  compositor reports as cancelled. None of the shipped gestures is a bypass, so
  none fires over a captured app or a VM.
- **Controller.** Guide + a button means Guide held. The full controller map is
  in section 3.
- **Console.** "Tmux OS key" works in every Tmux OS client, on the desktop, on
  a bare console and over SSH. "VT with tmux" is what the controller's same
  action does on a bare console whose client is tmux. No shipped row has a
  binding for a bare console without tmux.
- **Remote** (not a matrix column, identical on every row): touch over remote
  desktop follows the Touch column; the Portal web page, the Android app and
  the Windows app have `"none"`.

Two rows are application shortcuts (`scope = "app"`) and are not host bindings:
`terminal-editor-handoff` (`CTRL+x CTRL+e`, edit the command line in the
editor) and `terminal-draft-stash` (`ALT+s`, stash the draft). Both apply in
terminals only and have `"none"` in every device column.

Compositor binds that have no row (Super+arrows, Super+1..0, the ShaderGlass
and screenshot keys and others) are listed in section 4. The gate audits them
without a row. Add a row only when a chord needs another device, a bypass or
contexts.

### The Guide button

| Press | Does | Source |
|---|---|---|
| one tap | opens the Dock | `controller.nav.desktop.BTN_MODE`, `controller.room.BTN_MODE` |
| two taps within 300 ms | turns 3D mode on or off | `controller.guide_double_press_ms`, `guide_double_press_action` |
| held + a button, d-pad, stick flick or trigger | the system layer (section 3.2) | `controller.system_layer` |
| held + fingers on the controller's touchpad | 3- and 4-finger gestures (next heading) | `controller.touchpad` |

A tap is a release before 500 ms (`capture_hold_ms`) with no other button,
stick or trigger in between. Because a second tap may follow, a single tap acts
only after the 300 ms window has passed. A Guide press that ran a system-layer
action, or that was used with the touchpad, is not a tap.

The exceptions to "one tap opens the Dock", as coded:

| Where | One tap | Two taps |
|---|---|---|
| desktop window, plain terminal, uncaptured game or VM window, the 3D room | Dock | 3D mode |
| the Dock or search already has focus | sends Escape to it (`nav.shell`) | 3D mode |
| a terminal running Tmux OS | the Tmux OS launcher, not the Dock (`nav.terminal_tmux`, `tmux:menu`) | 3D mode |
| a captured app | the app receives the Guide press | 3D mode |
| a captured terminal | as an uncaptured terminal: captured terminals keep navigation (`capture_navigation_contexts`) | 3D mode |
| bare console (VT) with tmux | the Tmux OS launcher | nothing: 3D mode has no console form (`console_actions.room_toggle` is `"none"`) |
| bare console (VT) without tmux | nothing (`nav.console_plain`) | nothing |

To reach the Dock from a captured app with the controller, detach first
(L3+R3). The keyboard reaches it with Super+Space or Super+Ctrl+Space.

The gate (`mios-gate keybind-collisions`) holds two of these fixed for the
shipped defaults: the Guide tap on the desktop must run the action of the
`app-drawer` row, and a row whose `controller` column says `guide:tap`,
`guide:double` or `guide:hold` must name the action those keys run.

Holding Guide alone for `capture_hold_ms` (500 ms) and letting go also turns 3D
mode on or off (`guide_hold_action`; `"none"` turns it off). Another button, a
stick flick or a touch on the controller's touchpad during the hold cancels it.
It works everywhere the double tap does.

You may move or unbind the Guide tap in your own layer
(`controller.nav.desktop.BTN_MODE = "none"`, or another action). The pad
follows the controller tables, not the `controller` column. `mios-controls
check` does not apply the Dock rule to your layers, and it prints a column
that a hand-edited table left stale as a `NOTE`, not a finding. A
`mios-controls` edit that would itself create such a disagreement is still
refused.

### Controller touchpads

A DualSense or DualShock 4 touchpad is an ordinary touchpad to the desktop. It
moves the pointer and clicks in every graphical context, a captured app
included. No device rule excludes it from the gestures in the Touchpad column.

The hardware reports at most two fingers, so a 3- or 4-finger swipe cannot be
made on it directly. Holding Guide adds fingers
(`[keybindings.global.controller.touchpad]`, `guide_mirror = true`,
`extra_fingers = 2`):

| On the controller touchpad | Counts as | Shipped action |
|---|---|---|
| Guide held + 1 finger, swipe left / right | 3-finger swipe | previous / next workspace |
| Guide held + 2 fingers, swipe up | 4-finger swipe | Dock |
| Guide held + 2 fingers, swipe down | 4-finger swipe | 3D mode |

How it works: while Guide is held, `mios-inputd` takes the controller's
touchpad and replays it on a virtual touchpad (`mios-vctl-touchpad-<eventN>`)
with the extra fingers following the first one. The compositor then sees an
ordinary 3- or 4-finger swipe, so these are the same rows and the same policy
as any touchpad. Releasing Guide lifts the added fingers and gives the touchpad
back. A finger already down when Guide went down is not replayed. Only the
desktop's own bridge does this: not the greeter and not a nested session.

`extra_fingers` is 1 to 3. `finger_spacing_mm` and `width_mm` place the added
fingers. The motion sensors are not forwarded.

### Host and user overrides

Three layers merge in order: the vendor file and its fragments, then
`/etc/mios/mios.toml` and its fragments, then `~/.config/mios/mios.toml` and
its fragments. An empty user file keeps the vendor defaults.

- Tables merge key by key.
- **Arrays replace.** `[[keybindings.global.bindings]]` is an array. A layer
  that declares one row replaces the whole vendor table. Restate every row you
  want to keep, with all of its columns. The same holds for `reserved_terminal`.
- An empty string never overrides a value. To unbind, write `"none"`.
- The controller tables are tables, so a layer changes one key there (one
  `system_layer` button, one `nav` profile value) without restating the rest.

`mios-controls` writes the user layer for you and keeps the previous file.

### Add or change a binding

1. **Edit the row.** In the repository that is `usr/share/mios/mios.toml`. On a
   host, use `mios-controls`:

   ```sh
   mios-controls set app-drawer --touchpad touchpad:swipe:5:up          # prints the draft
   mios-controls set app-drawer --touchpad touchpad:swipe:5:up --apply  # writes it
   mios-controls set hypr3d-toggle --mouse none --apply                 # unbind one device
   ```

   `mios-controls add ID --chord C --action A` starts a new row with every
   device column `"none"`, and `mios-controls remove ID` drops one.

   The column flags are `--label`, `--also`, `--mouse`, `--touch`, `--touchpad`
   (each also with `.bypass`, `.passthrough`, `.contexts`), `--controller`,
   `--console.tmux`, `--console.native`, `--console.plain` and
   `--remote.<client>`. A draft that adds a finding is not written. The
   configurator (`/usr/share/mios/configurator/mios.html`) edits the same
   columns.
   Two older keys can still bind a Dock or 3D-mode chord:
   `[desktop.hyprland].launcher_keys` and
   `[desktop.hyprland.hypr3d].toggle_key`. The shipped defaults no longer set
   them, so the `app-drawer` and `hypr3d-toggle` rows are the only source and
   removing a chord from the row unbinds it. If a host or user layer still
   sets one, the compositor binds it beside the row; the gate and
   `mios-controls check` report every such chord that the row does not
   declare in `chord` or `also`. Remove the key from that layer, or list its
   chords in the row.
2. **For a controller change, edit the controller tables too**
   (`mios-controls pad BUTTON ACTION`, `mios-controls room BUTTON ACTION`, or
   the `nav` tables in TOML). The column alone changes nothing on the pad.
3. **Regenerate.** `mios-gen sync` (in the repository:
   `bash tools/sync-generated.sh`) rewrites `hyprland.lua`, the keymap overlay
   and `mios-keys.tmux.conf`.
4. **Update the matrix above** so its row matches.
5. **Check.** `mios-gate keybind-collisions --root .` must report 0 findings.
   `mios-controls check` runs the same audit on your resolved layers.

What the gate reports: a chord or gesture bound twice in overlapping contexts,
a prefix clash between sequences, a bypass that is not on `bypass_mod`, a host
binding that leaks into VM passthrough, a stolen `reserved_terminal` chord, a
`realized_by` row the generated session does not bind (keyboard, mouse or
touchpad gesture), a generated gesture no row declares, a gesture nothing
senses, a missing device column, a bad token, a `controller` or
`console.native` column that disagrees with the controller tables, a
`launcher_keys` or `toggle_key` chord its row does not declare, and a matrix
cell in this file that disagrees with the registry.

### Pending, not shipped

| Item | State |
|---|---|
| Touchscreen 3-finger swipe down = 3D mode | not buildable today: the compositor binds no touchscreen gestures and the shell sees only touches that start on its own strip. `hypr3d-toggle` keeps `touch = "none"` |
| Windows app, Android app, Portal web page | `remote.windows`, `remote.android` and `remote.portal_web` are `"none"` on every row, and nothing reads them yet |
| A gesture of their own for controller touchpads | not decided. The grammar allows a two-finger pinch (`touchpad:pinch:2:in`); no row uses it |

## 1. The ownership contract

One rule decides who receives input. **The focused window is either captured, so the
app owns the input, or uncaptured, so MiOS owns it.**

The current global controller policy reserves two chords on each physical controller:

- **L3+R3** attaches or detaches controls from the focused window. Detach returns the
  visible cursor. The action commits once after both buttons are physically released;
  holding, repeats and partial releases cannot retrigger it.
- **Select+Start** toggles zoom on the focused window or tmux pane once after both
  release. This changes geometry without changing controller ownership.
- **Select** alone opens the selected view/navigation menu. **Start** alone is cursor
  mode wherever no verified app owns it (the desktop, terminals, game and VM windows,
  a VT), and Start again leaves it. Half-capture is the exception: cursor mode is on there,
  but under `start_options` Start still goes to the app (see below). Inside a verified app
  it is the app's pause/options action: MiOS-Mons gets its menu and pause actions via
  a private per-process endpoint, and no pause key is typed into a shell. In the room
  Start drives the room cursor. Existing long-Select binding help stays in its profile.

These chords suppress their singles and are cancelled by focus, app, ownership or
login changes, reset and dropped input. Two controllers cannot combine a chord.
Guide combinations retain their system/half-capture priority. The SSOT switches are
`controller.global_capture_toggle`, `controller.window_zoom_chord` and
`controller.nav.start_options`; absent switches preserve the legacy policy described
below. Native focused zoom requires the witnessed per-client tmux capability; an old
server or missing client/pane witness consumes it without selecting another client.

- **Capture.** Any of these captures a window:
  - native fullscreen (fullscreen mode 2), only where a tier sets `capture_fullscreen = true`.
    The vendor value is `false`: fullscreen keeps navigation, and North captures;
  - the window tag `capture_tag = "mios-input-captured"`;
  - the Hypr3D room's input owner.

  Capture and release are the same for every window kind: native, Flatpak, game, VM,
  remote client, nested session, PiP and Theatre. **No window class captures the
  controller.** The class lists in `[keybindings.global.contexts]` (`game`,
  `vm-passthrough`) only scope keyboard passthrough. An uncaptured game is an ordinary
  window until North captures it.
- **Take ownership: North.** A tap captures the aimed or focused window. A hold of
  `capture_hold_ms` (500 ms) makes it fullscreen and captures it. In the room, a tap
  gives the aimed window all input, and a hold enters 2D fullscreen.
- **Release: L3+R3** (`toggle_chord`). With `global_capture_toggle` (shipped) the chord
  detaches when both buttons are physically up, however long they were held. Without it
  (the legacy policy) a hold of `capture_hold_ms` releases. This is the only release.
  - The release is stored on the window as `release_tag = "mios-input-released"`. It
    cancels fullscreen, `capture_tag` and room capture for that window until North
    captures it again (North removes the tag).
  - A North hold marks the fullscreen it sets with
    `capture_fullscreen_tag = "mios-input-fullscreen"`. The release un-fullscreens only
    that window. A fullscreen you made yourself (Super+F11) stays fullscreen.
  - A release never changes a window's class context, so a `vm-passthrough` window keeps
    its keyboard passthrough. It changes only who owns the controller.
  - A capture or release that the compositor does not confirm within
    `context_stale_ms` reverts, and one the compositor refuses reverts at once, so the
    app or the room never keeps the pad by accident.
  - Ownership is per session: a capture or release from one controller applies to every
    connected controller.
- **While captured, the controller belongs to the app.** Every button, stick, trigger and
  Guide press reaches it through the `mios-vctl-*` virtual gamepad. A Guide tap is
  replayed to the app. There are three exceptions:
  - the L3+R3 chord (release);
  - a Guide double tap, which turns 3D mode on or off ("The Guide button" above);
  - `mode_override_chord` (Guide+Select), which enters **half-capture**:
    - the right stick moves the host pointer;
    - the left stick scrolls;
    - LT and RT right-click and left-click;
    - every button, Guide included, still goes to the app (ShaderGlass, the Guide layer and
      North never fire on the host);
    - Guide+Select returns to full capture. Start returns too only without
      `nav.start_options`; with it (shipped) Start stays the app's own pause/options
      button in half-capture as well.
- **While captured, the keyboard belongs to the app.** Only the chords on
  `bypass_mod = "SUPER+CTRL"` reach the host: mios-gen marks every compositor handle
  whose chord starts with `bypass_mod` as an escape (the declared bypass chords, the
  session-scale chords, the VM escape handles and any literal bind on `bypass_mod`).
  The main chord of an action in `always_active_actions` is an escape too: the vendor list
  holds the Dock, so Super+Space reaches the host. Nothing else does, whatever the window
  kind. The same rule covers mouse chords and touchpad gestures.
  Every capture and release re-evaluates the keyboard policy in the same transaction, so
  a tag-only capture or release changes the host chords at once. The keyboard projection
  uses the same capture predicate as the controller (fullscreen mode 2 where
  `capture_fullscreen` is on, `capture_tag` or
  the room input owner, each cancelled by `release_tag`), so a controller release also
  returns the keyboard to MiOS.
- **Notice.** Every capture the compositor confirms shows "Controller -> <app>. Hold
  L3+R3 to release.", and every release shows "Controller -> MiOS. <app> released."
  (`capture_osd`, `capture_osd_argv`; the chord name follows `toggle_chord`). A focus
  change or a refused capture shows nothing.
- A VM client's own keyboard/mouse capture state stays owned by the client.
- Before login, at a greeter, at a lock screen, or while another user's session is active
  on the seat, MiOS synthesizes no input and releases the controller, so that session gets
  it. MiOS reads logind's state files for this, and follows a restarted compositor without
  a restart of its own.

## 2. Contexts

| Context | Selected when |
|---|---|
| `desktop-2d` | uncaptured GUI window |
| `terminal` | uncaptured `mios-terminal`, Alacritty, kitty or foot |
| `desktop-3d` | the Hypr3D room is active and no window owns input |
| `app-capture` | `capture_tag`, the room input owner, or fullscreen where `capture_fullscreen = true` |
| `game`, `vm-passthrough` | class lists in `[keybindings.global.contexts]`; keyboard passthrough only, the controller follows capture like any window |
| `console` | no compositor, or this user's active seat session is a tty |

Cursor mode (Start) and the Guide layer are **modes** on top of a context, not contexts.
SSH is not an input context. A remote user drives tmux with `Ctrl-b` and one key.

## 3. Controller

The same control means the same thing everywhere MiOS owns input:

| Control | Tap | Hold (500 ms) |
|---|---|---|
| South | confirm (Enter) | Shift+Enter, the agent accept chord |
| East | back (Esc) | stronger back: Ctrl+C in terminals, Alt+Left in GUIs |
| West | next field (Tab) | Shift+Tab |
| North | capture | fullscreen + capture |
| D-pad | arrows, repeating | |
| Right stick | one flick = focus in that direction | |
| Left stick | scroll | |
| LT / RT | previous / next tab, window or page | |
| LB / RB | ShaderGlass cycle / toggle (CRT in the room) | |
| Select | context menu or tree | bindings overlay |
| Start | cursor mode: the sticks and triggers become a mouse, buttons keep their meaning | |
| Guide | app drawer (in tmux-os and on a VT: the tmux-os launcher) | modifier for the system layer |
| L3 / R3 | new tab or window / reset view | |
| L3+R3 | attach or detach the focused window on the full release (detach returns the cursor) | the same: the chord commits once, however long it is held |

A tap fires when you release the button before 500 ms. A hold fires once at 500 ms and
never repeats. An L3 or R3 click is ignored while its own stick is deflected, and an
overlap of L3 and R3 cancels both single clicks. L3 and R3 act on release, because they
might still become the L3+R3 chord. Select and Start act on release for the same reason:
together they are the Select+Start zoom chord.

**The glass keyboard over a text field.** The MiOS glass keyboard (the layout the Portal
Android app uses) lives in the dock: for a text field it slides out of the dock bar on the
focused output, and the dock reserves its height so tiled windows shrink above it until it
closes. While it is shown and a text field holds the seat's input method, the controller
types on the keyboard instead of driving the desktop:

| Control | On the keyboard |
|---|---|
| D-pad (or the HAT) | move the highlighted key; held, it repeats (`[desktop.dock.osk].nav_repeat_ms`) |
| South | press the highlighted key |
| West | Backspace (repeats while held) |
| North | Space |
| East | hide the keyboard (it stays hidden until the field loses focus) |

`mios-inputd osk serve` (started by the shell's `OskBridge.qml`) answers mios-inputd per
press on `$XDG_RUNTIME_DIR/mios/osk.sock`; the buttons come from
`[keybindings.global.controller.osk.controls]`. Nothing changes while an app captures the
pad, while Guide is held, on a VT, or when no keyboard is shown: then each button does what
the table above says. The keyboard never sends arrow keys to the window behind it, and the
field's text is never read. It opens on its own (`[desktop.dock.osk].auto`) only on the
active local session with no typing keyboard attached (CEC remotes, power keys, the
bridge's own virtual keyboard, mice that also expose keyboard interfaces, and the KVMs in
`[desktop.dock.osk].ignore_keyboards` do not count); `quickshell ipc call osk toggle` shows or hides
it either way, and `mios-inputd osk check` prints what it sees.

### 3.1 Desktop

Every uncaptured window navigates the same way, whatever its class: a game or VM window
is an ordinary window until North captures it. The terminal profile depends on whether a
MiOS tmux client runs in that terminal (a server listed in `nav.tmux_sockets`).

| Input | 2D app | Terminal with tmux | Terminal without tmux | Cursor mode | Hypr3D room |
|---|---|---|---|---|---|
| South | Enter · Shift+Enter | Enter · agent accept | Enter · Shift+Enter | as the context | jump; double = fly; hold = up |
| East | Esc · Alt+Left | Esc · Ctrl+C | Esc · Ctrl+C | as the context | cancel: drop a grab/resize, close the CRT picker, leave the room cursor |
| West | Tab · Shift+Tab | Tab · Shift+Tab | Tab · Shift+Tab | as the context | posture; hold = down |
| North | capture · fullscreen | capture · fullscreen | capture · fullscreen | capture · fullscreen | room capture · 2D fullscreen |
| D-pad | arrows | arrows | arrows | arrows | move |
| Left stick | scroll (and sideways) | scroll (tmux mouse scroll) | scroll (terminal scrollback) | scroll | walk |
| Right stick | focus window | focus pane, then window at the edge | focus window | pointer | look |
| LT | previous tab | previous tmux window | page up (Shift+PgUp) | right click | resize |
| RT | next tab | next tmux window | page down (Shift+PgDn) | left click | grab |
| LB | ShaderGlass cycle | ShaderGlass cycle | ShaderGlass cycle | ShaderGlass cycle | CRT cycle |
| RB | ShaderGlass toggle | ShaderGlass toggle | ShaderGlass toggle | ShaderGlass toggle | CRT toggle |
| Select | context menu · overlay | session tree · overlay | none · overlay | as the context | camera view · overlay |
| Start | cursor on | cursor on | cursor on | cursor off | room cursor/camera |
| Guide tap | app drawer | the tmux-os launcher (`tmux:menu`) | app drawer | as the context | app drawer |
| L3 | new tab (Ctrl+T) | new tmux window | new terminal window | as the context | sprint toggle |
| R3 | zoom reset (Ctrl+0) | compact/auto view | font size reset | as the context | recenter the camera |
| L3+R3 tap | attach or detach the focused window | attach or detach the focused window | attach or detach the focused window | attach or detach the focused window | attach or detach the focused window (detach leaves cursor mode on over the room) |

Cursor mode is the same in every uncaptured context: Start or Guide+Select leaves it, also in
the 3D desktop, where host cursor mode suspends the room camera until it is off again.

In the room, `[keybindings.global.controller.room]` adds East, L3, R3, Select and the Guide tap
to the camera map, and only while the room is not captured (a captured window, whatever its
kind, receives those buttons). East fires on press. L3 and R3 fire on a clean release: any
overlap of the two cancels both, because the overlap is the L3+R3 attach/detach chord.
R3 is ignored while the right stick is deflected; L3 is not, so the sprint toggle works while
you walk. Select fires its tap on release (the view cycles on the next room frame) and its hold
once at 500 ms. The Guide tap fires on a release before 500 ms with no other button in between.
Two clean Guide taps within `guide_double_press_ms` (300 ms) are a double tap: it turns 3D
mode (the room) on or off from every graphical context, a captured app included, so a single
Guide tap always waits that long before it acts.
North (capture) and the toggle chord belong to the ownership contract, so the room table cannot
claim them.

Face the viewer: a PiP in the room whose centre is within `face_distance` (2 m) of the camera,
or `theatre_face_distance` (4 m) in PiP Theatre, turns its plane to face the camera position and
follows it while the camera moves. Outside that distance it eases back to the pose you placed it
with, and that placed pose is the one the room remembers. Every turn is eased (`face_seconds`),
and `face_hysteresis` keeps a viewer on the boundary from flapping. The keys are in
`[desktop.hyprland.hypr3d.config.windows]`.

Controller touchpad (DualSense, DualShock 4): see "Controller touchpads" at the top. It is an
ordinary touchpad in every graphical context, and Guide held + 1 or 2 fingers makes the 3- and
4-finger gestures. The motion sensors are not forwarded.

### 3.2 Captured, Guide layer and VT

| Input | Captured app | Half-capture | Guide held (desktop) | VT with tmux | VT without tmux |
|---|---|---|---|---|---|
| South | app | app | toggle floating | Enter | Enter |
| East | app | app | close window | Esc · Ctrl+C | Esc · Ctrl+C |
| West | app | app | terminal | Tab · BTab | Tab · BTab |
| North | app | app | browser | capture the verified pane · fullscreen | none (no verified pane) |
| D-pad | app | app | focus window (HAT and button d-pads alike) | arrows | arrows |
| Left stick | app | scroll | volume and media (flick up/down = volume +/- 5 %, left/right = previous/next track) | page up/down | arrows |
| Right stick | app | pointer | move window (one flick each) | focus pane (stops at the pane edge) | none (the pointer in cursor mode) |
| LT | app | right click | move window to previous workspace | previous tmux window | PageUp |
| RT | app | left click | move window to next workspace | next tmux window | PageDown |
| LB | app | app | previous workspace | consumed (ShaderGlass has no VT) | consumed (ShaderGlass has no VT) |
| RB | app | app | next workspace | consumed (ShaderGlass has no VT) | consumed (ShaderGlass has no VT) |
| Select | app | app | cursor mode / half-capture (Guide+Select) | session tree · bindings popup | none |
| Start | app | app (its pause/options; Guide+Select returns to full capture) | system monitor | cursor on | cursor on |
| Guide tap | replayed to app | replayed to app | (modifier) | the tmux-os launcher (`tmux:menu`) | none |
| L3 / R3 | app | app | lock / VM passthrough latch | new tmux window / compact view | none |
| L3+R3 | detach on the full release | detach on the full release | suppressed | attach or detach the verified pane | consumed (no verified pane) |

Guide held (desktop): every row fires once per press or stick flick and never repeats; a
stick that was already pushed when Guide went down waits until it is centred again. LT/RT
work on pads that report triggers only as axes (Xbox). While Guide is held the sticks do not
move the pointer or scroll, and a Guide press that fired a layer action is not a Guide tap.

On a VT:
- **The mouse reaches tmux.** tmux turns on mouse reporting on the kernel console, and gpm
  injects the pointer as mouse reports, so a gpm click selects panes and scrolls.
  `[keybindings.tmux].mouse_terms = ["linux"]` pins the tmux `mouse` terminal feature for
  it (the linux terminfo already has `kmous`); a terminal type without `kmous`, such as
  `vt220`, gets mouse reporting only through an entry there. The controller path does not
  need the mouse.
- **The session selector takes the controller.** Tab (West) opens a new session, like `n`;
  the arrows move, Enter opens and Esc drops to a shell.
- **Shift+Enter cannot be sent.** The console encodes it like Enter, so South has no hold there.
- **BTab is Shift+Tab, as on the desktop.** The `us` console keymaps send it as ESC Tab, which
  is back-tab for TERM=linux, so tmux and TUIs read it as BTab.
- **The Guide layer is the desktop's, through `nav.console_actions`.** Guide+D-pad focuses
  panes, Guide+LB/RB switches sessions, Guide+South/East/West float, close and open a terminal
  float, Guide+Start opens the native monitor float, Guide+right stick snaps the pane and
  Guide+left stick keeps volume and media. Rows without a console adapter (browser, moving a
  window to another workspace, lock, VM latch, ShaderGlass, the room) are consumed. A Guide tap opens the tmux-os launcher in
  tmux.
- **The keys are pressed by a virtual keyboard.** The console's own keymap reads them. Every key
  a VT row sends (Enter, Esc, Ctrl+C, Tab, arrows, paging) sits in the same place on the common
  layouts.
- **tmux actions are tmux commands, not keystrokes.** They run against the tmux client on
  that VT, so a bare shell never receives a stray `Ctrl-b`. The right stick stops at the pane edge.
- **Back to the desktop.** With `global_capture_toggle` (shipped) L3+R3 is the attach/detach
  chord here too, so the controller has no route back to the graphical VT; use Ctrl+Alt+F<n>.
  Without it, L3+R3 is the room toggle, which the shipped `nav.console_actions` consume
  (`room_toggle` native = none). Only a legacy config with no `console_actions` fires a console
  profile's `TOGGLE_CHORD` (`mios:graphical-vt` presses Ctrl+Alt+F<n> for the VT of your
  graphical session); console profiles may not define one while adapters exist.
- **Cursor mode drives the console pointer.** The sticks move the virtual pointer, which gpm
  draws. RT selects and LT extends a gpm selection.
- **The mouse reaches tmux.** mios-terminal runs a VT tmux client under
  `mios-inputd console-bridge` (`[keybindings.global.controller.console]`). While tmux has mouse
  mode on, gpm (or the controller pointer) clicks, drags and wheel turns reach tmux as SGR 1006
  reports, and the VT itself never enters mouse reporting. With mouse mode off, gpm selection
  works as usual. `bridge = false` attaches tmux directly.

### 3.3 Where the controller map lives

| Table | What |
|---|---|
| `[keybindings.global.controller]` | Guide button, half-capture chord, cursor mode, capture keys, timing, pointer |
| `[keybindings.global.controller.system_layer]` | Guide-held actions |
| `[keybindings.global.controller.nav]` and `.nav.contexts`, `.nav.repeat`, `.nav.<profile>` | uncaptured 2D, terminal and VT behavior (`console_tmux`, `console_plain`) |
| `[keybindings.global.controller.room]` | room additions: East, L3, R3, Select, Guide tap |
| `[keybindings.global.controller.console]` | the VT tmux mouse bridge: `bridge`, pointer source (`mouse`, `gpm_socket`, `pointer_names`, `cell_px`), `keymap_argv` |
| `[keybindings.global.controller.quirks.<name>]` | per-driver code fixups (see 3.4) |
| `[keybindings.global.controller.agent_pad]` | the agent virtual controller (see 3.5) |
| `[keybindings.global.controller.touchpad]` | the controller's own touchpad while Guide is held ("Controller touchpads" at the top) |
| `[keybindings.global.controller.osk]` and `.osk.controls` | the glass keyboard buttons |
| `[desktop.hyprland.hypr3d.controller]` | room camera, movement, grab/resize, CRT, face buttons, toggle chord |

How a nav value is written:
- `"ns:action"` fires on press.
- `["tap", "hold"]` gives a tap and a hold. Always restate both halves.
- `"none"` unbinds.

Profiles may say `inherits = "<profile>"`. Context-to-profile is a table, so a single
line reverts one context. For example, `desktop-2d = "vpad"` sends the pad to the virtual
gamepad in ordinary windows, as it did before navigation existed.

Inputs: `BTN_*`, `BTN_DPAD_*`, `BTN_TL2`/`BTN_TR2`, `LS_*`/`RS_*` and `TOGGLE_CHORD`. In the
system layer, `LS_*`/`RS_*` are stick flicks (one action per flick). Outside nav profiles and
the system layer, every controller role needs a real button: the Hypr3D `toggle_chord`, the
capture button and the other `[desktop.hyprland.hypr3d.controller]` buttons, Guide, the cursor
button, `mode_override_chord`, the room table and quirks all refuse `LS_*`/`RS_*`
(`mios-inputd check` fails and `mios-controls check` reports a finding).

With `captured_system_layer = true`, Guide + the d-pad, a stick flick or a trigger reaches only
the system layer: the captured app does not also receive it, and gets the live stick values back
when Guide is released.

Namespaces: `key:`, `pointer:`, `tmux:`, `hypr:`, `quickshell:` and `mios:`.

The configurator at `/usr/share/mios/configurator/mios.html` edits the global binding map,
the system layer, the virtual keyboard layout and the tmux menu alias / VT mouse terminals.
The nav and room tables are TOML-only. `mios-controls list` (and `list --json`) shows them
with the toggle chord, the half-capture chord and the room buttons, and `mios-controls
check` audits the resolved user projection with the same controller audit as the gate.

### 3.4 Any pad, mapped by evdev codes

MiOS reads every controller by its Linux evdev codes in the positional gamepad layout: the
top face button is BTN_NORTH (capture), the left one BTN_WEST, and the d-pad is a HAT or
BTN_DPAD_*. A driver that reports differently gets a quirk in
`[keybindings.global.controller.quirks.<name>]`: `drivers` (the kernel driver) or `ids`
(`vvvv:pppp`) select the pads, and `remap` maps each reported code to the positional one
(button names or hex codes, one-to-one). The vendor `xpad` quirk swaps the Xbox face
buttons (Y reports BTN_WEST, X reports BTN_NORTH) and turns xpad's d-pad buttons
(BTN_TRIGGER_HAPPY1..4) into BTN_DPAD_*. A DualSense needs none. The remap only steers
MiOS: a captured game still receives the pad's own codes. `enabled = false` in a higher
tier turns a vendor quirk off.

### 3.5 The agent virtual controller

`mios-inputd vpad <op>` gives an agent (or a script) a controller of its own: a virtual
gamepad that moves smoothly. Every stick or trigger change is an eased ramp
(`[keybindings.global.controller.agent_pad]`: `rate_hz`, `ease`, `ramp_ms`, `min_ms`), so a
Hypr3D camera driven by it speeds up and slows down instead of jumping. Each op prints JSON;
the agent tool `virtual_controller` runs the same command.

```sh
mios-inputd vpad create --pad agent                    # a pad the session's own bridge routes
mios-inputd vpad stick --pad agent --stick left --y -1 --ms 600 --hold-ms 1000   # walk forward, then stop
mios-inputd vpad stick --pad agent --stick right --x 0.5 --ms 400 --wait         # turn, and wait for it
mios-inputd vpad button --pad agent --button BTN_SOUTH # tap (also press / release)
mios-inputd vpad dpad --pad agent --dir left
mios-inputd vpad release --pad agent                   # everything back to rest
mios-inputd vpad destroy --pad agent                   # (or it exits after idle_exit_s at rest)
```

A nested session gets its own controller:

```sh
mios-inputd vpad create --seat p2                      # named for seat p2 ([desktop.nested.devices].virtual_pad_name)
mios-gen nested-session --layout pip --seat p2 --device virtual-pad
mios-inputd vpad assign --pad p2                       # route it into that session
```

`assign` runs `mios-inputd bridge --nested p2`, which follows only that session: its
compositor, its own Hypr3D room packet, and only the pads assigned to it. The same works for
a physical pad: `--device /dev/input/eventN` on the session, then
`mios-inputd bridge --nested p2`. While an app inside the session captures the pad, the
bridge lets go of it and the app reads it directly; the held L3+R3 still releases it. The
desktop's own bridge never takes a pad that a nested session holds, or a seat's pad.

Several pads of one seat share one bridge: the second `assign` joins the running one, and the
bridge stops only when the last pad of the seat is unassigned or destroyed. A pad that goes away
leaves the bridge serving the session's other controllers. The bridge's actions keep the
desktop's PipeWire and user bus (`PIPEWIRE_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`), so Guide +
left stick sets the volume from a nested seat too.

## 4. Keyboard

| Chord | Action |
|---|---|
| Super+Space, Super+R | app drawer (bypass Super+Ctrl+Space) |
| Super+Return, Super+Q | MiOS terminal (bypass Super+Ctrl+Return) |
| Super (tap) | search |
| Super+C | close window |
| Super+V | placement toggle |
| Super+P / Super+J | pseudo-tile / toggle split |
| Super+F11 | fullscreen (bypass Super+Ctrl+F11, which un-fullscreens a captured app) |
| Super+Shift+F11 | maximize (not a capture) |
| Super+arrows, Super+left/right mouse drag | focus, move, resize |
| Super+Escape | keymap overlay (bypass Super+Ctrl+Escape). The overlay is generated from the same tables: compositor binds with their global remaps, every global row and its bypass, the toggle chord, North, Start, the half-capture chord, the system layer and the nav / room tables |
| Super+G, Super+Shift+G, Super+Alt+G | ShaderGlass toggle, cycle, setup (in the room: CRT toggle and picker) |
| Super+1..0, Super+Shift+1..0 | workspace, move to workspace (emitted as literal binds, so the gate audits each one) |
| Super+PageUp / Super+PageDown | previous / next workspace (rows `workspace-prev` / `workspace-next`) |
| Super+F12 | Hypr3D room |
| Print, Super+Shift+S / Shift+Print / Alt+Print / Ctrl+Print | screenshot region / output / window / all (bypass Super+Ctrl+Print over captured apps and VMs; Print keeps exactly one handle) |
| Ctrl+Alt+Shift+T / A / G / M | terminal / AI / agents / system monitor |
| Super+Ctrl+= / - / 0, Super+Ctrl+wheel | session scale (live over captured apps and VMs) |
| Super+Ctrl+P / F / M | VM passthrough latch / VM fullscreen / Looking Glass command key (held) |
| Ctrl+Super (press both, release, no other key) | the tmux-os launcher (section 4.2): the focused terminal's tmux-os client, else a new terminal |
| tmux `Ctrl-b` + one key | MiOS-Tmux prefix table (section 4.1); `Ctrl-b Space` opens the tmux-os launcher |
| tmux Alt+Space | the tmux-os launcher without the prefix: the `console.tmux` key of the `app-drawer` row, in every Tmux OS client |
| tmux Shift+Enter | agent accept |
| tmux command `mios-menu` | the MiOS menu (the same items as the right-click menu), centred: `tmux -L <socket_name> mios-menu`. The controller opens it without a prefix key |

Every tmux action is also reachable from the MiOS menu with arrows and Enter, so the
punctuation and Shift prefix keys are accelerators, not requirements. POSIX signals, Readline
editing and the tmux prefix belong to the terminal. `reserved_terminal` lists the chords
that no host binding may take there, including `Ctrl+B` (tmux prefix) and `Ctrl+S` (flow
control). Do not turn either into a global host interception.

### 4.1 MiOS-Tmux (tier 3, terminal context)

MiOS-Tmux is the tier-3 owner of `[keybindings].tmux_prefix` (Ctrl+B). Every
tmux-os binding is in the **prefix table**: the prefix, then one key. A second
step after the prefix cannot shadow a `reserved_terminal` chord, so the prefix
table may use any key. The **root table** holds only:

- `[keybindings.agent].accept_chord` (Shift+Enter);
- the right-click menus, which are mouse events;
- the `console.tmux` key of each registry row that has one (shipped: Alt+Space on the
  `app-drawer` row). Such a key needs Ctrl or Alt, because a bare key is the pane's typing.

`mios-unit-gen keybindings` refuses a root key that normalises to a
`reserved_terminal` chord. The prefix itself is exempt, because it is the
tier-3 owner's own chord. `mios-gate keybind-collisions` applies the same rule.

Terminals never deliver SUPER chords to tmux, but only because Hyprland grabs
the bound chords first. Kitty and foot can report Super under the kitty keyboard
protocol, so SUPER is never a tmux key.

Everything is projected from `mios.toml` into
`/usr/share/mios/tmux/mios-keys.tmux.conf`:

| SSOT | Projects |
|---|---|
| `[keybindings.tmux].bindings` | each row: `key`, `command` or `menu`, `note` (shown by `Ctrl+B ?`), optional `repeat`, `platforms`, `managed = "refuse"` |
| `[keybindings.tmux].menu_key`, `launcher_key` | `Space` (MiOS menu) and `e` (Apps and TUIs) |
| `[keybindings.tmux.float]` | `*` new native floating pane, `` ` `` float shell toggle, `F` float or dock the pane |
| `[[keybindings.tmux.menus]]` | the menus, as command aliases `mios-menu-ID` and console variants `mios-menu-ID-vt`, and the key table `mios-menu-ID` (row key -> row command) |
| `[keybindings.tmux.launcher]` | the launcher popup on `Space` and `e` (`miosd launcher`) |
| `[keybindings.agent].accept_key` | `Enter`: accept the agent prompt without extended keys |
| `[[terminal.tuis]]`, `[terminal.tui_launcher]` | the Apps and TUIs menu, also listed by `miosd sessions` |

| After Ctrl+B | Action |
|---|---|
| `Space` | the tmux-os launcher (section 4.2); with `[keybindings.tmux.launcher].enabled = false` the MiOS menu |
| `e` | the tmux-os launcher on its first app; with the launcher off the Apps and TUIs menu |
| `` ` `` / `*` / `F` | float shell toggle / new floating pane / float or dock the pane |
| `h j k l`, arrows | select a pane (arrows repeat) |
| `H J K L` | resize the pane by 5 |
| `s` / `v` | split below / right, keeping the directory |
| `t` / `c` | new window, keeping the directory |
| `n` / `p`, `0`-`9` | next / previous window, window N |
| `(` / `)` | previous / next session, skipping hidden sessions |
| `w` | choose a window or pane |
| `z`, `y` or `[`, `PgUp` / `PgDn` | zoom, copy mode, scroll back / forward |
| `]` / `=` | paste / choose a buffer |
| `,` / `$` | rename the window / session |
| `x` / `&` | kill the pane / window: a Yes/No menu that starts on No |
| `!`, `{` / `}`, `q` | break the pane out, swap panes, show pane numbers |
| `a` / `g` / `m` | MiOS AI / agents / system monitor |
| `o` / `f` | next pane or agent / compact or automatic AI view |
| `Enter` | accept the agent prompt |
| `Tab` / `b` | send Shift+Tab / send the prefix |
| `:` / `?` / `d` | command prompt / list keys / detach |

**Menus.** Titles are centred and `{ header = "TEXT" }` rows group the items under
a centred, disabled heading (the arrows skip it). Every menu starts on its first item. Up/Down (or k/j), Home/End,
PgUp/PgDn, Enter, Esc or q, and the item's shortcut letter drive it. A
controller or MCP can drive it through `send-keys -c CLIENT -K`. A menu opened
by right-click also takes mouse clicks. Menus opened by a key are keyboard-only:
tmux ignores the starting item of a menu that handles the mouse (`-M`), and
Enter must choose an item without a mouse. The
controller's `tmux:menu` verb is client-exact: it runs
`tmux -L <socket> send-keys -c <client> -K <prefix> <menu_key>`, and the
server publishes those two key words as `@mios-menu-keys`
(`tmux show -sv @mios-menu-keys` prints `C-b Space`). The `mios-menu` command
alias opens the same menu by name from the command prompt, but it cannot be
aimed at a client: tmux appends CLI arguments to an alias's expansion, so run
from outside tmux it opens on whichever client tmux picks. A
client shorter than `[keybindings.tmux].menu_min_client_rows` gets
`menu_too_small_message` instead of a silently dropped menu.

**Linux console.** A client whose `TERM` matches `[theme.tmux.console].terms`
(or one that is not UTF-8) is a console client. It gets ASCII status glyphs,
`single` borders and the named colours of `[theme.tmux.console]`. Status
formats are evaluated per client, so a console client and a desktop client in
the same session each see their own variant. SSH phones that send `linux` are
re-declared as `[theme.tmux].remote_term` first, so they are not console
clients.

**Managed AI workspaces.** In panes of a managed AI workspace (the relay owns
their layout):

- `*` opens the float shell instead of a native float;
- `F`, `!`, `{` and `}` refuse with `managed_refusal_message`;
- the matching menu items are disabled.

Floating panes cannot be resized from the keyboard (a tmux limit). The mouse
moves and resizes them, and zoom (`z`) hides them.

**Controller.** The bindings-final design owns the controller: the `tmux:`
verbs, the `key:` namespace and console nav. MiOS-Tmux guarantees the prefix
targets those tables send (`h j k l p n t f w y z Space PPage NPage ( )`) and the
`mios-menu` alias. mios-controls validates `[keybindings.global]`; the tmux
generator validates `[keybindings.tmux]`; neither reinterprets the other's
table.

### 4.2 The tmux-os launcher

`miosd launcher` is the launcher for everything in tmux-os: one centred popup
(`[keybindings.tmux.launcher]`) with grouped sections under headers, an aligned
key column, and two columns once the popup is `two_column_min_width` wide.

| Section | Rows |
|---|---|
| Running | every window and native floating pane of the visible sessions, and the float-shell panes |
| AI and agents | `[[keybindings.actions]]` (their prefix keys) |
| Apps | one section per `[terminal.tui_launcher].sections` group with an installed TUI |
| Tmux-OS, Pane, Window, Session | the rows of the generated menus named in `menu_sections` |

It opens from `Ctrl-b Space`, `Ctrl-b e` (on the first app), the controller's
Guide tap in a tmux-os terminal or on a VT (the `tmux:menu` verb of `terminal_tmux`
and `console_tmux`; it sends `Ctrl-b Space` to that client), `mios-terminal --launcher`, and from
anywhere on the desktop with **Ctrl+Super**: press both, in either order, and
release them with no other key between. The `tmux-os-launcher` row of
`[keybindings.global]` has `trigger = "release"`, so the generator binds all four
modifier keys (`Super_L/R`, `Control_L/R`, with Super and Ctrl held) as release
handles. Only the first release fires, and none fires once another key was
pressed, so every `Super+Ctrl+<key>` binding still works. The row is on
`bypass_mod`, so it is an escape handle and works over captured apps and VMs.
If the focused window runs a tmux-os client, the launcher opens on that client.
Otherwise a new terminal enters the bare Tmux-OS session and opens it there.

| Input | Keyboard | Mouse | Controller (nav projection) |
|---|---|---|---|
| Move | arrows; Left/Right switch columns | wheel | d-pad, left stick (wheel) |
| Page | PgUp / PgDn, Home / End | | triggers (`tmux:key p` / `n`) |
| Next section | Shift+Tab | | West held |
| Open | Enter, Space, the row's key | left click | South (A) |
| Options | Tab, Shift+Enter, Menu, Shift+F10 | right click | West (X), South held |
| Back / close | Esc, `q`, Ctrl+C | click outside | East (B), East held |
| Open the launcher | `Ctrl-b Space`, Ctrl+Super | | Guide tap |

The controller column is what the mios-inputd nav projection (`terminal_tmux`,
`console_tmux`) delivers: plain keys, wheel events and `tmux:` verbs. The
launcher reads nothing from the pad itself, so every row also works from a
keyboard, a mouse or `send-keys -c CLIENT -K`.
Start and the bumpers keep their contract meaning everywhere (cursor mode,
ShaderGlass; section 3), so the launcher pages with the triggers and opens from
the Guide tap. On a VT Start is the same cursor toggle (the console pointer) and
the bumpers are consumed, because ShaderGlass has no VT.

**Options** of a running instance: go to it; pop it out to its own desktop window
(it moves into a new session `popout_session_prefix` + its name and a new
`desktop_terminal` attaches to it; without a desktop the session name is shown);
float the pane or tile (dock) it; move it to another window or a new one; move
its window to another session or a new one; rename the window; close it after a
confirmation that starts on No. Options of an app: open it the usual way, as a
popup, as a window, as a floating pane, or in its own desktop window. Rows that
cannot apply (managed AI workspace panes, a window with a single pane to float)
are disabled, not hidden.

`pick` (the popup) changes nothing itself. It writes the chosen steps to a 0600
file under `$XDG_RUNTIME_DIR/mios-launcher` and exits, and `open` runs them on
the same client once the popup has closed. So a choice that opens another popup
or menu (a popup TUI, the float shell, a kill confirmation) works, and every
step names its client. Menu rows run through the generated key table of their
menu (`switch-client -c CLIENT -T mios-menu-ID`, then the row's key).
`miosd launcher list [--width N]` prints the sections (and the drawn screen)
for scripts and tests.

**Nested sessions.** With `[desktop.nested].selector = true` (the default) the
terminal of a nested MiOS session opens the TUI session selector (`miosd
sessions`) of the session's own tmux namespace: its instances, the TUIs, the
apps and a new Tmux-OS session. It never attaches a tmux-os session straight
away. `selector_tailnet = true` also lists the tailnet nodes.

### 4.3 Mouse, touchpad and touchscreen

A registry row binds the other pointing devices in its own columns (`mouse`, `touchpad`,
`touch`). The matrix at the top lists the shipped bindings. How each device is realized:

- A mouse chord is an ordinary compositor bind and follows the row's contexts like a
  keyboard chord.
- A touchpad gesture is one `hl.gesture` in the generated `hyprland.lua`. It runs once, when
  the fingers lift, and never when the compositor reports the swipe as cancelled. The
  compositor skips it while a client holds a keyboard-shortcuts inhibitor, unless it is
  the row's `bypass` gesture or carries the bypass modifier.
- The compositor binds no touchscreen gestures, so the shell senses the one that exists:
  the strip under the dock (`DockHotZone.qml`) reports one contact that starts on it and
  ends at least a dock height higher. The strip exists only while a row's `touch` column
  states `touch:edge:bottom:up`. A touchscreen gesture that starts anywhere else (such as a
  3-finger swipe down) has no realizer, and the gate reports a row that declares one.
- Every gesture goes through the same policy as the chords (`MIOS_INPUT_POLICY.gesture`):
  the row's contexts and passthrough, and in captured apps and VM passthrough only a
  gesture the row marks as a bypass.
- One gesture has one row in every context: the compositor registers a gesture once, so the
  gate reports a second row on the same fingers, modifiers and direction. Opposite
  directions on one axis are two gestures.

## 5. Binding data and normalization

The row fields, the device columns and their token grammar are in "The binding table" at the
top. A missing `scope` means `host`. `scope = "app"` documents an application-owned shortcut
and never installs a host interception.

Literal compositor binds are audited without a row. Add a row only to give a chord a
bypass or contexts.

`tools/native/mios-resolver/src/keybindings.rs` owns chord normalization for both the
daemon and the gate:
- Keyboard modifiers are ordered `SUPER`, `CTRL`, `ALT`, `SHIFT`, then side-specific
  `LEFTCTRL` / `RIGHTCTRL`. `RIGHTCTRL` never collapses into `CTRL`.
- Keyboard names normalize to lower case.
- Controller names keep their `BTN_*` spelling and are sorted. Aliases normalize to the
  same physical code. `BTN_X` is `BTN_NORTH` and `BTN_Y` is `BTN_WEST`, so on drivers
  that are not positional, check the physical layout with `observe`.
- Multi-step sequences use `chord_sep`.

The shared test vectors are in `/usr/share/mios/keybinds/chord-vectors.json`.

`action_argv` holds direct executable argument vectors. The gate requires every
`quickshell:` and `mios:` action to have an entry there or in `planned_actions`.
`planned_actions` never dispatches. `native_actions` declares the Looking Glass hold
handler that Hyprland realizes synchronously. Chord release, focus loss and configuration
reload release the held key.

The compositor projection owns its own binding handles. Ordinary host bindings yield in
VM and app-capture contexts, and bypasses use `dont_inhibit` and `submap_universal`.
VM commands revalidate address, PID and class in the compositor transaction:
- Looking Glass uses the configured escape keysym.
- X11 FreeRDP uses its native Right Ctrl escape.
- Other clients get host fullscreen without guessing their capture protocol.

A sent escape is reported as `native_command_sent`. The client's capture state remains
unknown.

## 6. The bridge (mios-inputd)

The Rust daemon is `tools/native/mios-inputd`, installed as `/usr/libexec/mios/mios-inputd`
and built by the native build workflow (static-linkage policy).

The user service runs `serve`. In bridge mode the daemon owns each physical gamepad
evdev node (`exclusive_grab = true`) and forwards captured input through one `mios-vctl-*`
virtual gamepad. The virtual pointer (`mios-vctl-pointer`, with both wheels) and the
virtual keyboard (`mios-vctl-keyboard`) are separate devices. udev classifies the keyboard
as a keyboard before the `mios-vctl-*` rule that hides the virtual pads from libinput.
Every `key:` action is one atomic stroke (modifiers, key, release), so no virtual key is
ever left held. The strokes are US key codes; mios-gen pins the device
(`virtual_keyboard`) to `virtual_keyboard_layout` with a per-device compositor rule, so a
non-US session layout never reinterprets them. `tmux:` actions run against the tmux client found under the focused
terminal (by `/proc`, with no process spawned per focus change), on that client's own
server socket. The daemon:
- excludes its own outputs from discovery;
- rejects a duplicate bridge;
- releases held keys and timers on any change of context, profile or owner, on a Guide
  press, on disconnect and on a dropped evdev frame;
- resynchronizes after drops;
- never opens a node that a live nested session holds (`[desktop.nested].registry_dir`),
  hands one over when a session claims it later, and never owns a seat's agent pad;
- applies the SSOT quirk table to each pad it opens (`observe` and `bridge` log the
  matching quirks).

Each physical controller has its own chord state, so two controllers can never form one
chord. A game's rumble on the clone plays on the grabbed pad (up to
`clone_ff_effects_max` effects). The pad's raw HID node (hidraw) is not forwarded: while
the bridge owns pads (`exclusive_grab`), udev keeps the session off a pad's hidraw node
(`72-mios-input-hidraw.rules`, decided by `mios-inputd hidraw-claim`), so Steam Input and
SDL read the pad only through its clone instead of twice. That holds for nodes created
after the rule is installed: replug the pad, or run
`udevadm trigger --action=change --subsystem-match=hidraw` once.

`serve` never starts a second pad owner:
- It exits 0 when the SSOT disables the bridge (`enabled = false` or
  `exclusive_grab = false`), including when a reload disables it.
- It idles when the user has no graphical seat session or no `/dev/uinput` or
  `/dev/input` access (SSH-only logins, containers), re-checking every `scan_ms`.
- On a bridge error it exits non-zero, and systemd restarts it under the unit's start
  limit (`StartLimitIntervalSec=60`, `StartLimitBurst=5`).
- `recovery_argv` is retired: `check` rejects it if a tier plants it. The legacy
  `mios-gamepad-hypr3d` daemon has no unit; run by hand, the bridge refuses to share
  pads with it.

The kernel releases grabs when a descriptor closes, including after the process is
killed. See the kernel's [event protocol](https://docs.kernel.org/input/event-codes.html)
and [uinput interface](https://docs.kernel.org/input/uinput.html).

## 7. Runtime inspection and verification

```sh
/usr/libexec/mios/mios-inputd check
/usr/libexec/mios/mios-inputd map
/usr/libexec/mios/mios-inputd normalize 'SUPER_CTRL+Space'
/usr/libexec/mios/mios-inputd observe --seconds 10
/usr/libexec/mios/mios-inputd context            # focused window, "released", "controller_owner": app|mios
/usr/libexec/mios/mios-inputd window on          # the North capture transaction (on|fullscreen|off)
/usr/bin/mios-gate keybind-collisions --root /   # rows, columns, generated session, the matrix in this file
/usr/bin/mios-gen keymap-overlay                 # every row as the Super+Escape overlay lists it
/usr/bin/mios-controls list                      # effective bindings with their device columns
```

- `map` emits only the input configuration, never unrelated TOML credentials.
- `keymap-overlay` prints one row per binding: `keys` and `label`, one column
  per device (`keyboard`, `mouse`, `touch`, `touchpad`, `controller`,
  `console`: the binding text, or `"none"`) and `device`, the column `keys`
  belongs to. The theme bridge passes the rows through unchanged, so the
  overlay and the compositor binds read the same registry rows.
- `replay` takes bounded JSON events on stdin and reports the routed app and pointer
  input, the named actions and the 68-byte Hypr3D state. It does not execute commands.
- Invalid configuration replacements keep the last validated policy.
- `window` runs the same ownership transaction as North (`on`, `fullscreen`) and the held
  L3+R3 (`off`) against the focused window of the compositor named by
  `HYPRLAND_INSTANCE_SIGNATURE`, for any window kind.

Run the real executable tests with explicit candidate paths:

```sh
MIOS_CONTROLS=/path/to/mios-controls MIOS_GEN=/path/to/mios-gen python3 /tests/test-mios-controls.py
(cd /src/mios-rs && cargo test -p mios-tests hyprland_and_3d)   # Super+Escape overlay
MIOS_UNIT_GEN=/path/to/mios-unit-gen python3 /tests/test-tmux-menu-alias.py  # mios-menu, VT mouse
python3 /tests/test-dock-touch-edge.py                                    # touchscreen bottom-edge swipe (needs node)
MIOSD=/path/to/miosd python3 /tests/test-session-selector-controller.py   # Tab = new session
(cd /src/mios-rs && MIOS_LIVE_NESTED=1 cargo test -p mios-tests hyprland_and_3d_live)   # keys in a nested session
MIOS_INPUTD_BIN=/path/to/mios-inputd \
  MIOS_INPUTD_SSOT=/usr/share/mios/mios.toml \
  MIOS_INPUTD_UINPUT_TEST=1 python3 /tests/test-mios-inputd.py
# ownership contract (capture/release, half-capture, tags, serve); the OLD pair runs the negative controls
MIOS_INPUTD_BIN=/path/to/mios-inputd MIOS_INPUTD_OLD_BIN=/path/to/pre-I1/mios-inputd \
  MIOS_INPUTD_OLD_SSOT=/path/to/pre-I1/mios.toml MIOS_INPUTD_UNIT_TEST=1 python3 /tests/test-inputd-ownership.py
# live, in an owned nested session driven by a private uinput pad (xpad and DualSense layouts)
# (MIOS_NATIVE_BIN_DIR names the folder of the built mios-inputd; also run MIOS_CASE="a stick moves" for the room,
# and MIOS_CASE="an earlier" with the OLD pair above for the control)
(cd /src/mios-rs && MIOS_LIVE_NESTED=1 MIOS_CASE=captured cargo test -p mios-tests hyprland_and_3d_live)
# Guide layer, quirk table, agent pad and nested passthrough (fixture pads and a fake compositor)
MIOS_INPUTD_BIN=/path/to/mios-inputd MIOS_INPUTD_OLD_BIN=/path/to/pre-I4/mios-inputd \
  MIOS_INPUTD_OLD_SSOT=/path/to/pre-I4/mios.toml MIOS_INPUTD_UINPUT_TEST=1 python3 /tests/test-inputd-platform.py
# live: the agent pad walks and turns the Hypr3D camera of an owned nested PiP session
MIOS_LIVE_NESTED=1 MIOS_INPUTD_BIN=/path/to/mios-inputd python3 /tests/test-inputd-vpad-live.py
```

If the gate binary is missing, the collision tests fail instead of skipping.
- **Positive controls** check the actual vendor TOML and the Lua projection.
- **Negative controls** plant collisions, terminal steals, VM leaks, invalid bypasses,
  missing or duplicate Lua bindings, and a missing SSOT.

The gate reports dynamic Lua bindings separately. It does not audit live
shortcut-inhibition behavior. The controller completeness audit, in which every input ×
MiOS-owned context maps to an action or `"none"`, runs in the gate and in `mios-controls
check`. It also checks the nav value grammar (`""` and `"app"` are rejected), `inherits`
cycles, `tmux:key` against the bound prefix keys, console rows (only `key:`, `tmux:` and
`mios:graphical-vt` act on a VT), and that the toggle chord, the half-capture chord and the
room buttons do not overlap. `console` is never in a row's default contexts, so a
compositor bind is not active on a VT. Two literal compositor binds on one chord are a
finding (no double binds).
