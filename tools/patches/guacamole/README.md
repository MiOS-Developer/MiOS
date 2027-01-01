<!-- AI-hint: Patches that give guacd a configured CA and X509Plain for the private WayVNC desktop. -->
# Guacamole private MiOS desktop over WayVNC

The stock guacd 1.6.0 VNC client cannot supply a CA to X509Plain.
These patches add an operator-configured trust anchor and require X509Plain
only for the configured VNC endpoint. WayVNC still uses PAM. Passwords
omitted from the connection are prompted interactively after TLS.
The browser-facing catalog and other transports stay unchanged.

## Reproduce and validate

1. Check out Apache guacamole-server at
   `1f664e08feae6e7d15d8146b78acab2e6fb470ae`. Apply
   `guacamole-vnc-x509.patch` and copy `mios-libvnc-x509-plain.patch`
   into its root. The patched Dockerfile checks out LibVNCServer
   at `9b54b1ec32731bd23158ca014dc18014db4194c3`.
2. Build the upstream Dockerfile with Podman. Set build arguments
   `LIBVNCCLIENT_OPTS=-DWITH_GNUTLS=OFF -DWITH_OPENSSL=ON -DWITH_EXAMPLES=OFF -DWITH_TESTS=OFF`,
   `WITH_FREERDP=2.11.7`, and `WITH_LIBWEBSOCKETS=v4.3.5`.
3. To preserve the stock MiOS guacd dependencies, overlay only
   the versioned `/opt/guacamole/lib/libvncclient.so.*` that build produced and
   `/opt/guacamole/lib/libguac-client-vnc.so.0.0.0` from that build onto
   the exact stock image. Check the overlay links correctly against that
   image and run the check below against an isolated guacd bound to
   loopback port 34822. Generate a disposable certificate/key
   (`cert.pem` / `key.pem`, SAN `localhost`) for the check's fake WayVNC
   backend at port 34823. Never use real credentials.

   ```sh
   cd src/mios-rs
   MIOS_GUACD=127.0.0.1:34822 MIOS_GUACD_VNC_PORT=34823 MIOS_GUACD_CERT_DIR=/path/to/cert-and-key \
       cargo test -p mios-tests -- --ignored --nocapture patched_guacd
   ```

   Start guacd with `MIOS_GUAC_VNC_X509_CA_FILE` set to the CA that signed
   the certificate, `MIOS_GUAC_VNC_X509_HOST=localhost`,
   `MIOS_GUAC_VNC_X509_CONNECT_HOST=127.0.0.1` and
   `MIOS_GUAC_VNC_X509_CONNECT_PORT=34823`. One run takes about a minute and
   goes through every situation named below
   (`src/mios-rs/mios-tests/src/remote_desktop_streaming/guacamole.rs`).
4. For a local production target, set `MIOS_GUAC_VNC_X509_CONNECT_HOST` and
   `MIOS_GUAC_VNC_X509_CONNECT_PORT` to the exact generated target and
   `MIOS_GUAC_VNC_X509_HOST` to the trusted WayVNC certificate's DNS SAN.
   Resolve that name to the same endpoint in the guacd container only.
   Mount only the verified public CA certificate read-only and configure
   its absolute in-container path through `MIOS_GUAC_VNC_X509_CA_FILE`.
   Keep raw guacd traffic private to the web application.

One host, several listeners (the private desktop on `[ports].vnc` and the
shared screen on `[ports].vnc_live`): the CONNECT_HOST/CONNECT_PORT pin
covers exactly one port, so the shared screen gets no CA and its TLS
handshake fails. Instead leave `MIOS_GUAC_VNC_X509_CONNECT_HOST`/`_PORT` unset,
keep `MIOS_GUAC_VNC_X509_HOST` = the certificate's DNS SAN, map that name
to loopback in the pod (`AddHost=<san>:127.0.0.1`), and set
`[guacamole].local_vnc_hostname = "<san>"` in the host's mios.toml. Every
local VNC connection is then rendered with that host name and the patch's
host-name branch requires and verifies X509Plain for all of them.

