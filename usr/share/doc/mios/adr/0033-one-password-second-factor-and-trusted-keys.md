<!-- AI-hint: ADR-0033 (accepted; on main only the second factor of task auth, shipped off by [security.sign_in].mode = "off"): one password for every MiOS sign-in on every machine, always with a second factor (FIDO2 key, TOTP code, or an approval prompt on the owner's other screens); two trusted USB keys whose removal locks the screen and shuts the machine down after a grace time; a 48-hour mesh rule that shuts every Blade/Node down with locked disks; FIDO2 disk unlock, recovery codes shown once, and an in-place encryption tool that only plans and asks. Above all: how nobody, the owner included, is locked out by a bug. Read it before touching PAM, the Portal sign-in, USBGuard key rules, LUKS keyslots or anything that shuts a machine down. -->
<!-- AI-related: usr/lib/pam.d/, etc/pam.d/greetd, usr/lib/ssh/sshd_config.d/50-mios-hardened.conf, usr/lib/mios/agent-pipe/mios_pipe/auth.py, usr/lib/mios/agent-pipe/mios_pipe/devices.py, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, usr/lib/mios/agent-pipe/mios_pipe/approvals.py, usr/lib/mios/mios_sign_in.py, usr/lib/mios/pam/pam_mios_approve.c, usr/share/mios/quickshell/ApprovalPrompt.qml, usr/libexec/mios/mios-sign-in-helper, usr/libexec/mios/db/mios-login-db.py, usr/libexec/mios/mios-credential, usr/lib/mios/mios_credentials.py, usr/libexec/mios/mios-usbguard, etc/usbguard/rules.conf, usr/lib/usbguard/usbguard-daemon.conf, usr/libexec/mios/mios-luks-enroll, usr/libexec/mios/sec/mios-luks-rotate, usr/libexec/mios/sec/fido2_enroll.py, usr/libexec/mios/sec/fido2_manager.py, usr/share/mios/quickshell/PolkitPrompt.qml, etc/xdg/hypr/hypridle.conf, usr/share/mios/mios.toml [identity] [auth] [shared_login] [security.sign_in] [security.credential_apply] [security.operator_tier] [security.usb_approvals] [security.disk_encryption] [security.luks] [security.luks_rotate] [storage.backup] -->
---
adr: 0033
title: "One password with a second factor everywhere, trusted USB keys, and a 48-hour mesh rule that nobody can be locked out by"
status: accepted
date: 2026-12-05
deciders: [operator, ai-pair]
tags: [security, pam, fido2, totp, approval, usbguard, luks, logind, mesh, lockout-safety]
laws: [1, 7, 8, 11, 13]
ssot_keys: [identity, auth, shared_login, security.sign_in, security.credential_apply, security.operator_tier, security.usb_approvals, security.luks, security.luks_rotate, storage.backup]
related_ws: [WS-BLADE]
supersedes: []
superseded_by: []
---

# ADR-0033: One password with a second factor everywhere, trusted USB keys, and a 48-hour mesh rule that nobody can be locked out by

## Status

**Accepted** on 5 December 2026 as a decision. The design is the owner's (5 December, 03:10, in
`OWNER-DECISIONS-20261204.md`); this record decides how it is built and how it stays safe.
In the owner's words: "same password everywhere with secure dual-factor auth with second devices
notifications and prompts for auth and connections as well as USBGuard trusted USB device/key
device (that also shuts down and encrypts the Blade/Node(s) localhost boot disk(s)) with a 48Hr
outage encrypting all Blades/Nodes on the mesh (SSOT Adjusts)".

**What is on main (December 2026), and what is not.** The second factor of task `auth` (D2, D3) was
ported by hand from the old b550 rescue lineage onto main, which signs in through greetd + tuigreet
and the shared login database (`[shared_login]`); GDM is never used. It ships **off**:
`[security.sign_in].mode = "off"` is the vendor default, so every PAM stack stays exactly as the image
has it, the Portal asks the password alone, and `mios-sign-in.socket` and `mios-sign-in-helper.socket`
are preset disabled. On main:

- `usr/lib/mios/mios_sign_in.py` (`mios-credential sign-in check|render`) renders the substack
  `mios-second-factor` from `[security.sign_in]` and switches the listed services' stacks (greetd,
  login, hyprlock, cockpit, mios-rdp, wayvnc, mios-remote-login) only when mode is not `"off"`; the
  image ships the substack rendered for `"off"` (the password alone), and no image stack includes it.
