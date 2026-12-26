#!/usr/bin/env bash
# AI-hint: Tracked CI wrapper that runs the Lua monitor-profile geometry fixture with a test-relative repo root.
# AI-related: tests/test-monitor-profile-geometry.lua, tools/native/mios-gen/src/render.rs
# AI-functions: main
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

main() {
    exec lua "${SCRIPT_DIR}/test-monitor-profile-geometry.lua" "${ROOT}"
}

main "$@"