For a rollback, remove only the host-specific Quadlet override and restart
guacd with the stock image. Do not disable certificate validation or PAM.

## B550: authentication succeeds but the browser says unreachable

Two failures can happen after a correct password; distinguish them in
the private WayVNC journal before considering any account changes:

- If the launcher says there is no live Hyprland session and then
  disconnects the client, check for a site-level `[remote.vnc]` override
  that forces `mode = "mirror"`. Use `mode = "own"` and `output = ""`
  for the private listener, which should attach to `HEADLESS-MIOS`.
  The explicitly shared live-screen service is a separate listener.
- If the private output attaches but WayVNC crashes in a Mesa GBM buffer
  map on the first frame, set `capture_dmabuf = false` in the B550
  `[remote.vnc]` host config. It uses CPU capture instead. Verify the
  private service starts without `-g`, TLS still verifies, and a browser
  sign-in receives the desktop. This setting is a host workaround, not
  a fleet-wide default. Restart only the private WayVNC service during
  verification, not the compositor or the shared live-screen service.
- If software capture stays up but NeatVNC reports an unknown display
  ID after Guacamole connects, disable client-driven desktop resize for
  the private MiOS Guacamole connection. On the B550 Portal use
  `[guacamole.sessions.mios.parameters]` with
  `"disable-display-resize" = true`, and confirm the generated VNC
  mapping contains it. The browser can scale the existing framebuffer
  without changing the compositor's display mode.

The LibVNCClient patch preserves the display ID advertised by WayVNC on
resize. `tests/fixtures/guacamole/resize-wire.c` checks that a normal
size request carries that ID and zeroed header padding. After the
correction passes both resize and TLS tests, systems without the private
software-capture fallback can use the detected browser dimensions.

Guacamole 1.6.0 has its own size-request implementation, separate from
LibVNCClient; it must also send the existing display ID. The Guacamole
patch corrects this path. The check runs the secure sign-in and normal
framebuffer negotiation through guacd, then asserts that its browser-size
request carries the full display ID.

A resize can also be refused after the display ID has been accepted.
NeatVNC echoes the proposed dimensions in the refusal, not the dimensions
of the active display. LibVNCClient must drain that layout without adopting
it. The check's `RefuseResize` sends a refusal followed by pixels at
the original dimensions and requires the next incremental framebuffer
request to use those original dimensions.

If live video drops immediately after an accepted high-DPI resize, the
private connection can temporarily use browser fitting instead. Validate
the generated private mapping and reload the gateway only after checking
that no sessions are active. Check the active connection, not just the
file: a portal session using an older configuration can still issue a
resize. The check's `Fit` verifies that a viewport with
different dimensions receives frames at the existing server resolution
without sending RFB SetDesktopSize.

For a private software-capture site, the generator now automatically sets
`encodings = "raw"` and `"disable-display-resize" = true` only when
`[remote.vnc]` explicitly has `mode = "own"` and `capture_dmabuf = false`.
A host that sets either key in `[guacamole.sessions.mios.parameters]` keeps its own value.
Only the local loopback `mios` VNC mapping receives the fallback. Other
MiOS nodes, shared screens, GNOME, and SSH keep their settings. Nothing
changes TLS, PAM, or browser compression. On upgrade, remove any earlier
site-wide `[guacamole.sessions.mios.parameters]` overrides for these two
keys once the new generator is in use, so peers do not inherit the old
override. Verify the generated mapping contains both keys on the local
private connection and no password when configured to prompt.

