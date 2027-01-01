#!/usr/bin/env bash
# AI-hint: Non-key-exposing, fail-closed per-device Android/TV APK signing hook and signer-verification wrapper (PR 920). Never reads, prints, or exports private keys or passwords; invokes an operator-supplied external signer hook and verifies the resulting APK certificate SHA-256 against --expected-sha256 via apksigner before allowing any scoped `adb -s <serial> install -r`.
# AI-related: tools/mios-portal-app/app/build.gradle, src/mios-rs/mios-tests/src/phones_and_nanokvm/phones.rs
set -euo pipefail

usage() {
    cat >&2 <<'EOF'
Usage:
  mios-apk-sign-verify.sh --target <pixel|tv> --apk <in.apk> --expected-sha256 <hex> \
      [--signer-hook <cmd>] [--out <signed.apk>] [--verify-only] \
      [--adb-serial <serial> --install]

Contract:
  - Never reads, prints, or exports private keys or passwords.
  - Invokes --signer-hook <target> <in.apk> <out.apk> (unless --verify-only).
  - Verifies the signed APK via apksigner (MIOS_APKSIGNER or apksigner on PATH)
    and fails closed (exit 2) if the Signer #1 SHA-256 digest does not match
    --expected-sha256 (case-insensitive, colons stripped).
  - Never runs `adb install` unless --install and --adb-serial are both given
    AND signer verification succeeds. Never runs `adb kill-server` or uninstall.
EOF
    exit 64
}

TARGET=""
APK=""
OUT_APK=""
EXPECTED_SHA=""
SIGNER_HOOK=""
VERIFY_ONLY=0
ADB_SERIAL=""
DO_INSTALL=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target) TARGET="${2:-}"; shift 2 ;;
        --apk) APK="${2:-}"; shift 2 ;;
        --out) OUT_APK="${2:-}"; shift 2 ;;
        --expected-sha256) EXPECTED_SHA="${2:-}"; shift 2 ;;
        --signer-hook) SIGNER_HOOK="${2:-}"; shift 2 ;;
        --verify-only) VERIFY_ONLY=1; shift ;;
        --adb-serial) ADB_SERIAL="${2:-}"; shift 2 ;;
        --install) DO_INSTALL=1; shift ;;
        -h|--help) usage ;;
        *) echo "mios-apk-sign-verify: unknown arg: $1" >&2; usage ;;
    esac
done

case "$TARGET" in
    pixel|tv) ;;
    *) echo "mios-apk-sign-verify: --target must be pixel or tv" >&2; exit 64 ;;
esac

if [[ -z "$APK" || ! -f "$APK" ]]; then
    echo "mios-apk-sign-verify: --apk missing or not a file: $APK" >&2
    exit 64
fi

norm_sha() {
    printf '%s' "$1" | tr -d ':' | tr '[:upper:]' '[:lower:]'
}

WANT_SHA="$(norm_sha "$EXPECTED_SHA")"
if [[ ! "$WANT_SHA" =~ ^[0-9a-f]{64}$ ]]; then
    echo "mios-apk-sign-verify: --expected-sha256 must be a 64-hex-char SHA-256 digest" >&2
    exit 64
fi

APKSIGNER="${MIOS_APKSIGNER:-apksigner}"
ADB="${MIOS_ADB:-adb}"
read -r -a APKSIGNER_CMD <<<"$APKSIGNER"
read -r -a ADB_CMD <<<"$ADB"

SIGNED_APK="$APK"
if [[ "$VERIFY_ONLY" -eq 0 ]]; then
    if [[ -z "$SIGNER_HOOK" ]]; then
        echo "mios-apk-sign-verify: --signer-hook is required unless --verify-only is set" >&2
        exit 64
    fi
    SIGNED_APK="${OUT_APK:-${APK%.apk}.signed.apk}"
    read -r -a HOOK_CMD <<<"$SIGNER_HOOK"
    "${HOOK_CMD[@]}" "$TARGET" "$APK" "$SIGNED_APK"
    if [[ ! -f "$SIGNED_APK" ]]; then
        echo "mios-apk-sign-verify: signer hook did not produce $SIGNED_APK" >&2
        exit 3
    fi
fi

VERIFY_OUT="$("${APKSIGNER_CMD[@]}" verify --print-certs "$SIGNED_APK" 2>&1)" || {
    echo "mios-apk-sign-verify: apksigner verification failed for $SIGNED_APK" >&2
    echo "$VERIFY_OUT" >&2
    exit 2
}

GOT_SHA_RAW="$(printf '%s\n' "$VERIFY_OUT" | sed -n 's/.*Signer #1 certificate SHA-256 digest:[[:space:]]*//p' | head -n 1)"
GOT_SHA="$(norm_sha "$GOT_SHA_RAW")"

if [[ -z "$GOT_SHA" || "$GOT_SHA" != "$WANT_SHA" ]]; then
    echo "mios-apk-sign-verify: FAIL-CLOSED signer mismatch for target=$TARGET: expected=$WANT_SHA got=${GOT_SHA:-none}" >&2
    exit 2
fi

echo "state=verified target=$TARGET apk=$SIGNED_APK sha256=$GOT_SHA"

if [[ "$DO_INSTALL" -eq 1 ]]; then
    if [[ -z "$ADB_SERIAL" ]]; then
        echo "mios-apk-sign-verify: --adb-serial is required with --install" >&2
        exit 64
    fi
    "${ADB_CMD[@]}" -s "$ADB_SERIAL" install -r "$SIGNED_APK"
    echo "state=installed target=$TARGET serial=$ADB_SERIAL sha256=$GOT_SHA"
fi
