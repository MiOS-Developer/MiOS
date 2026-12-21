#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Dispatches Quadlet placeholder rendering to the native mios-render-quadlets; every list comes from [build.quadlet_render].
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail

# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

_self_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"
_SRC_ROOT="$ROOT"

# In an image build the scripts live under /tmp/build while phase 33 writes to the
# image. MIOS_QUADLET_DEPLOY_ROOT names that tree explicitly; without it, a Containerfile
# build (CTX=/tmp/build) renders / rather than the ephemeral $CTX checkout that gets
# deleted at the end of the bake.
if [[ -n "${MIOS_QUADLET_DEPLOY_ROOT:-}" ]]; then
    ROOT="$MIOS_QUADLET_DEPLOY_ROOT"
elif [[ -z "${MIOS_RENDER_QUADLETS_ROOT:-}" && -n "${CTX:-}" && "$ROOT" == "$CTX" \
      && "$ROOT" != "/" && ( -f /run/.containerenv || -n "${container:-}" ) \
      && -w /usr/share/containers/systemd ]]; then
    ROOT="/"
fi

# shellcheck source=/dev/null
source "$_self_dir/lib/common.sh"

mios_log "Render Quadlet placeholders from mios.toml"

# No `command -v miosd` branch: unreachable at bake (task_962). Dispatch is by
# absolute path only, so which renderer runs is not a function of PATH.
_renderer=""
for _c in "${MIOS_RENDER_QUADLETS_BIN:-}" /usr/libexec/mios/mios-render-quadlets \
          "${ROOT}/tools/native/target/release/mios-render-quadlets" \
          "${ROOT}/tools/native/target/debug/mios-render-quadlets" \
          "${_SRC_ROOT}/tools/native/target/release/mios-render-quadlets" \
          "${_SRC_ROOT}/tools/native/target/debug/mios-render-quadlets"; do
    [ -n "$_c" ] && [ -x "$_c" ] && { _renderer="$_c"; break; }
done

if [ -z "$_renderer" ]; then
    # No bash fallback on purpose. The two it replaced disagreed by fourteen
    # variable names, could not nest, and destroyed systemd's $$ escape (task_977).
    mios_err "mios-render-quadlets is not available -- refusing to render with a substitute that corrupts \$\$ and cannot nest"
    exit 1
fi

# Strangler-fig (task 2000): count rewrites of generator-authored units. [build.quadlet_render].generated_mode
# is off | report | enforce; the phase is deleted once enforce holds at 0 on every generated unit.
_gen_cfg="$(python3 -I - "$ROOT" <<'PY' 2>/dev/null || true
import os, sys, tomllib
root = sys.argv[1]
mode, marker, dirs = "off", "", []
for rel in ("usr/share/mios/mios.toml", "etc/mios/mios.toml"):
    try:
        with open(os.path.join(root, rel), "rb") as f:
            d = tomllib.load(f).get("build", {}).get("quadlet_render", {})
    except (OSError, ValueError):
        continue
    if "generated_mode" in d:
        mode, marker, dirs = d["generated_mode"], d.get("generated_marker", ""), d.get("generated_dirs", [])
print("%s\t%s\t%s" % (mode, marker, ":".join(dirs)))
PY
)"
IFS=$'\t' read -r _gen_mode _gen_marker _gen_dirs <<<"${_gen_cfg:-off		}"
_gen_mode="${MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE:-${_gen_mode:-off}}"
_gen_snapshot() { # prints "sha256  path" for every generated unit
    [ "$_gen_mode" != off ] && [ -n "$_gen_marker" ] || return 0
    local d f
    local IFS=:
    for d in $_gen_dirs; do
        [ -d "${ROOT}${d}" ] || continue
        while IFS= read -r -d '' f; do
            head -n 5 "$f" | grep -qF -- "$_gen_marker" && sha256sum "$f"
        done < <(find "${ROOT}${d}" -maxdepth 2 -type f \( -name '*.container' -o -name '*.network' -o -name '*.volume' -o -name '*.pod' -o -name '*.image' \) -print0 | sort -z)
    done
    return 0
}
_gen_before="$(_gen_snapshot)"

