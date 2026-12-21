<!-- AI-hint: Phone access to every MiOS Blade, node and MiOS-DEV from Blink Shell on iOS over the tailnet: keys, hosts, ssh into the session selector, and each host's IDE (code-server) on its serve route or an ssh tunnel. -->
<!-- AI-related: usr/share/mios/mios.toml [remote.sessions] [identity] [ports] [tailscale.serve.routes.code_server], src/mios-rs/miosd/src/remote_sessions.rs, src/mios-rs/miosd/src/sessions.rs, usr/lib/mios/ts/portal/desktops.ts, usr/share/doc/mios/guides/blink-tmux-mobile-keys.md -->

# Blink Shell: phone access to MiOS Blades, nodes and their IDE

Blink Shell on an iPhone or iPad reaches every MiOS Blade, hosted node and
MiOS-DEV over the tailnet. `ssh <node>` opens the MiOS remote logon and then
the global session selector, the same one every MiOS login gets. Blink's own
`code <url>` command opens a host's IDE: the code-server inside `mios-agents`,
with the MiOS devcontainer workspace behind it.

How to read this guide:

- `<node>` is a host's tailnet machine name and `<tailnet>` is your tailnet's
  MagicDNS suffix. The Tailscale app lists both, as does `tailscale status` on
  any host. They are yours, so no MiOS file carries them.
- Every other value (the MiOS user, the SSH ports, the IDE's port and route)
  comes from `usr/share/mios/mios.toml`. Section 4 is generated from it, so
  read the numbers there rather than copying them from elsewhere.
- Nothing in this guide changes a host or your tailnet policy. The steps that
  do (adding a key, publishing a route, an ACL grant) say which access they need.

## 1. Install the apps

1. Install **Blink Shell** and **Tailscale** from the App Store.
2. In the Tailscale app, sign in to the tailnet your Blades and nodes are on and
   turn the VPN on. Check that the hosts are listed as connected.
3. Keep MagicDNS on (Tailscale admin console > DNS). The host names in this
   guide are MagicDNS names. Without MagicDNS, use the host's `100.x` address
   from the Tailscale app instead.

## 2. Make a key and authorize it

In Blink, run `config`, then open **Keys** and tap **+** > **New Key**. Choose
type **ED25519**, name it `mios` and save it. To copy the public half, open the
key and tap **Copy Public Key**. The private key never leaves the phone.

Authorizing the key needs access you already have, such as the host's console,
its web terminal in the Portal, or another machine whose key the host accepts.
There are two ways to do it:

- **Every host at once.** Paste the public key into the operator credential
  page, `mios.html`, under the existing SSH key field (`[auth].existing_ssh_key`).
  `mios-credential` writes it into the managed block of each host's
  `~/.ssh/authorized_keys` on its next apply. Lines outside that block are kept.
- **One host.** From a machine that already reaches the host, append the key
  outside the managed block. Use the user and port shown in section 4:

  ```bash
  # on the machine that already has access; mios.pub holds the copied public key
  ssh-copy-id -f -i mios.pub -p <ssh port> <user>@<node>.<tailnet>.ts.net
  ```

  Or, in a shell on the host itself:

  ```bash
  install -d -m 0700 ~/.ssh
  cat >> ~/.ssh/authorized_keys     # paste the public key, Enter, then Ctrl-D
  chmod 0600 ~/.ssh/authorized_keys
  ```

## 3. Add the hosts in Blink

For each Blade or node, run `config`, then open **Hosts** and tap **+**. Fill in
the fields as follows:

| Blink field | Value |
|---|---|
| Alias | `<node>` (what you type after `ssh`) |
| HostName | `<node>.<tailnet>.ts.net` (the MagicDNS name) |
| Port | the host role's SSH port, from section 4 (`[ports].ssh`; MiOS-DEV uses its Windows host's forward) |
| User | the MiOS user, from section 4 (`[identity].username`) |
| Key | `mios` |
| SSH Config | `LocalForward` from section 4, so that every `ssh <node>` also carries the IDE tunnel |

The generated block in section 4 has the same settings in `ssh_config` form,
one entry per host role. Blink's SSH Config field takes its extra lines as they are.

## 4. Per-host values (generated from the SSOT)

