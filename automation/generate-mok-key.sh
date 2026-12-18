#!/usr/bin/bash
# AI-hint: Shim; key generation is `mios-mok gen`, parameters from [security.secureboot] in mios.toml.
exec mios-mok gen "$@"
