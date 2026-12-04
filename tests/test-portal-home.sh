#!/bin/bash
# AI-hint: Runs the MiOS Portal home TypeScript suite (tests/portal-home/*.test.ts: the Settings page with keys and clicks, sections rendered from fixture SSOT/catalogue facts, link and desktop-target resolution, the phone-width layout contract, no colour literals) and the bundle drift check, under Node's own TypeScript stripping (node --test), or Bun when Node is absent. Installs nothing.
# AI-related: /usr/share/mios/templates/bash, /tests/portal-home/home.test.ts, /usr/lib/mios/ts/portal/bundle.ts, /usr/share/mios/portal/home.js, /usr/share/mios/mios.toml [ci.tiers]
# AI-functions: main

set -euo pipefail

main() {
    local root suite flags=()
    root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    suite=("$root"/tests/portal-home/*.test.ts)
    if command -v node >/dev/null 2>&1; then
        # Node >= 22.18 strips types unflagged; 22.6-22.17 need the flag, which later releases still accept.
        if node --experimental-strip-types -e 0 >/dev/null 2>&1; then flags+=(--experimental-strip-types); fi
        node "${flags[@]}" --no-warnings "$root/usr/lib/mios/ts/portal/bundle.ts" --root "$root" --check
        node "${flags[@]}" --no-warnings --test "${suite[@]}"
    elif command -v bun >/dev/null 2>&1; then
        bun test "${suite[@]}"
    else
        echo "[test-portal-home] SKIP: neither node nor bun is installed" >&2
        exit 77
    fi
}

main "$@"
