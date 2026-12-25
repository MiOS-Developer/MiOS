#!/usr/bin/env bash
# AI-hint: Runs mios-gate image-equivalence on a fixture staged from usr/ (--allow-tree-only): core floor clean, the devcontainer overlay only where selected. The refusals are rows of the Rust test.
# AI-related: src/mios-rs/mios-gate/src/image_equivalence.rs, usr/share/mios/mios.toml, tests/bake-smoke.sh
# AI-functions: main
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SSOT="$ROOT/usr/share/mios/mios.toml"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/test-image-equivalence.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
fails=0
pass() { echo "  [PASS] $*"; }
fail() { echo "  [FAIL] $*"; fails=$((fails + 1)); }

gate() { bash "$ROOT/tools/lib/native.sh" mios-gate image-equivalence --root "$FX" --allow-tree-only "$@"; }

# The fixture is this checkout's usr/ tree, hard-linked where the filesystem
# allows (it is read, never written through), plus the build products a source
# tree cannot hold: the commands and paths the manifest names, as stubs.
FX="$TMP/root"
mkdir -p "$FX"
# Staging usr/ into fixture; renders manpages if untracked.
cp -al "$ROOT/usr" "$FX/usr" 2>/dev/null || { rm -rf "${FX:?}/usr"; cp -a "$ROOT/usr" "$FX/usr"; }
cp "$ROOT/VERSION" "$FX/VERSION" 2>/dev/null || true
bash "$ROOT/tools/lib/native.sh" mios-gen render-manpages --root "$FX" >/dev/null 2>&1 || true
python3 - "$SSOT" > "$TMP/stubs.txt" <<'PY'
import sys, tomllib
sc = tomllib.load(open(sys.argv[1], "rb"))["testing"]["smoke_components"]
tables = [sc] + [t for g in ("sections", "phases", "profiles") for t in sc.get(g, {}).values()]
for t in tables:
    for c in t.get("commands", []):
        print(f"usr/bin/{c}")
    for p in t.get("paths", []):
        print(p)
PY
while IFS= read -r stub; do
    [[ -n "$stub" ]] || continue
    mkdir -p "$FX/$(dirname "$stub")"
    rm -f "$FX/$stub"   # never write through a hard link into the checkout
    printf '#!/bin/sh\nexit 0\n' > "$FX/$stub"
    chmod 0755 "$FX/$stub"
done < "$TMP/stubs.txt"

# $1 = expected exit code, rest = gate arguments; output lands in $TMP/out.
run() {
    local want="$1" rc=0
    shift
    gate "$@" > "$TMP/out" 2>&1 || rc=$?
    if [[ "$rc" -ne "$want" ]]; then
        echo "    exit $rc, wanted $want:"; sed 's/^/      /' "$TMP/out"
        return 1
    fi
}

main() {
    local n
    if run 0 --profile core && grep -q '^\[image-equivalence\] clean' "$TMP/out"; then
        n="$(grep -o 'floor [0-9]* probe' "$TMP/out" | grep -o '[0-9]*' || echo 0)"
        if (( n >= 24 )); then pass "core is clean with a floor of $n probe(s)"; else fail "core floor is $n, below 24"; fi
        if grep -q 'section:devcontainer' "$TMP/out"; then fail "core listed the devcontainer overlay"; else pass "core lists no devcontainer overlay"; fi
    else
        fail "core is not clean"
    fi

    # Every image kind, the devcontainer included, is the full profile.
    if run 0 --profile full && grep -q 'section:devcontainer ' "$TMP/out"; then
        pass "full lists the devcontainer overlay: $(grep -o 'overlays: [^;]*' "$TMP/out" | cut -c1-120)"
    else
        fail "full did not list the devcontainer overlay"
    fi

    echo "[test-image-equivalence] failures: $fails"
    (( fails == 0 ))
}

main "$@"
