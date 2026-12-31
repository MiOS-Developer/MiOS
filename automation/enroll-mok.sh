#!/usr/bin/bash
# AI-hint: Shim; enrollment is `mios-mok enroll` (`--status` anywhere is `mios-mok status`), parameters from [security.secureboot].
verb=enroll args=()
for a in "$@"; do if [ "$a" = "--status" ]; then verb=status; else args+=("$a"); fi; done
exec mios-mok "$verb" "${args[@]}"
