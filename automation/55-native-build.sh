#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Bootstrap the Rust management binary; the SSOT native compile/install engine is miosd native-build. --toolchain provisions the image's own SSOT Rust toolchain instead.
# AI-related: src/mios-rs/mios-build/src/lib.rs, usr/share/mios/mios.toml, Containerfile
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ "${1:-}" == --toolchain ]]; then
    fail() { echo "[55-native-build] ERROR: $*" >&2; exit 1; }
    getter="${MIOS_TOML_GET:-$ROOT_DIR/usr/libexec/mios/mios-toml-get}"
    [[ -x "$getter" ]] || fail "MiOS TOML getter must be staged before toolchain provisioning"
    get() { MIOS_TOML_ROOT="$ROOT_DIR" "$getter" --vendor "$@"; }
    channel="$(get build.toolchain channel)"
    target="$(get build.native.linux.targets "$(uname -m)")"
    linker="$(get build.native.linux linker)"
    RUSTUP_HOME="$(get build.toolchain rustup_home)"
    CARGO_HOME="$(get build.toolchain cargo_home)"
    [[ -n "$channel" && -n "$target" && -n "$linker" ]] \
        || fail "[build.toolchain].channel, [build.native.linux].targets.$(uname -m) or .linker is empty"
    [[ "$RUSTUP_HOME" == /* && "$CARGO_HOME" == /* ]] \
        || fail "[build.toolchain].rustup_home and .cargo_home must be absolute paths"
    export RUSTUP_HOME CARGO_HOME
    set --
    for c in $(get build.toolchain components | python3 -c 'import json,sys; print(" ".join(json.load(sys.stdin)))'); do
        set -- "$@" -c "$c"
    done
    [[ $# -gt 0 ]] || fail "[build.toolchain].components is empty"
    command -v rustup-init >/dev/null 2>&1 || fail "rustup-init is missing; [packages.build-toolchain] provides it"
    rustup-init -y --no-modify-path --profile minimal --default-toolchain "$channel" --target "$target" "$@"
    rustc="$CARGO_HOME/bin/rustc"
    libdir="$("$rustc" --print target-libdir --target "$target")"
    compgen -G "$libdir/libstd-*.rlib" >/dev/null || fail "no ${target} standard library under ${libdir}"
    host="$("$rustc" -vV | sed -n 's/^host: //p')"
    [[ -x "$("$rustc" --print sysroot)/lib/rustlib/${host}/bin/${linker}" ]] \
        || fail "linker ${linker} missing from the ${channel} toolchain"
    # Readable by every user; only root updates the toolchain.
    chmod -R a+rX "$RUSTUP_HOME" "$CARGO_HOME"
    echo "[55-native-build] ${channel} toolchain with ${target} and ${linker} in ${RUSTUP_HOME}"
    exit 0
fi

if [[ ! -f "$ROOT_DIR/src/mios-rs/Cargo.toml" ]]; then
    exec /usr/libexec/mios/miosd native-runtime-check --root "$ROOT_DIR" \
        --bin-dir "${MIOS_NATIVE_DEST_DIR:-/usr/libexec/mios}"
fi
if [[ -n "${MIOS_NATIVE_DEST_DIR:-}" ]]; then
    echo '[55-native-build] Use MIOS_NATIVE_INSTALL_ROOT for an SSOT FHS installation root.' >&2
    exit 1
fi
# The artifact install root is distinct from the source root and Cargo's cache.
# Native layout installation writes compatibility links as well as binaries.
native_install_root() {
    local uid="$1" explicit="$2" data="$3" home="$4" repo="$5"
    local prefix
    if [[ -n "$explicit" ]]; then
        printf '%s\n' "$explicit"
        return
    fi
    if [[ "$uid" -eq 0 ]]; then
        printf '/\n'
        return
    fi
    if [[ "$data" != /* ]]; then
        [[ "$home" == /* ]] || {
            echo '[55-native-build] Set an absolute XDG_DATA_HOME, HOME, or MIOS_NATIVE_INSTALL_ROOT.' >&2
            return 1
        }
        data="$home/.local/share"
    fi
    prefix="$(realpath -m -- "$data/mios/native")" || return 1
    repo="$(realpath -e -- "$repo")" || return 1
    if [[ "$prefix" == "$repo" || "$prefix" == "$repo/"* ]]; then
        echo '[55-native-build] Default install root would write into the checkout; set MIOS_NATIVE_INSTALL_ROOT explicitly.' >&2
        return 1
    fi
    printf '%s\n' "$prefix"
}
prefix="$(native_install_root "$EUID" "${MIOS_NATIVE_INSTALL_ROOT:-}" "${XDG_DATA_HOME:-}" "${HOME:-}" "$ROOT_DIR")"
# Build with the provisioned SSOT toolchain ([build.toolchain]) unless the caller chose one: a
# live install runs this stage from a service whose environment has no HOME and no rustup.
if [[ -z "${CARGO_HOME:-}" ]]; then
    _tc_get="${MIOS_TOML_GET:-$ROOT_DIR/usr/libexec/mios/mios-toml-get}"
    if [[ -x "$_tc_get" ]]; then
        _tc_rustup="$(MIOS_TOML_ROOT="$ROOT_DIR" "$_tc_get" --vendor build.toolchain rustup_home 2>/dev/null || true)"
        _tc_cargo="$(MIOS_TOML_ROOT="$ROOT_DIR" "$_tc_get" --vendor build.toolchain cargo_home 2>/dev/null || true)"
        if [[ "$_tc_rustup" == /* && "$_tc_cargo" == /* && -x "$_tc_cargo/bin/rustup" ]]; then
            export RUSTUP_HOME="$_tc_rustup" CARGO_HOME="$_tc_cargo" PATH="$_tc_cargo/bin:$PATH"
        fi
    fi
fi
# Deterministic epoch (task_2066): the one build step is keyed off the commit time; an explicit value wins.
if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
    SOURCE_DATE_EPOCH="$(git -C "$ROOT_DIR" log -1 --format=%ct 2>/dev/null || true)"
fi
[[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]] || { echo '[55-native-build] SOURCE_DATE_EPOCH is unset and no git commit time is available' >&2; exit 1; }
export SOURCE_DATE_EPOCH
target_dir="${CARGO_TARGET_DIR:-$ROOT_DIR/tools/native/target}"
mkdir -p "$target_dir"
target_dir="$(cd "$target_dir" && pwd)"
host="$(rustc -vV | sed -n 's/^host: //p')"
[[ -n "$host" ]] || { echo '[55-native-build] Rust host target unavailable' >&2; exit 1; }
bootstrap_target="${MIOS_NATIVE_BOOTSTRAP_TARGET:-$host}"
if [[ "$bootstrap_target" != "$host" ]]; then
    [[ "$bootstrap_target" =~ ^(x86_64|aarch64)-unknown-linux-musl$ ]] || {
        echo "[55-native-build] Unsupported static Linux bootstrap target: $bootstrap_target" >&2
        exit 1
    }
    command -v rustup >/dev/null 2>&1 || {
        echo '[55-native-build] rustup is required for a non-host static bootstrap target' >&2
        exit 1
    }
    (cd "$ROOT_DIR/src/mios-rs" && rustup target add "$bootstrap_target")
fi
(cd "$ROOT_DIR/src/mios-rs" && RUSTFLAGS='' CARGO_ENCODED_RUSTFLAGS='' \
    cargo build --release --locked -p miosd --target "$bootstrap_target" --target-dir "$target_dir")
# Fedora's rustup RPM installs rustup-init, not the rustup proxy. Keep the
# bootstrap compiler on its existing PATH; initialize proxies only after it
# has produced the management binary. That binary selects the SSOT channel.
if ! command -v rustup >/dev/null 2>&1; then
    command -v rustup-init >/dev/null 2>&1 || { echo '[55-native-build] Install the SSOT rustup package (rustup-init is missing).' >&2; exit 1; }
    rustup-init -y --no-modify-path --profile minimal --default-toolchain none
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
    command -v rustup >/dev/null 2>&1 || { echo '[55-native-build] Rustup initialization did not provide its proxy.' >&2; exit 1; }
fi
exec "$target_dir/$bootstrap_target/release/miosd" native-build --root "$ROOT_DIR" \
    --target-dir "$target_dir" --install-root "$prefix"
