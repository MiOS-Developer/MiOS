#!/usr/bin/env bash
# AI-hint: Positive and negative tests for the strangler-fig MIOS_NATIVE per-phase control plane in automation/lib/common.sh (task_1641, ADR-0032).
# AI-related: automation/lib/common.sh, usr/share/doc/mios/adr/0032-strangler-fig-native-cutover-order.md
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=/dev/null
source "$ROOT/automation/lib/common.sh"

fail=0
pass=0

assert_eq() {
    local label="$1" want="$2" got="$3"
    if [[ "$want" == "$got" ]]; then
        echo "  PASS: $label"
        pass=$((pass + 1))
    else
        echo "  FAIL: $label (want=$want got=$got)" >&2
        fail=$((fail + 1))
    fi
}

# 1. Phase variable normalization
assert_eq "normalize 99-postcheck" "MIOS_NATIVE_99_POSTCHECK" "$(mios_native_phase_var 99-postcheck)"

# 2. Negative: unset defaults to disabled (bash)
unset MIOS_NATIVE MIOS_NATIVE_99_POSTCHECK MIOS_NATIVE_34_RENDER_QUADLETS || true
if mios_native_enabled 99-postcheck; then rc=0; else rc=$?; fi
assert_eq "default unset disables native" "1" "$rc"

# 3. Positive: global MIOS_NATIVE=1 enables all phases
MIOS_NATIVE=1
if mios_native_enabled 99-postcheck; then rc=0; else rc=$?; fi
assert_eq "MIOS_NATIVE=1 enables 99-postcheck" "0" "$rc"

# 4. Positive: per-phase 0 overrides global MIOS_NATIVE=1
MIOS_NATIVE=1 MIOS_NATIVE_99_POSTCHECK=0
if mios_native_enabled 99-postcheck; then rc=0; else rc=$?; fi
assert_eq "per-phase 0 overrides global 1" "1" "$rc"
if mios_native_enabled 34-render-quadlets; then rc=0; else rc=$?; fi
assert_eq "other phase stays enabled under global 1" "0" "$rc"

# 5. Positive: per-phase 1 overrides global MIOS_NATIVE=0
MIOS_NATIVE=0 MIOS_NATIVE_99_POSTCHECK=1
if mios_native_enabled 99-postcheck; then rc=0; else rc=$?; fi
assert_eq "per-phase 1 overrides global 0" "0" "$rc"
if mios_native_enabled 34-render-quadlets; then rc=0; else rc=$?; fi
assert_eq "other phase stays disabled under global 0" "1" "$rc"

# 6. Positive: mios_native_exec invokes executable binary with args
tmp_bin="$(mktemp)"
trap 'rm -f "$tmp_bin"' EXIT
printf '#!/usr/bin/env bash\necho "native:$*"\n' > "$tmp_bin"
chmod +x "$tmp_bin"
out="$(MIOS_NATIVE=1 mios_native_exec 99-postcheck "$tmp_bin" arg1 arg2)"
assert_eq "mios_native_exec runs native binary" "native:arg1 arg2" "$out"

# 7. Negative: mios_native_exec fails closed (127) when binary is missing
if MIOS_NATIVE=1 mios_native_exec 99-postcheck "/nonexistent/mios-native-bin" 2>/dev/null; then rc=0; else rc=$?; fi
assert_eq "mios_native_exec fails closed on missing binary" "127" "$rc"

# 8. Negative: empty phase name rejected
if mios_native_enabled ""; then rc=0; else rc=$?; fi
assert_eq "empty phase name rejected" "1" "$rc"

echo "[test-strangler-control] $pass passed, $fail failed"
[[ "$fail" -eq 0 ]]
