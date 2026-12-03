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
