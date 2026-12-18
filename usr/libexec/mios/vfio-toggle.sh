#!/usr/bin/env bash
# AI-hint: mios-vfio-toggle shim -- enable or disable PCIe passthrough via vfio-pci: native `miosd vfio toggle` (task_1681)
# AI-related: src/mios-rs/miosd/src/vfio.rs, /usr/libexec/mios/vfio-config.sh, mios-vfio-check
exec /usr/libexec/mios/miosd vfio toggle "$@"
