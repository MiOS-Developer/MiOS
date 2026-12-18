#!/usr/bin/bash
# AI-hint: Shim; enrollment is `mios-mok enroll` (`--status` is `mios-mok status`), parameters from [security.secureboot].
[ "${1:-}" = "--status" ] && exec mios-mok status "${@:2}"; exec mios-mok enroll "$@"
