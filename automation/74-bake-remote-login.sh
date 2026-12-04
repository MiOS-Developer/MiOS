#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Builds the sign-in program behind SSH and web terminal logins ([terminal.remote_login].greetd: upstream greetd at greetd_source_revision plus tools/patches/greetd-remote.patch) and records the digest of that build for miosd, which runs no other copy. Without the program miosd closes every interactive SSH login, so a machine that cannot build it gets the logon turned off instead: sshd has already authenticated the account.
# AI-related: tools/patches/greetd-remote.patch, src/mios-rs/miosd/src/remote_login.rs, /usr/share/mios/mios.toml [terminal.remote_login]
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
umask 0022
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/packages.sh"

get() { MIOS_TOML_ROOT="$ROOT_DIR" "${MIOS_TOML_GET:-$ROOT_DIR/usr/libexec/mios/mios-toml-get}" "$@"; }

DESTDIR="${GREETD_DESTDIR:-}"
URL="${MIOS_URL_GREETD:-https://git.sr.ht/~kennylevinsen/greetd}"
PROGRAM="$DESTDIR$(get terminal.remote_login greetd)"
REVISION="$(get terminal.remote_login greetd_source_revision)"
POLICY="$DESTDIR/usr/lib/mios/mios.d/20-remote-login.toml"
[[ "$REVISION" =~ ^[0-9a-f]{40}$ ]] || { mios_err "[terminal.remote_login].greetd_source_revision is not a commit"; exit 1; }

digest() { [[ -f "$1" ]] && sha256sum "$1" | cut -d' ' -f1; }
write_policy() { # KEY = VALUE line for the vendor tier; a host's own /etc/mios/mios.d still wins
    install -d -m 0755 "$(dirname "$POLICY")"
    printf '# AI-hint: Written by automation/74-bake-remote-login.sh for the build on this machine.\n[terminal.remote_login]\n%s\n' "$1" > "$POLICY.new"
    mv -f "$POLICY.new" "$POLICY"
}

if [[ "$(digest "$PROGRAM" || true)" == "$(get terminal.remote_login greetd_sha256)" ]]; then
    mios_ok "The installed remote sign-in program is the one miosd accepts"
    exit 0
fi

build() (
    set -e
    RUSTUP_HOME="$(get build.toolchain rustup_home)"; CARGO_HOME="$(get build.toolchain cargo_home)"
    RUSTUP_TOOLCHAIN="$(get build.toolchain channel)"
    export RUSTUP_HOME CARGO_HOME RUSTUP_TOOLCHAIN PATH="$CARGO_HOME/bin:$PATH"
    git init -q "$1/src"
    git -C "$1/src" fetch -q --depth 1 "$URL" "$REVISION"
    git -C "$1/src" checkout -q FETCH_HEAD
    [[ "$(git -C "$1/src" rev-parse HEAD)" == "$REVISION" ]]
    git -C "$1/src" apply "$ROOT_DIR/tools/patches/greetd-remote.patch"
    cd "$1/src"
    cargo test --release --locked -p greetd
    cargo build --release --locked -p greetd
    ./target/release/greetd --mios-remote-capabilities | grep -q "\"source_revision\":\"$REVISION\""
)

WORK="$(mktemp -d /tmp/greetd-remote-build.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT
install_packages "rdp-server-build" || mios_warn "rdp-server-build packages not installable here; using what is present"
build "$WORK" & # its own process: bash ignores set -e in anything an "if" tests directly
if wait $!; then
    install -D -m 0755 "$WORK/src/target/release/greetd" "$PROGRAM.new"
    mv -f "$PROGRAM.new" "$PROGRAM"
    write_policy "greetd_sha256 = \"$(digest "$PROGRAM")\""
    mios_ok "Remote sign-in program built from greetd ${REVISION:0:12}"
else
    write_policy "enabled = false"
    mios_err "The remote sign-in program could not be built: SSH logins open the session without its second sign-in. Run this stage again to add it."
    exit 1
fi