Each row is one host role from the session catalogue (`[remote.sessions]`): a
Blade, MiOS-DEV and a hosted node. A Windows host runs no IDE, so it has no row.

<!-- MIOS-GEN:remote-access:ide -->
| Host role | Tailnet tag | Sign in | IDE on the tailnet | IDE through an ssh tunnel |
|---|---|---|---|---|
| MiOS Blade | `tag:mios-blade` | `ssh -p 8100 user@<node>.<tailnet>.ts.net` | `code https://code-server.<tailnet>.ts.net/` (shared, on every host); this node's own while that does not answer: `https://<node>.<tailnet>.ts.net:8900/` | `ssh -L 8900:127.0.0.1:8900 -p 8100 user@<node>.<tailnet>.ts.net`, then `code http://localhost:8900/` |
| MiOS-DEV | `tag:mios-dev` | `ssh -p 22 user@<node>.<tailnet>.ts.net` (its Windows host forwards `[ports].ssh_wsl`) | tunnel only: a WSL guest runs no `tailscale serve` | `ssh -L 8900:127.0.0.1:8900 -p 22 user@<node>.<tailnet>.ts.net`, then `code http://localhost:8900/` |
| Hosted node | untagged (the default role) | `ssh -p 8100 user@<node>.<tailnet>.ts.net` | `code https://code-server.<tailnet>.ts.net/` (shared, on every host); this node's own while that does not answer: `https://<node>.<tailnet>.ts.net:8900/` | `ssh -L 8900:127.0.0.1:8900 -p 8100 user@<node>.<tailnet>.ts.net`, then `code http://localhost:8900/` |

The IDE commands run in Blink Shell; any browser opens the same URLs.

Blink `config` > Hosts, one entry per host (the SSH Config field takes the lines after `Host`):

```
# MiOS Blade
Host <node>
  HostName <node>.<tailnet>.ts.net
  User user
  Port 8100
  LocalForward 8900 127.0.0.1:8900

# MiOS-DEV
Host <node>
  HostName <node>.<tailnet>.ts.net
  User user
  Port 22
  LocalForward 8900 127.0.0.1:8900

# Hosted node
Host <node>
  HostName <node>.<tailnet>.ts.net
  User user
  Port 8100
  LocalForward 8900 127.0.0.1:8900
```