- `usr/lib/mios/pam/pam_mios_approve.c` (the approval/notice PAM module, built and tested from source
  by `src/mios-rs/mios-tests/src/security_accounts/sign_in.rs`; not yet compiled into the image, so `"on"` is refused until it is
  installed), `usr/libexec/mios/mios-sign-in-helper` and its socket/service units,
  `usr/lib/mios/agent-pipe/mios_pipe/approvals.py` (requests, notices, the TOTP enrolment page
  `/portal/second-factor`, the Portal's own second step `/portal/second-step`) and
  `usr/share/mios/quickshell/ApprovalPrompt.qml`. With mode `"off"` the approval routes refuse, the
  desktop list answers `off` without asking the database, and the dialog looks once a minute.
- `mios-credential apply second_factor` (in `[security.credential_apply].surfaces`) copies the one
  code app per person from the shared login database (table `second_factor`, created by
  `[shared_login].additions`) into PAM's root-only code files; it does nothing while mode is `"off"`.

Not on main, on purpose:

- **D1.3 (the owner's password hash written from every machine's Portal, surface `login_db`)** and the
  `guacamole` surface: separate owner-risk decisions, not part of this port.
- **D1.4 (code-server and Guacamole only behind the Portal's gate, `through_portal`)**: main serves
  the IDE behind the Portal's sign-in through its own doors (`mios-ide-web.socket`,
  `mios_pipe/routing/portal_person.py`); the old `gate.py` would duplicate that. `sign-in check` still
  names tailnet routes whose own login takes the password alone.
- **The container `mios-home`** (the old branch's move of the sign-in into a container): main has
  no such container; approvals.py asks the login database through `mios_pipe/auth.py` directly.
- **hyprlock's `placeholder_text = $PAMPROMPT`**: a visible change of the lock screen, left to the
  step that switches a machine to `"dry-run"` or `"on"`; without it hyprlock's code question is
  invisible.
- **Task `keys` (D4-D9)**: planned, not built.

Findings of the first build that still hold: `hyprlock` and `wayvnc` run as the person, so they reach
neither PAM's root-only code file nor the Portal's root-only socket; `pam_mios_approve.so` asks the
root helper `mios-sign-in-helper` there (socket-activated, one root process per question), which
answers only for the account the kernel names for the connection, only for the person's own listed
services, and only with that account's right password. `alwaysok` is never used (a dry run lets in
through pam_mios_approve's `dry_run`); one-field services are `mios-rdp` and `wayvnc`; requests are
opened only while a screen of the person is open and unlocked, else the sign-in hears at once that
nobody can answer. On a running machine `render` writes the substack to `/etc/pam.d/mios-second-factor`
and nothing under `/usr`, so an image update cannot put the vendor's mode back over the machine's.
`"on"` is refused while a module of a listed method is missing, while the root helper is missing
with hyprlock or wayvnc listed, or while the owner (uid 1000) has no code app in that machine's store.
Over the tailnet a code app can only be replaced with a code of the current one; the first is set up
in front of a machine. The approval list answers only to the machine's own loopback name (no DNS
rebinding). One TOTP secret per person serves all machines (owner, 5 December 04:50), kept with the
password hashes in the shared login database and never in mios.toml.

## Context

What MiOS had when this was decided (base `mios-wf-update8`, installed on the B550 and the X570):

- **Passwords.** `[identity].default_password`, set by the owner in the user tier, is the one
  login password ("the one stored secret"). `mios-credential apply` already reconciles it to
  `portal`, `forge`, `code_server`, `owui`, `shadow` and the SSH key block
  (`[security.credential_apply].surfaces`). Cockpit, RDP (`mios-rdp`), VNC (`wayvnc`) and the remote
  greeter use PAM (`password-auth`), so they follow `shadow`. Guacamole reads its own secrets
  (`[guacamole].login_password_keys`). The shared login database (`[shared_login]`) holds the
  people and their password hashes; the Portal checks a tailnet sign-in against it
  (`mios_pipe/auth.py tailnet_login`). Branch `mios-wf-secure-home` moves that check into the
  container `mios-home`; branch `mios-wf-owui-accounts` makes Open WebUI trust the Portal's sign-in.
- **No second factor anywhere.** PAM stacks are `pam_unix` only. SSH is public key only
  (`AuthenticationMethods publickey`, `PasswordAuthentication no`).
- **Approval by number already exists** for Portal devices (`mios_pipe/devices.py`): a device
  shows a number, the person enters it where they are signed in. The desktop has a MiOS dialog
  for polkit (`PolkitPrompt.qml`).
- **USBGuard** runs with `ImplicitPolicyTarget=block`, but `etc/usbguard/rules.conf` allows whole
  interface classes (hubs, HID, **mass storage**, smart cards, wireless) and the NanoKVM
  (`3346:1009`) without limits. So a FIDO2 key (HID) and any USB stick are already allowed;
  "enrolled" can only mean *recognised*, not *let in*. Machines share exact device rules, signed
  with each machine's SSH host key over mesh SSH (`mios-usbguard --sync-peers`,
  `[security.usb_approvals]`). The daemon's IPC is open to `root` and `wheel`.