mios_log "Using $_renderer"
if ! "$_renderer" --root "$ROOT"; then
    mios_err "failed to render Quadlet placeholders"
    exit 1
fi

# A successful scan alone cannot prove the generated server argument is usable.
_k3s="$ROOT/usr/share/containers/systemd/mios-k3s.container"
if [[ -f "$_k3s" ]]; then
    _exec="$(grep '^Exec=' "$_k3s" || true)"
    if [[ ! "$_exec" =~ ^Exec=server[[:blank:]] || "$_exec" == *'$'* ||
          ! "$_exec" =~ [[:blank:]]--https-listen-port=([0-9]{1,5})([[:blank:]]|$) ]] ||
       (( 10#${BASH_REMATCH[1]} < 1 || 10#${BASH_REMATCH[1]} > 65535 )); then
        mios_err "Invalid or unresolved K3s server Exec in $_k3s"
        exit 1
    fi
fi

# Check only startup fields these consumers require to be numeric. Other fields
# may intentionally use late-bound credentials or host-specific firstboot data.
python3 -I - "$ROOT/usr/share/containers/systemd" <<'PYPORTS'
import pathlib
import re
import shlex
import sys

directory = pathlib.Path(sys.argv[1])
for unit in ("mios-piper.container", "mios-open-webui.container"):
    path = directory / unit
    if not path.is_file():
        continue  # the final profile did not select this service
    try:
        values = []
        in_container = False
        for line in path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line.startswith("["):
                in_container = line == "[Container]"
            if not in_container:
                continue
            if unit == "mios-piper.container" and line.startswith("Exec="):
                argv = shlex.split(line.removeprefix("Exec="))
                values.extend(argv[i + 1] for i, arg in enumerate(argv) if arg == "--port")
            if unit == "mios-open-webui.container" and line.startswith("Environment="):
                values.extend(
                    arg.removeprefix("PORT=") for arg in shlex.split(line.removeprefix("Environment="))
                    if arg.startswith("PORT=")
                )
        if (len(values) != 1 or not re.fullmatch("[0-9]{1,5}", values[0])
                or not 1 <= int(values[0]) <= 65535):
            raise ValueError
    except (IndexError, OSError, ValueError):
        sys.exit(f"{path}: final Quadlet must set exactly one numeric service port (1–65535)")
PYPORTS
mios_ok "Quadlet placeholders rendered"

if [ "$_gen_mode" != off ]; then
    _gen_after="$(_gen_snapshot)"
    _gen_total="$(printf '%s' "$_gen_before" | grep -c . || true)"
    _gen_rewritten="$(diff <(printf '%s\n' "$_gen_before") <(printf '%s\n' "$_gen_after") | grep -c '^>' || true)"
    mios_log "Generated units rewritten by the deploy-time pass: ${_gen_rewritten} of ${_gen_total}"
    if [ "$_gen_mode" = enforce ] && [ "${_gen_rewritten:-0}" -gt 0 ]; then
        mios_err "${_gen_rewritten} generated unit(s) were rewritten at deploy time -- float the values at generation instead"
        exit 1
    fi
fi

# Every Quadlet hands podman the bootc image store. On an installed Fedora that is a link into /sysroot where nothing
# creates the directory, and podman then starts no container at all. An image build and a bootc host have the real one.
ensure_image_store() { # STORE RUN_DIRECTORY
    [[ -L "$1" && ! -e "$1" && -d "$2/systemd/system" && ! -e "$2/ostree-booted" ]] || return 0
    install -d -m 0755 "$(readlink -m "$1")"
    mios_ok "Created the empty image store $1 that the containers are started with"
}
ensure_image_store "${MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE:?[build.bake].additional_image_store is unset}" /run
exit 0