Tailnet grant this access needs (a proposal: the ACL is the operator's). The SSH ports carry the sign-in and the tunnel; tcp:8900 is the IDE route's, used once it is on:

```json
{"src": ["autogroup:owner"], "dst": ["tag:mios-blade", "tag:mios-full", "tag:mios-dev"], "ip": ["tcp:22", "tcp:8100", "tcp:8900"]}
```

<!-- derived from usr/share/mios/mios.toml [[remote.sessions.entries]] ide, [[remote.sessions.transports]], [remote.transports], [ports], [network].loopback, identity.username, [tailscale.serve.routes.code_server], [tailscale.services] -->
<!-- /MIOS-GEN:remote-access:ide -->

## 5. Connect

```bash
ssh <node>
```

An interactive SSH login runs the MiOS terminal entry (`[terminal.startup].auto_attach`).
It opens the remote logon first: tuigreet over the host's PAM, which is the single
sign-on. Then comes the **global session selector** (`miosd sessions`), which lists:

- the tmux-os sessions of every node on the tailnet;
- the apps and TUIs;
- per host, the **Remote sessions** rows: desktops, the terminal and **IDE (code-server)**.

If the login stays at a plain shell, run `mios terminal`. The phone keyboard
shortcuts, such as `Ctrl+B` then `Space` for the MiOS menu, are in
[blink-tmux-mobile-keys.md](blink-tmux-mobile-keys.md).

**mosh is not available.** The MiOS image ships no `mosh-server`, and the
tailnet-only firewall opens no mosh UDP range. Use `ssh`. When iOS drops the
connection, `ssh <node>` again: the tmux-os sessions keep running on the host,
and the selector reattaches them.

## 6. Open the IDE

The IDE is the code-server inside `mios-agents.service` (`[units].code_server`).
It listens only on the host's loopback (`[network].loopback`, `[ports].code_server`),
so a phone reaches it in one of two ways.

**On the tailnet, once the route is published.** When
`[tailscale.serve.routes.code_server]` is on and `mios-tailscale-sync` has applied
it on that host, the IDE answers at its tailnet HTTPS URL. The table in section 4
shows the URL (`https://<node>.<tailnet>.ts.net:<port>/`). In Blink, open it with:

```bash
code https://<node>.<tailnet>.ts.net:<port>/
```

**Through an ssh tunnel, which always works.** A port forward to the loopback
listener needs nothing published:

```bash
ssh -L <port>:<loopback>:<port> -p <ssh port> <user>@<node>.<tailnet>.ts.net   # keep this tab open
code http://localhost:<port>/                                                  # in a second Blink tab
```

With the `LocalForward` line in the host's Blink config, a plain `ssh <node>`
carries the tunnel too.

**From the selector.** Pick **IDE (code-server)** under a host. The selector prints:

- the tailnet link, as an OSC 8 terminal hyperlink, when the route is on;
- the ssh tunnel and the `http://localhost:<port>/` URL it opens;
- over SSH, the Blink line `code <url>`, ready to copy.

The row comes from the host's own availability probe. If code-server is not
listening there, the row is a notice that gives the reason.

**From the Portal.** On the Desktops page, open a host's card. Its
**IDE (code-server)** tile has the same links and commands, resolved by the same
catalogue (`miosd remote-session resolve --entry ide --transport code-server`).

**Older helpers.** The `snip mios-web code` helper and `usr/share/mios/blink/ssh_config`
predate this path and carry fixed addresses. Use the generated values in section 4 instead.

**Blink's `code` and Safari.** Blink's `code` command opens only addresses it
recognizes as VS Code or code-server workbenches. If it refuses the host, or the
page stays blank, open the same URL in Safari. The tunnel's
`http://localhost:<port>/` also works in Safari, but only while Blink keeps the
tunnel open. iOS suspends Blink in the background, so keep it on screen with
Split View or Slide Over.

### Signing in to code-server

code-server asks for its own login. No target, link or Portal tile carries it.

- The existing mechanism hashes the operator credential, your one `mios.html`
  login. `mios-credential` applies it to the `code_server` surface as code-server's
  `hashed-password` in the IDE home under `[paths].var_agents_dir`. That login is
  the password.
- Where the IDE service generates its own root-only secret instead, read it on
  that host as root, with the retrieval command its service defines:
  `sudo <code-server password command>`. Never paste it into a file or a chat.

## 7. Troubleshooting

| Symptom | Check |
|---|---|
| `Could not resolve hostname` | The Tailscale VPN is off on the phone, or MagicDNS is off. Use the host's `100.x` address from the Tailscale app. |
| `Connection refused` or a timeout | Wrong port: MiOS sshd is not on 22 (section 4). The firewall admits the tailnet only, so you must be on it. MiOS-DEV answers on its Windows host's forward (`[ports].ssh_wsl`, `[firewall.windows].expose`). |
| `Permission denied (publickey)` | The key is not in `~/.ssh/authorized_keys`, or the user is not `[identity].username`. If it went through `mios.html`, wait for the next credential apply. |
| Host key warning | Run `ssh-keygen -R <node>.<tailnet>.ts.net` in Blink only when you know the host was reinstalled. With `[ssh.host_ca]`, the MiOS SSH CA vouches for the host. |
| The selector does not open | `[terminal.startup].auto_attach` is off on that host. Run `mios terminal`. |
| The IDE row says unavailable | Read the reason. "nothing listens on [ports].code_server" means `mios-agents.service` is not serving: run `systemctl status mios-agents.service` on the host. |
| `code https://...` fails | The route is off, or not applied yet. `tailscale serve status` on the host lists what is published. Use the tunnel meanwhile. |
| `bind: Address already in use` | Another Blink tab already holds the forward. Close it, or forward a free local port: `ssh -L 18900:<loopback>:<port> ...`, then `code http://localhost:18900/`. |
| code-server login loops | Clear the site's data in Blink's browser, or use Safari. Then check the login described above. |

### Tailnet policy (a proposal for the operator)

The tailnet ACL belongs to the operator. The grant that phone access needs is
in the generated block above: the member devices reach the MiOS host tags on
the SSH ports and the IDE route's port. Review it and apply it in the Tailscale
admin console. `mios-tailscale-sync --policy` prints the full service policy
next to it.
