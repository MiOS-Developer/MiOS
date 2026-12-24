#!/usr/bin/env bash
# AI-hint: Runs the Xbox spec coverage gate on this tree's own settings: they pass, an unread key fails by name, and a parity violation shows no value.
# AI-related: tools/native/mios-install/src/xbox/coverage.rs, usr/share/mios/mios.toml, tests/fixtures/mios-xbox/fixture-identity.toml, tools/lib/native.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
failed=0

# check NAME CODE TEXT [LAYER]: the gate must exit CODE and print TEXT. native.sh names the build command when there is no program.
check() {
    local name="$1" code="$2" text="$3" got=0
    shift 3
    MIOS_ROOT="$ROOT" "$ROOT/tools/lib/native.sh" mios-install run spec_coverage.py --check \
        --layer "$ROOT/usr/share/mios/mios.toml" --layer "$ROOT/tests/fixtures/mios-xbox/fixture-identity.toml" \
        "${@/#/--layer=}" >"$T/out" 2>&1 || got=$?
    if [[ "$got" == "$code" ]] && grep -qF -- "$text" "$T/out" && ! grep -qF "$private" "$T/out"; then
        echo "PASS $name"
    else
        echo "FAIL $name: exit $got, want $code and: $text" >&2
        head -n 9 "$T/out" >&2
        failed=1
    fi
}

private="fixture-private-parity-value"
printf '[colors]\nspec_probe_unread = "#010203"\n' >"$T/unread.toml"
printf '[identity]\ndefault_password = "%s"\n[spec.parity]\nequal = [["identity.default_password", "identity.username"]]\n' "$private" >"$T/parity.toml"

check "the tree's settings are covered" 0 "[spec-coverage] mios-xbox: "
check "the images without a tracer are named" 1 "[spec-coverage] not traced yet (UNRUN): " "$T/unread.toml"
check "an unread key is named" 1 "VIOLATION mios-xbox: colors.spec_probe_unread" "$T/unread.toml"
check "a parity violation names keys only" 1 "identity.default_password differs from identity.username" "$T/parity.toml"
exit "$failed"
