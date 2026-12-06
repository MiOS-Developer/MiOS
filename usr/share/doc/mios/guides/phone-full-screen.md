<!-- AI-hint: Owner guide to remote desktops over the whole iPhone or Android screen: the Portal installed as a web app, its Full screen page (Guacamole behind the Portal sign-in, sized to the screen and rotation), the [portal.app] settings, and Moonlight with Sunshine. -->
<!-- AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, usr/lib/mios/ts/portal/desktops.ts, usr/share/mios/mios.toml [portal.app] [guacamole] [remote.sunshine] [streaming.hosts.mios-sunshine], usr/share/doc/mios/guides/guacamole-connections.md -->

# Remote desktops on the whole phone screen

The Windows App stops at the edges Apple keeps free in portrait (on the owner's
iPhone 1100 x 2080; "Use Home Indicator Area" works only in landscape). MiOS
fills whatever size a program asks for, so MiOS's own browser path asks for the
whole screen: the Portal installed as an app, and its **Full screen** button on
the Remote desktops page.

What you get:

- The remote desktop is drawn under the Dynamic Island (or notch) and the home
  bar, from corner to corner.
- It is as large as the screen in real pixels (an iPhone 15 Pro Max in portrait:
  1290 x 2796), and it changes size when you turn the phone.
- Only a small toolbar keeps clear of the island and the home bar, so you can
  always tap it. It folds to a **⋯** handle after three seconds
  (`[portal.app].toolbar_hide_ms`); tap the handle to open it again.
- You sign in once, to the Portal. The Portal then signs you in to Guacamole
  with the same MiOS username and password (the owner only: see below).

## iPhone (Safari)

1. In Safari, open your machine's Portal: `https://<machine>.<tailnet>.ts.net/`
   and sign in.
2. Tap **Share**, then **Add to Home Screen**. Leave **Open as Web App** on and
   tap **Add**.
3. Open **MiOS** from the Home Screen. Sign in again: the Home Screen app keeps
   its own sign-in, apart from Safari's.
4. Go to **Remote desktops**, open a machine, and tap **Full screen** on the
   session you want. (**Browser stream** opens Guacamole's own page instead, with
   the edges kept free.)
5. Guacamole opens the session without asking again: the Portal signed you in
   with your MiOS username and password (`mios-credential apply` gives
   Guacamole that password: the `guacamole` surface). If Guacamole still asks,
   its login is not rendered yet: see "When Guacamole asks" below.

## Android (Chrome)

1. In Chrome, open `https://<machine>.<tailnet>.ts.net/` and sign in.
2. Tap the **⋮** menu, then **Install app** (on some phones **Add to Home
   screen**, then **Install**).
3. Open **MiOS** from the app drawer or home screen. It has no status bar and no
   navigation bar. Swipe in from an edge to see them for a moment.
4. Go to **Remote desktops**, open a machine, and tap **Full screen**.
5. The session opens without a second sign-in, as on the iPhone.

In a normal Chrome tab (not installed), the page shows a **Full screen** button
next to **Back** that hides Chrome's bars until you swipe.

The **Full screen** button shows on every device: phones, tablets and
computers.

## The addresses, listed in the Portal

Under every session on **Remote desktops**, the Portal lists each way in as an
address with a **Copy** button, so you can type or paste it on another device:

- **Full-screen link**: `https://<machine>.<tailnet>.ts.net/portal/desktop?c=<id>`,
  the page above. `<id>` names the Guacamole connection: base64 of
  `<session>@<machine>`, a zero byte, `c`, a zero byte, and the
  `[guacamole].data_source`. Bookmark it, or paste it into the browser's
  address bar on another device. Adding this page to the Home Screen installs
  the Portal app instead (the app always starts at the Portal); in the app, open
  it with **Remote desktops > Full screen**.
- **Browser stream link**: Guacamole's own page for the same session.
- **RDP address**: `host:port` for the Windows App, Remmina or any RDP client.
- **VNC address** and **Moonlight host**: `host:port` for those clients.