`Fit` with `raw` asserts that only raw framebuffer encoding is negotiated,
that the browser receives a complete desktop layer picture, and that the next
framebuffer request retains its original dimensions. This uses a synthetic
local WayVNC peer rather than testing the actual B550 compositor or browser.
With `moves` it requires a browser pointer event to reach the VNC peer and a
changed desktop image to come back before disconnecting. The first image alone
is not evidence that a mobile session stays interactive. The longest run has
20 distinct pointer coordinates and 20 changed complete images across at least
40 seconds, with no backend resize. A pass covers the guacd-to-RFB protocol and
image output, not the Portal WebSocket or drawing and touch in an installed
iPhone app.

When guacd reports a generic failure after the VNC connection opens, its
operator log can additionally report an allowlisted RFB receive reason
such as unsupported framebuffer encoding, TLS read failure or backend
closure. The browser still gets its original generic upstream error. The
operator log never copies peer strings, credentials or input from this
diagnostic. After the check's `UnknownEncoding`, verify that guacd's log
contains "unknown framebuffer encoding
(detail=12345)" for the synthetic codec. This is a diagnosis step, not a
workaround for a live decode or transport failure.

For an OpenSSL TLS read failure, the operator log can include the numeric
SSL error class, OpenSSL reason code and actual socket errno (when the
class is SSL_ERROR_SYSCALL). The legacy mapped errno and return behavior
remain unchanged. These numeric fields distinguish a transport error
from a TLS protocol error; no record or OpenSSL error text is copied.
The check's `Reset` causes a synthetic TCP reset within an
authenticated loopback RFB read; confirm the numeric SSL_ERROR_SYSCALL
class (5) is recorded and the browser still sees a generic upstream
error.
By comparison, `Close` sends ordinary TLS close_notify
during a loopback frame read; it should log "backend closed the stream"
rather than a syscall or protocol error.

### Video failure after successful Ed25519 SFTP

On OpenSSL 1.1.1u, successful libssh2 parsing of an OpenSSH Ed25519 private
key can leave a thread-local PEM error (library 9, function 144, reason
108: PEM_GET_NAME / PEM_R_NO_START_LINE). On the same guacd worker an
ordinary VNC read can then be misclassified by SSL_get_error as a fatal
TLS protocol error. The OpenSSL backend now clears the thread error
queue immediately before SSL_read/SSL_write, as the OpenSSL API
requires, not afterward. Errors from the current call still reach the
existing error handler. Certificate, hostname, PAM and SSH key
validation are unchanged; no TLS settings or SFTP permissions change.

Reproduction: run the matching WayVNC build detached on a spare loopback
port, attach it to a dedicated headless compositor on its authenticated
client event, and use an ephemeral CA and account. Enable SFTP to a
separate loopback fixture with a pinned SSH host key and an ephemeral
OpenSSH Ed25519 **private-key** login (a password-only SFTP check does not
reproduce this). The previous image logged SSL_ERROR_SSL/reason 108
after initializing graphics. The repaired image produced a real
1280-by-720 desktop-layer PNG and exposed the SFTP filesystem. Also
confirm changing either trust pin prevents video and the synthetic
TLS reset case still yields an upstream error.

### B550: first frame appears but the installed phone app freezes

Measure several seconds of browser WebSocket traffic and check continuing
Guacamole sync acknowledgements before calling the stream interactive. In
a 390×844 comparison, the animated desktop at 1320×2392 and 30 Hz reached
about 44 Mb/s of payload. The same private output at 840×1818 and 15 Hz
filled the portrait viewport and sampled about 5 Mb/s with continued
sync acknowledgements. Those are browser observations, not a measurement
or sign-off on physical iPhone Safari.

This is a reversible mitigation for the private, single-output desktop;
it is not automatic guest resolution. Do not change the shared physical
screen, restart the gateway, or remove TLS or PAM to apply it. Keep the
original mode available for rollback, and do not change an occupied
private session. Before making the mitigation persistent, verify touch
and sustained rendering on the phone. A future adaptive path must not
resize the shared screen or override another viewer's session.
