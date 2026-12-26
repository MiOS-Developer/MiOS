#!/usr/bin/bash
# AI-hint: Greenboot wanted.d (warn-only) boot-health SLA: runs `miosd healthcheck` ([greenboot.healthcheck] in mios.toml) -- core units active, Hermes answering on /v1; a miss warns and never rolls the image back (task_1630).
# AI-related: src/mios-rs/miosd/src/main.rs, src/mios-rs/miosd/src/healthcheck.rs, /usr/share/mios/mios.toml, /usr/lib/greenboot/check/wanted.d/40-mios-ai-plane.sh
set -euo pipefail
miosd=/usr/bin/miosd
if [[ ! -x "$miosd" ]]; then echo "[greenboot] WARNING: $miosd missing; boot-health SLA not checked"; exit 1; fi
exec "$miosd" healthcheck