Every address comes from the machine itself (`miosd remote-session resolve`,
from `[remote.sessions]`, `[remote.rdp]` and the tailnet's own names), never
from a list typed by hand. **tailnet only** marks an address that works only on
a device signed in to your tailnet.

- **RDP service name**: `rdp-gnome.<tailnet>.ts.net:8340` for GNOME, the
  Tailscale Service that carries the same server (`[tailscale.services]`): it
  stays the same address whichever machine serves it.

The browser stream goes through the Portal's own address
(`https://<machine>.<tailnet>.ts.net/portal/proxy/<[ports].guacamole_web>/guacamole/#/client/<id>`)
while Guacamole has no tailnet route of its own (the owner's choice: Guacamole
only behind the Portal's sign-in; `[guacamole].portal_route`, `portal_proxy`).
With `[tailscale.serve.routes.guacamole]` on, or the Tailscale Service carrying
it, the stream uses that address instead.

### Served on this machine

The same page lists the other web apps of the machine (`[portal.home].served`:
Open WebUI, the IDE, Guacamole, Cockpit), each at its address (its Tailscale
Service, else its route on the machine's name, else the Portal's proxy) with
**Copy** and a **QR code**: scan it with the phone's camera to open it there.

### The Portal as an app

At the bottom: the Portal's own address with Copy and its QR code, and how each
platform installs it (`[portal.app].install_steps`).

### Who gets which desktop

Only the owner gets the screen of the machine (`[portal.app].owner_only_sessions`)
and the browser desktops (Guacamole has one login, the owner's). Everyone else
sees the RDP and app ways into a desktop of their own.

The Full screen page opens only from the Portal itself, a bookmark or the Home
Screen app. A link on another website takes you to Remote desktops instead, so
a session that would sign someone out still asks you first.

## Using the desktop

The toolbar (tap **⋯**):

- **Keyboard:** opens the phone's own keyboard; what you type goes to the
  desktop (Return and Backspace too). Tap it again to close the keyboard. The
  desktop keeps its size, so nothing jumps while you type.
- **Touchpad / Direct touch:** switches how your finger works; each phone keeps
  its choice (`[portal.app].touch_mode` is the first one).
  - **Touchpad:** the finger moves the pointer, tap clicks, two fingers scroll,
    two-finger tap right-clicks, pinch zooms.
  - **Direct touch:** the pointer is where you touch, tap clicks, press and hold
    right-clicks.
- **Files:** uploads files from the phone into your own home on that machine
  (`Downloads`, `[guacamole.files]`). **Menu** opens Guacamole's menu, where
  you browse your home and download files, and use the clipboard.
- **Reconnect:** opens the session again. It also happens by itself when the
  network comes back, when you return to the app, and every
  `[portal.app].reconnect_s` seconds while the connection has ended.
- **Full screen:** in a browser tab only, hides the browser's bars.
- **Microphone:** a red **● Microphone** shows while an app on the desktop
  records. The browser's microphone reaches the desktop only then
  (GNOME and Windows, RDP: `enable-audio-input`); it is closed again when the
  app stops.
- **Sound:** GNOME and Windows (RDP) play their sound in the browser.

Guacamole's own menu also opens by swiping right from the left edge.
- **Turn the phone:** the desktop takes the new shape after a moment. Lock the
  phone's rotation if you do not want that.
- **Back:** leaves the desktop and returns to Remote desktops. The session itself
  keeps running on the machine.

Which sessions follow the screen size:

- **GNOME** and **Windows** (RDP): yes, Guacamole asks for the new size each
  time (`resize-method = "display-update"`).
- **MiOS** (your own desktop without a screen, VNC): MiOS takes any size it is
  given; whether Guacamole sends it depends on Guacamole's VNC resize
  support in the Guacamole version that runs. If it does not, the desktop stays
  at its first size and is shown whole.
- **MiOS, the shared screen:** never. It is the machine's real screen.

## Settings

All in `[portal.app]` of `mios.toml` (a change applies when the Portal restarts):

| Setting | What it does |
|---|---|
| `display` | `"fullscreen"`: no status or navigation bar on Android. `"standalone"`: they stay. The iPhone app is edge to edge either way. |
| `orientation` | `"any"`, `"portrait"` or `"landscape"` for the installed app. |
| `theme_color`, `background_color` | Which `[colors]` entry colours the app's frame and its start screen. |
| `stream_max_width_px`, `stream_max_height_px` | The largest desktop the Full screen page asks for, in real pixels. A larger screen gets a smaller desktop stretched to fit. |
| `name`, `short_name` | The app's name, and the name under its icon. |
| `toolbar_hide_ms` | How long the toolbar stays open without a touch. |
| `touch_mode` | `"touchpad"` or `"direct"`: how a finger works at first. |
| `reconnect_s` | How often an ended connection reconnects by itself (0 = only when the network or the app comes back). |
| `guacamole_sign_in_timeout_s` | How long the Portal waits for Guacamole's sign-in. |
| `owner_only_sessions` | Sessions only the owner sees (the screen of the machine). |
| `install_steps` | The per-platform install steps the Portal shows. |

After changing `display` or the colours, remove the app from the phone and add it
again: phones read these only when the app is installed.

## Moonlight (iPhone and Android) with MiOS's Sunshine

Moonlight is the fastest way to see a machine's **real screen** (games, video).
MiOS's Sunshine streams that screen as it is: Sunshine does not change the
machine's screen to fit the phone, so the picture has the shape of the machine's
monitor (usually wide, 16:9).

1. Pair once: in Moonlight add the host `<machine>.<tailnet>.ts.net` and start
   pairing. Moonlight shows a PIN; give it to MiOS with
   `miosd stream pair --host <machine> --pin <PIN>` on any MiOS machine (or the
   session selector's **Options > Pair a Moonlight client**). Sunshine's own web
   page is never needed.
2. **Hold the phone sideways.** A wide picture fills a phone screen best in
   landscape.
3. **Android:** Moonlight's **Settings > Video resolution**: pick **Native
   Full-Screen**, which also uses the area around the camera. To lose the black
   bars as well, turn on **Stretch video to full-screen** (the picture is then
   slightly stretched).
4. **iPhone:** in Moonlight's settings pick the resolution that covers the whole
   screen (named **Full** in recent versions, not **Safe Area**). Moonlight keeps
   the picture's shape, so a 16:9 screen shows thin bars on a taller iPhone.
5. Open **Desktop**.

For a desktop that is exactly the shape of the phone, use **Full screen** in the
Portal (above): that desktop is made for the phone, Moonlight's is the
machine's own.

## When Guacamole asks

Guacamole has a login once `mios-credential apply guacamole` has written your
password (root, on that machine) and Guacamole has started again; the timer
does both by itself, Guacamole's restart waiting until nobody is connected to
it. While it waits, the Portal says so at the top of the page. The same goes for
the IDE (code-server): a new password reaches it as soon as no IDE tab is open.

## What the browser cannot do yet

- **Camera:** a browser desktop gets no camera. Guacamole has no camera channel,
  so the page never asks for one. The phone's camera reaches a desktop over the
  Windows App (RDP to `[ports].rdp`), and only while an app uses it.
- **Microphone and sound in the MiOS desktops (VNC):** VNC carries neither.
  They work in GNOME and Windows (RDP), and over the Windows App.
- **Files without the key:** file transfer needs the `MIOS_GUACAMOLE_SSH_KEY`
  key pair in secrets.env (the one the tmux-os browser terminal uses); without
  it the desktops open without Files.

## Not yet checked on a phone

This was built and tested on the machines only (the page, its size calculation,
the Portal's sign-in to Guacamole against a stand-in, the keyboard's keys).
Please check on the iPhone and the Android phone: the island and home bar areas
are covered, rotation resizes, Keyboard types, Touchpad and Direct touch switch,
Files uploads, the microphone light, and Moonlight's full-screen choices are
named as above in your version.
