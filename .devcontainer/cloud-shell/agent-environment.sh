#!/bin/bash
# AI-hint: Prepares a hosted agent sandbox (plain Linux, no containers) for MiOS source work: build packages, the SSOT Rust toolchain, fetched crates. `install` is run by .agents/environment.json; `check` proves it. No credentials, no image build.
# AI-related: .agents/environment.json, .devcontainer/cloud-shell/README.md, rust-toolchain.toml, usr/share/mios/mios.toml
#
# For hosted sandboxes that run a setup command per conversation and accept no
# custom image, so the MiOS devcontainer cannot be used there. Repeatable: a step
# that is already satisfied does nothing.
#   agent-environment.sh install   prepare the sandbox
#   agent-environment.sh check     exit 1 unless every tool is present
#   agent-environment.sh gen       also build the native tools tools/sync-generated.sh runs
set -euo pipefail

root="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/../.." && pwd -P)"
bin_dir=/usr/local/bin
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"

log() { printf '[agent-env] %s\n' "$*"; }
fail() { printf '[agent-env] ERROR: %s\n' "$*" >&2; exit 1; }
as_root() { if [[ $EUID -eq 0 ]]; then "$@"; else sudo -n "$@"; fi; }
native_target() {
    MIOS_TOML_ROOT="$root" "$root/usr/libexec/mios/mios-toml-get" --vendor build.native.linux.targets "$(uname -m)"
}

# The native tools [generation.sync].steps calls, plus the runner itself.
sync_tools() {
    python3 - "$root/usr/share/mios/mios.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    steps = tomllib.load(fh)["generation"]["sync"]["steps"]
print(*sorted({"mios-gen"} | {c["tool"] for s in steps for c in s.get("calls", []) if "tool" in c}), sep="\n")
PY
}

install_packages() {
    local missing=() tool
    for tool in cc curl git jq make pkg-config python3 rg shellcheck; do
        command -v "$tool" >/dev/null 2>&1 || missing+=("$tool")
    done
    # The verb-catalog step of tools/sync-generated.sh imports pydantic.
    /usr/bin/python3 -c 'import pydantic' >/dev/null 2>&1 || missing+=(pydantic)
    [[ -s /etc/ssl/certs/ca-certificates.crt || -s /etc/pki/tls/certs/ca-bundle.crt ]] || missing+=(ca-certificates)
    ((${#missing[@]})) || return 0
    log "installing packages for: ${missing[*]}"
    if command -v apt-get >/dev/null 2>&1; then
        as_root apt-get update -q
        as_root env DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
            build-essential ca-certificates curl git jq pkg-config python3 python3-pydantic ripgrep shellcheck
    elif command -v dnf >/dev/null 2>&1; then
        as_root dnf install -y gcc gcc-c++ make ca-certificates curl git jq pkgconf-pkg-config python3 python3-pydantic ripgrep ShellCheck
    else
        fail 'neither apt-get nor dnf is available'
    fi
}

install_toolchain() {
    if ! command -v rustup >/dev/null 2>&1; then
        local tmp host
        host="$(uname -m)-unknown-linux-gnu"
        tmp="$(mktemp -d)"
        log "installing rustup for $host"
        curl -fsSL --retry 3 -o "$tmp/rustup-init" "https://static.rust-lang.org/rustup/dist/$host/rustup-init"
        curl -fsSL --retry 3 -o "$tmp/sum" "https://static.rust-lang.org/rustup/dist/$host/rustup-init.sha256"
        printf '%s  %s\n' "$(cut -d' ' -f1 "$tmp/sum")" "$tmp/rustup-init" | sha256sum -c --quiet -
        chmod 0755 "$tmp/rustup-init"
        "$tmp/rustup-init" -y -q --no-modify-path --default-toolchain none
        rm -rf "$tmp"
    fi
    # rust-toolchain.toml (from [build.toolchain]) names the channel and components.
    (cd "$root" && rustup toolchain install && rustup target add "$(native_target)")
    # Agent shells may read no profile, so the proxies go where PATH already points.
    local proxy
    for proxy in rustup cargo rustc rustfmt cargo-fmt cargo-clippy clippy-driver; do
        [[ -e "$bin_dir/$proxy" || ! -x "$HOME/.cargo/bin/$proxy" ]] || as_root ln -s "$HOME/.cargo/bin/$proxy" "$bin_dir/$proxy"
    done
}

check() {
    local tool failed=0
    for tool in cc curl git jq make python3 rg shellcheck rustup cargo rustc cargo-clippy rustfmt; do
        command -v "$tool" >/dev/null 2>&1 || { printf '[agent-env] missing: %s\n' "$tool" >&2; failed=1; }
    done
    ((failed == 0)) || return 1
    /usr/bin/python3 -c 'import pydantic' || { printf '[agent-env] missing Python module: pydantic\n' >&2; return 1; }
    (cd "$root" && rustup target list --installed | grep -qxF "$(native_target)") \
        || { printf '[agent-env] missing Rust target: %s\n' "$(native_target)" >&2; return 1; }
    log "ready: $(cd "$root" && rustc --version), $(nproc) CPUs, $(awk '/MemAvailable/ {printf "%.1f GiB memory free", $2/1048576}' /proc/meminfo), $(df -Ph "$root" | awk 'NR==2 {print $4}') disk free"
}

case "${1:-install}" in
    install)
        install_packages
        install_toolchain
        (cd "$root/src/mios-rs" && cargo fetch --locked)
        check
        ;;
    check) check ;;
    gen)
        mapfile -t tools < <(sync_tools)
        ((${#tools[@]} > 1)) || fail '[generation.sync].steps names no native tool'
        for workspace in tools/native src/mios-rs; do
            packages=()
            for tool in "${tools[@]}"; do
                [[ ! -f "$root/$workspace/$tool/Cargo.toml" ]] || packages+=("--package=$tool")
            done
            ((${#packages[@]})) || continue
            (cd "$root/$workspace" && cargo build --locked --release --target "$(native_target)" "${packages[@]}")
            for package in "${packages[@]}"; do
                install -D -m 0755 "$root/$workspace/target/$(native_target)/release/${package#*=}" "$HOME/.local/bin/${package#*=}"
            done
        done
        log "in $HOME/.local/bin: ${tools[*]}"
        ;;
    *) printf 'usage: %s [install|check|gen]\n' "${0##*/}" >&2; exit 2 ;;
esac
