<!-- AI-hint: Handoff: the two startup-ordering repairs in [units] and how they are projected. -->
# Startup ordering repair

Owns only two `[units]` sections in `usr/share/mios/mios.toml`: the Hermes
worker path Unit section, and greenboot's network-online drop-in Unit section.
The main publisher must project their generated units in MiOS-DEV. No live
unit or runtime service was changed by this source preparation.

Lead boot `52cbd1fa-db5e-4ebf-9f6d-6c692d38c280` produced the exact cycle
`paths.target -> hermes-worker.path -> hermes-worker-firstboot.service ->
basic.target -> paths.target` (systemd's displayed After direction). Path
units implicitly precede paths.target; firstboot, an ordinary service, follows
basic.target. Removing the watcher's unnecessary After=firstboot breaks it.
The actual worker keeps both After= and Wants=firstboot, so readiness ordering
is preserved. The watcher must be activated only after the worker's existing
import gate passes; otherwise a permanently existing entrypoint with an
unready package can retrigger the path rate limit.

The same boot started greenboot at18:43:02.252Z and role application
at18:43:02.312Z. Its required role check failed at18:43:02.638Z with
“Mios-role.service is not active”; role application completed successfully
at18:43:05.558Z. Greenboot lacked an ordering dependency on the exact service
its required check consumes. Its drop-in now Wants= and After=mios-role.service
alongside network-online.target. This does not reapply or change the role.

Validation: TOML parse and `git diff --check` pass. A bounded graph check
using the actual observed implicit ordering has no cycle after the change;
reintroducing the old After edge reproduces it. The worker still has its
firstboot After+Wants and the healthcheck has the required role dependency.
Full generated-unit projection/systemd verification and authorized live
installation remain with the publisher; no host build was run.

Sanitized evidence remains in the task workspace:
`/workspace/scratch/mios-fleet-recovery/mios-x870e-new-boot-startup-audit.json`,
`mios-x870e-startup-causes.json`, and `mios-x870e-startup-guards.json`.
No secret values were emitted. Secret initialization now succeeds on this
new boot; its historical failed state needs no secret regeneration.

## GNOME Remote Desktop policy correction

The same lead boot exposed two separate MiOS policy configuration defects:

* `automation/38-selinux.sh` overrode the packaged native GRD state context
  with `xdm_var_lib_t`. Fedora45's base file_contexts maps the exact subtree
  to `gnome_remote_desktop_var_lib_t`; the daemon transitions to
  `gnome_remote_desktop_t`, which cannot access the overridden xdm directory
  type. Its fallback credentials constructor aborted even with correct DAC.
* MiOS uses layered `[ports].rdp_gnome` rather than the native3389-3399
  range. That custom port also needs the packaged
  `gnome_remote_desktop_port_t` assignment; otherwise the daemon survives but
  its RDP listener fails to bind.

Source now removes the incorrect fcontext override. A focused shared helper
resolves `[remote.gnome].port_key` through the existing getter, verifies the
native daemon bind allow, and registers only an exact generic port. An
already GRD-owned port/range is left unchanged; foreign default/local ranges
fail closed. There is no `-m`, broad allow, permissive mode, firewall edit or
route edit. SELinux-disabled guests are a no-op. Both stage38 and the existing
GNOME provisioner use the same helper; the runtime call covers host overlays
after an offline build and runs before credentials/configuration/start.

Verification: seven focused real-helper tests pass against a sanitized
native-policy fixture, including the old wrong-context negative control and
foreign range preservation. The existing GNOME provisioner integration
subset passes19 tests, including operator credential preservation, stdin-only
secret transport, failed provisioning, console GDM and WSL shapes. Shell syntax
and diff checks pass. No host compilation or broad stage38 execution occurred.

Authorized live lead repair removed only the proven MiOS local fcontext
override, restored only the no-symlink/same-filesystem state subtree, and
registered only its freshly verified SSOT TCP port. All unrelated fcontext
and port rules, credential/TLS bytes/modes/owners and Enforcing state were
preserved. One scoped daemon restart produced a stable PID, zero restarts,
the owned configured listener and a real unauthenticated RDP negotiation
response2 with HYBRID_EX protocol8. No credentials were sent by the probe.
This proves the endpoint handshake, not a user desktop login.

Private live backups and complete receipts:
`/var/backups/mios-grd-context-repair` and
`/var/backups/mios-grd-port-repair` on the lead. Sanitized cloud receipts are
`mios-x870e-grd-context-repair.json`, `mios-x870e-grd-listener-audit.json`, and
`mios-x870e-grd-port-repair.json` under the recovery scratch root. The initial
unmodified retry reproduced the constructor failure; its new failed loop was
stopped as approved, and no credential bytes were changed. Other nodes require
their own live policy/state proof before any repair; do not replay the lead
port/address/PID constants.

## Greenboot AI health loader

The supported dependency-target retry verified the settled role, watchdog,
Podman and DNS checks, then the AI check exited before any probe. Its matching
context line-only diagnostic stopped at blade.env line4: that runtime endpoint
contains a port reference absent from the system manager but present in the
later install.env. Bash nounset aborts during that expansion despite `|| true`;
the stderr redirect concealed it. The legacy snapshot also omitted the health
catalogue, so merely reordering it would silently skip the intended checks.

The checker now consumes the existing native resolver JSON (`merged` and
resolved `exports`), requires a typed health catalogue, and imports only health
and port fields. It parses the two applied role-posture fields as data and
expands references from resolved SSOT values; it never executes bridge text.
Missing config, invalid references and missing probe ports fail clearly. An
explicitly empty SSOT catalogue remains distinct from an absent catalogue.

The existing registered blade suite passes its15 prior assertions plus six
full-checker loader cases: actual probe from the unresolved role reference,
old-order fatal-exit control, absent catalogue refusal, unknown reference
refusal, command-substitution data refusal without execution, and explicit
empty catalogue. Shell syntax/diff checks pass. Live installation/trust and
another real supported-target check require coordinator serialization with
the current source rollout. No live script was replaced by this source edit.
