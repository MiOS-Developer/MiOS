#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Dispatches Quadlet placeholder rendering to the native mios-render-quadlets; every list comes from [build.quadlet_render].
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

_self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"

# shellcheck source=/dev/null
source "$_self_dir/lib/common.sh"

if id -u mios >/dev/null 2>&1; then
    # Declared then assigned: `export X="$(cmd)"` masks the command's exit status.
    MIOS_CODE_SERVER_UID="$(id -u mios)"
    MIOS_CODE_SERVER_GID="$(id -g mios)"
    export MIOS_CODE_SERVER_UID MIOS_CODE_SERVER_GID
fi

mios_log "Render Quadlet placeholders from mios.toml"

# No `command -v miosd` branch: unreachable at bake (task_962). Dispatch is by
# absolute path only, so which renderer runs is not a function of PATH.
_renderer=""
for _c in /usr/libexec/mios/mios-render-quadlets \
          "${ROOT}/tools/native/target/release/mios-render-quadlets" \
          "${ROOT}/tools/native/target/debug/mios-render-quadlets"; do
    [ -x "$_c" ] && { _renderer="$_c"; break; }
done

if [ -z "$_renderer" ]; then
    # No bash fallback on purpose. The two it replaced disagreed by fourteen
    # variable names, could not nest, and destroyed systemd's $$ escape (task_977).
    mios_err "mios-render-quadlets is not available -- refusing to render with a substitute that corrupts \$\$ and cannot nest"
    exit 1
fi

mios_log "Using $_renderer"
if ! "$_renderer" --root "$ROOT"; then
    mios_err "failed to render Quadlet placeholders"
    exit 1
fi

mios_ok "Quadlet placeholders rendered"

# Every Quadlet hands podman the bootc image store. On an installed Fedora that is a link into /sysroot where nothing
# creates the directory, and podman then starts no container at all. An image build and a bootc host have the real one.
ensure_image_store() { # STORE RUN_DIRECTORY
    [[ -L "$1" && ! -e "$1" && -d "$2/systemd/system" && ! -e "$2/ostree-booted" ]] || return 0
    install -d -m 0755 "$(readlink -m "$1")"
    mios_ok "Created the empty image store $1 that the containers are started with"
}
ensure_image_store "${MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE:?[build.bake].additional_image_store is unset}" /run
exit 0
