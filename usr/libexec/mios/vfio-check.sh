#!/usr/bin/env bash
# AI-hint: mios-vfio-check shim -- the report is native: `miosd vfio check` (task_1681)
# AI-related: src/mios-rs/miosd/src/vfio.rs, mios-vfio-toggle
exec /usr/libexec/mios/miosd vfio check "$@"