- **Disks.** B550: `sdd3` is LUKS2 (LVM, XFS root, unlocked at boot through `rd.luks.uuid=`);
  `/boot` (XFS) and the ESP are plain; other disks are NTFS, XFS and ext4, plus a removable stick.
  `[security.disk_encryption]` defaults to `mode = "tpm2"` and `recovery = true` ("generate and
  store"). `mios-luks-enroll --interactive` enrols on the controlling terminal only and never
  captures what it prints. `mios-luks-rotate` (timer enabled) takes keys on its command line and
  keeps LUKS header backups in `/var/lib/mios/luks-headers`; it acts only on devices listed in
  `[security.luks_rotate]`.
- **X570** runs Windows; MiOS lives in a WSL guest (no USB, no USBGuard: its USB units carry
  `ConditionVirtualization=!wsl`).
- **Locking.** `hypridle` runs `hyprlock` when logind asks a session to lock.

Checked against upstream documentation on this Fedora 45 host (systemd 262, cryptsetup 2.8.9,
usbguard 1.1.4, libfido2 1.17) and the projects' own pages:

| Fact | Source |
|---|---|
| `systemd-cryptenroll` enrols `--fido2-device`, `--password`, `--recovery-key`; FIDO2 asks for the key's PIN and a touch by default (`--fido2-with-client-pin=yes`, `--fido2-with-user-presence=yes`); `--unlock-fido2-device=auto` unlocks with the key to enrol something else; `--wipe-slot=` takes numbers or `password`, `recovery`, `tpm2`, `fido2`. A recovery key is printed once, also as a QR code. | `systemd-cryptenroll(1)` |
| With several FIDO2 tokens enrolled, systemd tries each, so keep one token per disk plus password and recovery. | `systemd-cryptenroll(1)`, LIMITATIONS |
| crypttab `fido2-device=auto`; `token-timeout=` (default 30 s) then falls back to the password; the root disk takes the same options as `rd.luks.options=<UUID>=...`. dracut ships module `73fido2`. | `crypttab(5)`, `systemd-cryptsetup-generator(8)`, `/usr/lib/dracut/modules.d` |
| In-place encryption: `cryptsetup reencrypt --encrypt --reduce-device-size 32m` needs the last 32 MiB of the device free, i.e. the file system shrunk first (or a detached `--header`). With `--init-only` and a name it is used, mounted through the new mapping, while `--resume-only` finishes online. SIGINT/SIGTERM are safe; a crash is repaired at the next open. No confidentiality until it finishes. "ALWAYS BE SURE YOU HAVE RELIABLE BACKUP". | `cryptsetup-reencrypt(8)` |
| USBGuard rules match `id`, `serial`, `hash` (descriptors, includes the serial), `parent-hash`, `with-interface`, and carry a `label`. IPC rights per user or group in `IPCAccessControlFiles`: `Devices=list,listen` is enough to watch insertions and removals. | `usbguard-rules.conf(5)`, `usbguard-daemon.conf(5)` |
| logind `LockSessions()` asks every session to lock. `ScheduleShutdown()` takes a wall-clock time (microseconds since the epoch) and has `dry-poweroff`. | `org.freedesktop.login1(5)` |
| pam_u2f: `origin` defaults to `pam://$HOSTNAME` (so one credential works on all machines only with one fixed `origin`); `authfile=` absolute; `cue`; `userpresence`, `pinverification`, `userverification`; `nouserok` lets unmapped users in; `alwaysok` lets everybody in ("presentation mode"). Fedora package `pam-u2f`, BSD-2-Clause. | developers.yubico.com/pam-u2f, `pam_u2f(8)` |
| pam_google_authenticator: `secret=` path, `user=`, `forward_pass` (password and code in one field, passed on to `use_first_pass`), `nullok`, `grace_period`. Fedora package `google-authenticator`, Apache-2.0. (`pam_oath` is GPL-3.0: not used.) | google-authenticator-libpam README, Fedora metadata |
| `fido2-assert -G -t up=false` gets an assertion without a touch: proof that a known credential is on the key, without asking the person. `fido2-cred -c` sets credential protection. Fedora `fido2-tools`, BSD-2-Clause. | `fido2-assert(1)`, `fido2-cred(1)` |

## Decision

### D1. One password, synced everywhere by mios-credential

1. The owner's password stays `[identity].default_password` in the user tier, the one stored
   secret. Every MiOS sign-in uses it: Linux (console, greeter, lock screen), the Portal,
   Open WebUI, code-server, Forge, Cockpit, Guacamole, RDP and VNC, on every machine.
2. `mios-credential apply` stays the only thing that writes it anywhere. It gains the surfaces
   still missing: `guacamole` (its file login takes the operator credential, as Forge does) and
   `login_db` (the owner's row in the shared login database gets the same hash, so the Portal of
   every machine checks the same password). Cockpit, RDP, VNC and the greeters follow `shadow`.
3. **Between machines** the password travels as a hash, never as text: the machine where the owner
   changes it writes the hash to the shared login database; every other machine's
   `mios-credential-apply.timer` takes that hash for `shadow` and its own services. A machine
   that cannot reach the database keeps the last hash it had, so the old password keeps working
   there; the Settings page says which machines still have the old one.
4. Web services do not each get a second factor of their own. They trust the Portal's sign-in:
   Open WebUI by the Portal's header (`mios-wf-owui-accounts`); code-server and Guacamole behind the
   Portal's gate (`through_portal = true`, built: the tailnet reaches them only through the Portal's
   sign-in, their own login is the machine's); Forge by the Portal as its OAuth/OpenID provider or
   header login, once built; until then it keeps its own login with the stack of D2.

### D2. Always a second factor: key, code, or approval

A sign-in needs the password **and** one of:

| Factor | Where it works | How |
|---|---|---|
| **FIDO2 key**, touched | the machine the key is plugged into | `pam_u2f`, `origin=pam://mios` and `appid=pam://mios` on every machine (one credential for all), `authfile=` an absolute root-owned file rendered from `[security.sign_in]`, `userpresence=1`, `pinverification=0` (the password is the knowledge factor), `cue`. Never `nouserok`, never `alwaysok` outside dry run. |
| **TOTP code** (authenticator app) | everywhere, also offline and over the NanoKVM | `pam_google_authenticator`, one secret per person for all machines (owner, 5 December 04:50). It lives with the password hashes in the shared login database (table `second_factor`) and is copied to each machine like the password (`mios-credential apply second_factor`), rendered root-only (0400) for PAM, so a lone machine still checks codes. hyprlock and wayvnc, which run as the person, have it checked by the root helper `mios-sign-in-helper`. `forward_pass` where a client has one field only (RDP, VNC, Guacamole, Cockpit): the password followed by the six digits. |
| **Approval prompt** on the owner's other MiOS screens | wherever another owner session is open and unlocked | see D3. |

The PAM order, in one new substack `mios-second-factor` included only by the sign-in services
named in `[security.sign_in].services`:

1. `pam_unix` **requisite**: nothing else runs, and no prompt appears anywhere, until the password
   is right.
2. `pam_u2f` (only when a key is plugged in here), then the code, then the approval: the first
   that succeeds ends the stack. An empty code asks the other screens.
3. Single-field services are the one exception to the order: `pam_google_authenticator
   forward_pass` reads the field first and hands the password part to `pam_unix use_first_pass`,
   which stays requisite before any approval. The exact control flags of both orders are proven
   by PAM-conversation tests, not by reading.

`system-auth` and `password-auth` stay unchanged, so `sudo`, `su`, cron and `unix_chkpwd` are not
touched (whether `sudo` gets the second factor is an owner question). **SSH keeps public keys
only.** It is the owner's way in when anything else fails (D6); the owner's FIDO2 key is added as
an SSH key (`sk-ssh-ed25519`, touch). Password SSH with a second factor exists as a setting,
`ssh_password`, off.

**Notifications.** Every successful sign-in and every remote connection (SSH, RDP, VNC,
Guacamole, Portal) shows on the owner's other screens: who, which service, which machine, from
which device (Tailscale's name for it). No phone push: no push service is used.

### D3. The approval prompt

1. A sign-in that asks for approval goes to the local Portal (its root-only socket). The Portal
   writes the request into the shared login database (`portal_code`, as device numbers do
   today). It counts only when the save is confirmed, like every sign-in check.
2. The Portal of every other machine shows it in each **unlocked** owner desktop session with a
   MiOS dialog beside `PolkitPrompt.qml`: who (account), what (service), where (machine, and the
   device from `tailscale whois`), when, and "**someone typed your password correctly**".
   A locked screen shows only "1 sign-in is waiting".
3. **Number matching** where the client can show text (console, greeter, lock screen, Portal,
   SSH, Cockpit): the sign-in shows two digits, the owner picks the same two of three in the
   dialog. RDP and VNC cannot show text; their prompt says so, and
   `approval_without_number = false` refuses them.
4. **Allow** is a save in the database; **Deny** or silence for `approval_timeout_s` is a no.
   At most `approval_max_pending` requests per source; more are refused without a prompt.
5. PAM reaches it through a small module `pam_mios_approve.so` (permissive licence) that opens the
   request, shows the number through the PAM conversation, waits, and returns success only for
   a confirmed Allow. When the database does not answer, the approval is a no, and the key or a
   code still works.

### D4. Trusted USB keys and presence

1. **Two keys**, enrolled once by `mios-keys enrol` with the key in hand:
   - the **FIDO2 key**: an exact USBGuard rule (`id`, `hash`, `serial` when it has one) with
     `label "mios-key:fido2"`, plus a presence credential made with `fido2-cred` (credential ID
     and public key are not secrets and go to the host tier, `[security.keys.fido2]`);
   - the **ordinary stick**: an exact rule with `id`, `serial` and `hash`, `label "mios-key:stick"`.
   The rules spread to the other machines through the existing signed USB approval sync
   (`mios-usb-approvals`), which takes a rule with one of these two labels as an exact rule, the FIDO2
   key's also without a serial (owner, 5 December 04:50).
   **The serial and the hash are readable by the owner's login only** (owner default, 5 December 04:50).
   So the rules are not in the settings every login reads: `mios-keys enrol` writes them to
   `[security.keys].usb_rules_file` (`root:<the owner's own group> 0640`; `0600` when that group has other
   members), the host tier gets only the presence credential, the world-readable presence record carries
   no rule, the signed USB approval list is `0640` the same way, and logs name a key by its label.
   `mios-keys enrol --copy` reads the other machine's `usb_rules_file` over mesh SSH as the owner's login.
2. **Presence** is read by one system service, `mios-keys`, through USBGuard IPC with
   `Devices=list,listen` only. The FIDO2 key counts as present only after a silent assertion
   (`up=false`) with its presence credential, which a key of the same model cannot answer. The
   stick counts by its rule match; a copy with the same serial and descriptors would pass, so it
   never opens anything, and `presence` can be narrowed to the FIDO2 key alone. The NanoKVM and
   MiOS-Field sticks never count as keys.
3. A machine is **keyed** while at least one key of `presence` is plugged in.

### D5. Key removed: lock now, shut down after grace

1. Keyed to unkeyed (an edge, never a state): **only screens a person can sit at lock** (owner,
   5 December 04:50): each session of a type in `screen_types` (a desktop on a seat; RDP and VNC show
   that same desktop) or a PAM service in `screen_services` (greetd, which starts only desktops, also when
   logind is not told their type and records "tty"; a remote desktop of its own) that is not
   locked yet gets `lock-session` at once; one that has not locked after a few seconds is ended.
   **Console, Cockpit, SSH and a remote desktop that is already locked are spared until the
   shutdown.** A lock screen belongs to a session of its own login by logind's session scope or `XDG_SESSION_ID`
   (never another account's: any process may call itself `hyprlock`), so a locked
   remote desktop never makes the desktop on the seat look locked. When logind cannot list its
   sessions or describe one of them, `LockSessions()` asks all.
2. A countdown of `removal_grace_min` starts, shown on every screen with **Cancel**. When a key
   comes back to this machine, or the owner cancels (D6.2), it stops. At zero: `systemctl
   poweroff`. A machine that boots without a key does not start this countdown; only D7 applies.
3. Unlocking the lock screen is a sign-in (D2). The disks lock because the machine is off; MiOS
   never suspends or hibernates instead, because a sleeping machine keeps its disk keys in memory.

### D6. Nobody is locked out by a bug

1. **Off is the vendor default, dry run comes first.** `[security.keys].mode` and
   `[security.sign_in].mode` are `"off"`, `"dry-run"` or `"on"`, vendor default `"off"` on main
   (decided `"dry-run"`; main ships every new sign-in behaviour off). A machine goes `"dry-run"`
   before `"on"`. In dry run everything is tracked,
   logged and shown ("would lock now", "would shut down at …", "this sign-in would have been
   refused") and nothing is locked, shut down or refused; `pam_u2f` runs with `alwaysok`, the
   code and the approval are asked but a failure still lets in. Only the owner switches a
   machine to `"on"`, one machine at a time, in the host tier via the Settings page's root helper
   after a fresh sign-in with a second factor, or `sudo` on the machine.
2. **Cancel from any signed-in screen.** Every unlocked owner desktop, the Portal (signed in with a
   second factor), and SSH (`mios-keys cancel`) can cancel a pending removal shutdown of any
   machine and postpone the 48-hour rule for the whole mesh: **no shutdown for `postpone_h` from now**
   (owner, 5 December 04:50; never less than was left). A cancel is a record
   signed with that machine's SSH host key and travels with the presence records (D7), so it
   arrives within `exchange_interval_s`; validation keeps `removal_grace_min` well above that.
3. **No clock can jump the 48 hours.** Countdowns run on `CLOCK_BOOTTIME`, never the wall clock
   (and never logind's `ScheduleShutdown`, which takes a wall-clock time). The 48 hours are
   48 hours of a machine running without news of a key; the count is saved every minute and
   continues after a restart. A lost minute only makes a shutdown later. Peer records are judged
   by the peer's own boot clock (D7.3), so no two machines' clocks are compared.
4. **Boot grace.** No shutdown by D5 or D7 within `boot_grace_min` after boot, so the owner can
   always sign in and cancel, also after a restart over the NanoKVM.
5. **The key in a machine that is off** counts as not seen. The warnings say where a key was last
   seen ("on mios-x870e, which is off since …"). A machine that shuts down with a key in it
   sends its last record first; the next boot with the key in it counts as seen.
6. **SSH and the NanoKVM always let the owner in.** `mios-keys` never touches `sshd`,
   `tailscaled`, the firewall or USBGuard's rules; public-key SSH never needs a key or a code;
   the NanoKVM rule (`allow id 3346:1009`) stays, and a test fails the build if it goes; the
   console and lock screen accept the password and a TOTP code, which the NanoKVM can type; the
   disk unlock accepts the password alone (D8). `mios.keys=off` on the kernel command line (typed
   in the boot menu over the NanoKVM) turns presence actions off for that boot.
7. **A failing guard does nothing.** If `mios-keys` crashes, cannot read USBGuard or a record, or
   reads settings that do not parse, it does not lock or shut down; it shows "key watch is not
   running" on every screen. Sign-in fails closed (a broken stack refuses), shutdown fails open.
8. **PAM changes are tested before they count:** a new stack is checked with a test sign-in of the
   owner (unprivileged) before the Settings page switches it on, and the old stack stays one
   command away (`mios-pam-fallback`).

### D7. The 48-hour mesh rule

1. Every running MiOS machine keeps "seconds since a key was last seen anywhere I know of"
   (boot clock, D6.3). Seeing a key itself sets it to 0.
2. Every `exchange_interval_s`, each machine signs its record with its SSH host key
   (`ssh-keygen -Y sign`, namespace `mios-key-presence`): machine, boot ID, keyed or not, its
   count, the boot-clock time of writing, and any cancels. Peers read it over mesh SSH as the USB
   approvals are read (`StrictHostKeyChecking=yes`, MiOS's known hosts, the machines named in
   `[security.keys].machines` and owned in the tailnet), together with the peer's current
   `/proc/uptime` and boot ID.
3. A record counts when its signature verifies, its boot ID is the peer's current one, and its
   age on the peer's own clock is below `max_record_age_s`. Then the reader takes
   `min(own count, peer count + age)`. So news of a key spreads, and losing touch with the
   machine that has the key never makes the count jump: it goes on from the last news.
4. **A lone machine counts its own.** A machine that hears nobody shuts down when its own count
   reaches `mesh_absence_h`, as the owner decided.
5. **Warnings** at each of `warn_before_min` on every MiOS screen: desktop notification and top bar
   countdown with **Cancel**, Portal banner, SSH login message and `wall`.
6. At zero every Blade/Node with `mode = "on"` powers off (D5.3). After that, each machine needs
   the key and the password, or the password alone, at its disk prompt (D8).
7. **A machine started after that shutdown without a key gets a full `postpone_h`** (owner,
   5 December 04:50): the saved state says it powered off by this rule, and its next boot starts with
   `postpone_h` left, as a postpone gives. A removal shutdown or a restart gives nothing.

### D8. Disk unlock, recovery codes, and in-place encryption

1. **Keyslots of every MiOS disk** under this regime: the FIDO2 key (its PIN and a touch), the
   **password** (alone, for the NanoKVM and a lost key), and **one recovery code**. A TPM2 slot
   without a PIN unlocks without anybody and would undo "disks stay locked", so it is wiped,
   but only after the other three have each unlocked the disk once in a test
   (`--test-passphrase`). `[security.disk_encryption].mode = "tpm2"` stays the default for
   machines outside this regime.
2. **Unlock at boot:** `fido2-device=auto,token-timeout=<token_timeout_s>`; after the timeout the
   password prompt. For the root disk as `rd.luks.options=<UUID>=...` (grubby on package
   installs like the B550, bootc kargs on image installs), with dracut's `fido2` module in the
   initramfs.
3. **Recovery codes**: one per disk, made by `systemd-cryptenroll --recovery-key` inside
   `mios-luks-enroll --interactive` on the owner's terminal, shown once (text and QR code),
   never captured, logged, stored, sent to a printer queue or kept in a header backup on a
   machine. The owner writes or prints it from the screen, then types it back once to prove it.
   `recovery = true` changes meaning from "generate and store" to "show once".
4. **When the password changes**, each disk's password slot is changed at the machine: touch the
   key (`--unlock-fido2-device=auto`), type the new password at the prompt (never through the
   environment, Law 11), test it, then wipe the old slot by number. Until then that disk still
   opens with the old password, and the Settings page says so.
5. **Header backups and rotation**: disks of this regime are never listed in
   `[security.luks_rotate].devices`, and their header backups never stay on a machine (an old
   header opens the disk with an old password). Backups go to media the owner names.
6. **In-place encryption tool** `mios-disk-encrypt`: `plan` (read-only) lists every unencrypted
   disk: file system, size, mount, whether it can shrink by 32 MiB (Btrfs online, ext4 only
   unmounted, **XFS never**: then free space after the partition, a detached header, or backup
   and reformat), whether Windows uses it (NTFS: LUKS would hide it from Windows; BitLocker is
   Windows' part), the backup status and the time it takes. `/boot`, the ESP, removable media and
   the trusted stick are never planned. `apply --disk` does **one disk at a time**, only after the
   owner approved that disk in a prompt, only with a verified backup younger than
   `backup_max_age_h`: shrink, `--init-only`, switch the mount to the mapping (for root: in the
   initramfs at the next restart), `--resume-only` online, enrol D8.1, then `plan` again.

### D9. The X570 (Windows, MiOS in WSL)

MiOS **can**: the same password and second factor for the MiOS services in the guest (Portal, Open
WebUI, code-server); approval prompts in MiOS-Dev's WSLg desktop; take part in the 48-hour rule
with signed records; lock the Windows session (`LockWorkStation` through WSL interop in the
owner's session) and shut Windows down (`shutdown.exe /s /t <s>`, cancelled by `/a`); read the
key's presence from Windows (USB ID and serial only, no FIDO2 proof) for the warnings; read
BitLocker's status with one admin prompt.

MiOS **cannot**: encrypt the Windows disk or the guest's VHDX with LUKS; make BitLocker need the
FIDO2 key (BitLocker offers TPM, TPM+PIN, TPM+startup key on a USB stick, recovery password);
add a FIDO2 key or a code to the sign-in of a local Windows account (Windows takes security keys
only for Entra ID accounts; local ones have Windows Hello PIN or biometrics); see USB in the guest.
After a 48-hour shutdown, a TPM-only BitLocker opens by itself: the X570's disk stays locked only
with TPM+PIN or TPM+startup key, which the owner sets in Windows. Until the owner says otherwise
the X570 is not a witness: a key seen only by Windows does not reset the mesh count
(`witness = false` in its host tier).

### D10. Settings (all in `usr/share/mios/mios.toml`, defaults shown)

```toml
[shared_login]
additions = "... CREATE TABLE IF NOT EXISTS second_factor ..."   # on main

[security.credential_apply]
surfaces = [..., "second_factor"]                               # on main; guacamole and login_db are not

[security.sign_in]               # task auth, on main
mode       = "off"               # off | dry-run | on, per machine, host tier
services   = ["login", "greetd", "hyprlock", "cockpit", "mios-rdp", "wayvnc", "mios-remote-login", "portal"]
methods    = ["fido2", "totp", "approval"]
ssh_password = false
approval_timeout_s = 60
approval_max_pending = 3
approval_without_number = true
notify_connections = true
totp = { digits = 6, period_s = 30, window = 1 }
fido2 = { origin = "pam://mios", user_presence = true, pin = false }

[security.keys]                  # task keys
mode     = "dry-run"             # off | dry-run | on, per machine, host tier
presence = ["fido2", "stick"]
machines = []                    # like [security.usb_approvals].machines
witness  = true                  # false on the X570
removal_grace_min   = 15
mesh_absence_h      = 48
warn_before_min     = [1440, 720, 360, 60, 10]
boot_grace_min      = 30
postpone_h          = 24
exchange_interval_s = 60
max_record_age_s    = 600
screen_types    = ["wayland", "x11", "mir"]      # D5.1: these lock on removal
screen_services = ["greetd", "mios-remote-login"]
usb_rules_file  = "/etc/mios/keys/usb-rules.toml"  # D4.1: [fido2] and [stick] usb_rule, owner's login only

[security.keys.fido2]            # host tier, written by `mios-keys enrol`; not secrets
credential_id = ""
public_key = ""

[security.disk_encryption]       # existing; task keys adds:
unlock          = ["fido2", "password", "recovery"]   # under [security.keys].mode = "on"
token_timeout_s = 30
backup_max_age_h = 24
```

## Rationale

- **Password first, factor second** means a prompt on another screen always tells the owner that
  the password is known somewhere, and nobody can fill the owner's screens with prompts without it.
- **A separate substack** keeps the second factor off `sudo`, cron and the checks programs make,
  and lets one setting switch it per service.
- **The approval rides on the login database** because it already reaches every machine, already
  confirms every save, and already holds device numbers; no new network service is opened.
- **Presence records copy the USB approval sync** (signed with host keys, read over mesh SSH, a
  machine speaks for itself) because that path is reviewed and live, and works without the
  database.
- **Boot clock instead of wall clock**: a shutdown that a time correction, a dead RTC battery or a
  forged NTP answer could bring forward would be the bug that locks the owner out.
- **The password alone opens the disks** because the owner decided it (recovery, NanoKVM). The
  key adds the second factor to sign-ins; at the disk it is a convenience.

## Alternatives considered

- **Second factor in `system-auth`.** Rejected: it would reach `sudo`, `su` and agents' sessions,
  and one mistake would lock every program out.
- **`pam_oath` for codes.** Rejected: GPL-3.0, and `google-authenticator` is shipped by Fedora
  under Apache-2.0.
- **Phone push (FCM, APNs).** Rejected by the owner.
- **logind `ScheduleShutdown`.** Rejected: wall-clock time.
- **USB serial alone as proof of the FIDO2 key.** Rejected: many keys have no serial and models
  share descriptors; a silent assertion proves the credential.
- **TPM2 auto-unlock kept beside the key.** Rejected: the disks would not stay locked.
- **Second factor on public-key SSH.** Not now: mesh automation (USB approvals, presence records,
  terminal sessions) uses those keys without a person; it would break them and the way in of D6.6.

## Consequences

- The password alone unlocks every disk; its strength is the disks' strength. The published
  default password stays refused for this regime (`mios-credential bake-hash` rules).
- Moving the key from one machine to another shuts the first one down after the grace time unless
  the owner cancels; that is the owner's design.
- When no machine with a key is running, the 48-hour rule shuts the rest down even if the key is
  safe in a drawer. Postponing is one click on any screen.
- A partitioned machine counts alone and may shut down while the key is elsewhere; it warns first.
- A cloned stick could keep machines running past 48 hours; it opens nothing. `presence` can be
  narrowed to the FIDO2 key.
- One FIDO2 key is a single point of loss; the password and the recovery codes cover it.
- `mios-luks-rotate` passes keys on its command line; it must not be used for these disks.

## Implementation

Two tasks, each on its own branch from `mios-wf-update8`, with separate files. Shared files are
only `usr/share/mios/mios.toml` (each its own table) and one loader line each in
`usr/share/mios/quickshell/Config.qml`. Tests run unprivileged with fakes of `systemctl`,
`cryptsetup`, `systemd-cryptenroll`, `usbguard`, `fido2-assert`, `loginctl` and `ssh`, on
throwaway files only (no loop devices, no root, no live PAM).

- **auth**: D1, D2, D3 and the `[security.sign_in]` table. Done when: `mios-credential apply`
  reconciles `guacamole` and `login_db`; the `mios-second-factor` substack and the service stacks
  pass PAM-conversation tests for every method and mode; the Portal sign-in asks for the second
  factor; the approval dialog and `pam_mios_approve.so` pass tests against a throwaway
  PostgreSQL; nothing in `system-auth`, `password-auth` or `sshd` changes by default.
- **keys**: D4 to D9 and the `[security.keys]` table. Done when: `mios-keys` (enrol, watch,
  status, cancel, records) passes tests for every case in D6 with a fake clock that jumps in
  both directions; dry run changes nothing; `mios-luks-enroll` enrols fido2/password/recovery
  and wipes TPM2 only after tests; `mios-disk-encrypt plan` is right for Btrfs, ext4, XFS, NTFS,
  LVM-on-LUKS, removable and the trusted stick, and `apply` refuses without approval or backup.

## Live order

Each step needs the owner's yes; each has an undo written before it runs.

1. On the B550, then the X570: `systemctl enable --now mios-sign-in.socket mios-sign-in-helper.socket`,
   restart `mios-agent-pipe.service`, install `pam_mios_approve.so`, set `[security.sign_in].mode =
   "dry-run"` in the host tier and run `mios-credential sign-in render`. Watch a few days.
2. Owner enrols the FIDO2 key, the stick and a TOTP app (`mios-keys enrol`, Settings page).
3. `[security.sign_in].mode = "on"` on the B550 with an SSH session open, then the other machines.
4. B550 root disk: add FIDO2 and recovery code, test, set `rd.luks.options`, restart at the desk.
5. `[security.keys].mode = "on"` on the B550, removal test with the owner present.
6. `mios-disk-encrypt plan` on each machine; each disk only on its own yes.
7. 48-hour rule last, once every machine is `"on"`.

## References

- Owner decisions: `~/mios-coordination/ws5/OWNER-DECISIONS-20261204.md` (5 December 03:10; login
  decisions of 4 December); `~/mios-coordination/SHARED-LOGIN.md`, `PORTAL-SIGNIN.md`.
- `systemd-cryptenroll(1)`, `crypttab(5)`, `systemd-cryptsetup-generator(8)`,
  `cryptsetup-reencrypt(8)`, `usbguard-rules.conf(5)`, `usbguard-daemon.conf(5)`, `usbguard(1)`,
  `org.freedesktop.login1(5)`, `logind.conf(5)`, `fido2-assert(1)`, `fido2-cred(1)`.
- pam_u2f: https://developers.yubico.com/pam-u2f/Manuals/pam_u2f.8.html
- google-authenticator-libpam: https://github.com/google/google-authenticator-libpam
- ADR-0016 (Blade/Node topology); `[shared_login]` in `usr/share/mios/mios.toml` (the shared login database).
