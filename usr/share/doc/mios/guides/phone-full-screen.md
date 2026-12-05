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
- Only the small **Back** button keeps clear of the island and the home bar, so
  you can always tap it. It fades after three seconds; tap it to bring it back.
- You still sign in: first to the Portal, then once to Guacamole.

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
5. The first time, Guacamole asks for its own sign-in: your MiOS user name and
   the Guacamole password. That is the first of the secrets.env keys
   `[guacamole].login_password_keys` lists that is set: your MiOS password,
   unless a Guacamole password of its own was set.

## Android (Chrome)

1. In Chrome, open `https://<machine>.<tailnet>.ts.net/` and sign in.
2. Tap the **⋮** menu, then **Install app** (on some phones **Add to Home
   screen**, then **Install**).
3. Open **MiOS** from the app drawer or home screen. It has no status bar and no
   navigation bar. Swipe in from an edge to see them for a moment.
4. Go to **Remote desktops**, open a machine, and tap **Full screen**.
5. Sign in to Guacamole once, as on the iPhone.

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

The Full-screen and Browser stream links show only when Guacamole has a login
(a `[guacamole].login_password_keys` secret is set) and its
`[tailscale.serve.routes.guacamole]` route is on. Without them the session has
no browser stream, and the Portal lists the native addresses only.

The Full screen page opens only from the Portal itself, a bookmark or the Home
Screen app. A link on another website takes you to Remote desktops instead, so
a session that would sign someone out still asks you first.

## Using the desktop

- **Touch:** tap to click, drag to move the pointer, two fingers to scroll or
  right-click. Guacamole's menu switches between touchpad and touchscreen mode.
- **Guacamole's menu:** swipe right from the left edge of the screen.
- **On-screen keyboard:** in Guacamole's menu, choose **Input method > Text
  input** (or **On-screen keyboard**). The keyboard covers the bottom of the
  desktop; the desktop keeps its size, so nothing jumps while you type.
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

## Not yet checked on a phone

This was built and tested on the machines only (the page, its size calculation
and the sign-in). Please check on the iPhone and the Android phone: the island
and home bar areas are covered, rotation resizes, the keyboard opens from
Guacamole's menu, and Moonlight's full-screen choices are named as above in
your version.
