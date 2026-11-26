#!/usr/bin/env bash
# AI-hint: Build-if-missing bootstrap for the mios-agents A2O super-container image
# AI-related: /usr/share/mios/agents/Containerfile, /usr/share/mios/agents/mios-a2o, mios-agents.service, mios-code-server.service, mios-forge-firstboot
set -euo pipefail

IMG="${MIOS_AGENTS_IMAGE:-localhost/mios-agents:latest}"
CTX="/usr/share/mios/agents"
CF="$CTX/Containerfile"
SETTINGS_SOURCE="$CTX/code-server-mobile-settings.json"
EXT_SOURCE="/usr/share/mios/extensions/be5invis.vscode-custom-css"
# The container's coder home; tmpfiles.d/mios-agents.conf owns it (uid 1000).
AGENTS_HOME="/var/lib/mios/agents"
TOML_GET="/usr/libexec/mios/mios-toml-get"
CSS="/usr/share/mios/themes/code-server-terminal.css"
PATCHER="/usr/libexec/mios/mios-vscode-custom-css"

log() { logger -t mios-agents-firstboot "$*" 2>/dev/null || true; echo "[mios-agents-firstboot] $*" >&2; }

# This runs as root, but code-server runs as the home's owner: everything seeded
# into AGENTS_HOME takes that owner, or code-server cannot write its own state.
home_owner() { stat -c '%u:%g' "$AGENTS_HOME"; }

# install -d as the home's owner for EVERY missing component, not only the leaf.
mkdir_owned() {
    local path="$AGENTS_HOME" part owner parts
    owner="$(home_owner)"
    IFS=/ read -ra parts <<<"${1#"$AGENTS_HOME"/}"
    for part in "${parts[@]}"; do
        path="$path/$part"
        [ -d "$path" ] || install -d -m 0755 -o "${owner%:*}" -g "${owner#*:}" "$path"
    done
}

seed_code_server_settings() {
    local target="$AGENTS_HOME/.local/share/code-server/User/settings.json" owner
    [ -f "$SETTINGS_SOURCE" ] || return 0

    mkdir_owned "$(dirname "$target")"
    if [ ! -e "$target" ]; then
        owner="$(home_owner)"
        install -m 0644 -o "${owner%:*}" -g "${owner#*:}" "$SETTINGS_SOURCE" "$target"
        log "Seeded portrait code-server settings"
        return 0
    fi

    python3 - "$SETTINGS_SOURCE" "$target" <<'PY'
import json
import sys
from pathlib import Path

source = Path(sys.argv[1])
target = Path(sys.argv[2])
defaults = json.loads(source.read_text(encoding="utf-8"))
settings = json.loads(target.read_text(encoding="utf-8"))
if not isinstance(settings, dict):
    raise ValueError(f"{target} must contain a JSON object")

updated = False
for key, value in defaults.items():
    if key not in settings:
        settings[key] = value
        updated = True

if updated:
    target.write_text(json.dumps(settings, indent=2) + "\n", encoding="utf-8")
PY
    log "Merged missing portrait code-server defaults"
}

seed_code_server_extensions() {
    local ext_target="$AGENTS_HOME/.local/share/code-server/extensions/be5invis.vscode-custom-css"
    [ -d "$EXT_SOURCE" ] || return 0

    mkdir_owned "$(dirname "$ext_target")"
    if [ ! -d "$ext_target" ]; then
        cp -r "$EXT_SOURCE" "$ext_target"
        chown -R "$(home_owner)" "$ext_target"
        log "Seeded custom CSS extension into code-server extensions"
    fi
}

repair_code_server_last_opened() {
    local changed
    changed="$(python3 - "$AGENTS_HOME" <<'PYMIGRATE'
import json, os, stat, sys, uuid
home = sys.argv[1]
fds = []
try:
    fd = os.open(home, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    fds.append(fd)
    owner = os.fstat(fd)
    if owner.st_uid == 0 or owner.st_mode & 0o022:
        raise ValueError("unsafe code-server home owner/mode")
    if os.geteuid() == 0:
        os.setgroups([])
        os.setgid(owner.st_gid)
        os.setuid(owner.st_uid)
    if os.geteuid() != owner.st_uid:
        raise ValueError("code-server owner differs from caller")
    for part in (".local", "share", "code-server"):
        fd = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
        fds.append(fd)
    key = "coder.json"
    state_fd = os.open(key, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    fds.append(state_fd)
    st = os.fstat(state_fd)
    if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_uid != owner.st_uid or st.st_size > 1048576:
        raise ValueError("unsafe code-server state file")
    with os.fdopen(state_fd, "rb", closefd=False) as stream:
        raw = stream.read(1048577)
    if len(raw) > 1048576:
        raise ValueError("code-server state exceeds limit")
    data = json.loads(raw)
    query = data.get("query") if isinstance(data, dict) else None
    if isinstance(query, dict) and query.get("folder") == "/home/coder":
        query["folder"] = "/mnt/mios-root"
        temporary = ".coder.json." + uuid.uuid4().hex
        created = False
        try:
            output = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, stat.S_IMODE(st.st_mode) & 0o777, dir_fd=fd)
            created = True
            with os.fdopen(output, "w", encoding="utf-8") as stream:
                json.dump(data, stream, indent=2)
                stream.write("\n")
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, key, src_dir_fd=fd, dst_dir_fd=fd)
        finally:
            if created:
                try: os.unlink(temporary, dir_fd=fd)
                except FileNotFoundError: pass
        print("changed")
except FileNotFoundError:
    pass
except (OSError, ValueError):
    print("Code-server state migration refused unsafe or invalid input", file=sys.stderr)
    sys.exit(1)
finally:
    for descriptor in reversed(fds):
        os.close(descriptor)
PYMIGRATE
)" || { log "Code-server last-folder migration refused"; return 1; }
    if [[ "$changed" == changed ]]; then
        log "Migrated stale code-server folder to the MiOS root"
    fi
}

# The same layered-loader reads and build-context as miosd run_build_if_missing; an unpinned tag fails.
resolve_build_args() {
    local img tag sb pm
    img="$("$TOML_GET" image.sidecars code_server)"; tag="${img##*:}"
    case "$img" in *:*) ;; *) tag="" ;; esac
    case "$tag" in ""|latest|*/*) log "ERROR: [image.sidecars].code_server '$img' has no pinned tag"; return 1 ;; esac
    sb="$("$TOML_GET" theme.edge code_server_scrollbar_px)"; pm="$("$TOML_GET" theme.edge code_server_perimeter_px)"
    [ -n "$sb" ] && [ -n "$pm" ] || { log "ERROR: [theme.edge] code_server_scrollbar_px/code_server_perimeter_px unresolved"; return 1; }
    BUILD_ARGS=(--build-arg "MIOS_CODE_SERVER_VERSION=$tag" --build-arg "CODE_SERVER_SCROLLBAR_PX=$sb"
                --build-arg "CODE_SERVER_PERIMETER_PX=$pm" --build-context mios=/)
}

# Sourced (by test_mios_unit_hardening.py) for the seeders alone.
[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0

seed_code_server_settings
seed_code_server_extensions
repair_code_server_last_opened

if command -v miosd >/dev/null 2>&1; then
    miosd build-if-missing agents
    exit 0
fi

[ -f "$CF" ] || { log "ERROR: $CF missing"; exit 1; }

NEED_BUILD=0
if ! podman image exists "$IMG"; then
    NEED_BUILD=1; log "Image $IMG missing -> build"
else
    _img_epoch="$(date -d "$(podman image inspect -f '{{.Created}}' "$IMG" 2>/dev/null)" +%s 2>/dev/null || echo 0)"
    for _src in "$CF" "$CSS" "$PATCHER"; do
        _src_epoch="$(stat -c %Y "$_src" 2>/dev/null || echo 0)"
        if [ "$_img_epoch" -gt 0 ] && [ "$_src_epoch" -gt "$_img_epoch" ]; then
            NEED_BUILD=1; log "$_src newer than image -> rebuild"; break
        fi
    done
    [ "$NEED_BUILD" = 1 ] || log "Image $IMG current; nothing to build"
fi
[ "$NEED_BUILD" = 1 ] || exit 0

resolve_build_args
log "Building $IMG from $CF "
if ! podman build --network=host "${BUILD_ARGS[@]}" -t "$IMG" -f "$CF" "$CTX"; then
    log "ERROR: $IMG build failed. Cleaning up intermediate containers/images"
    podman image prune --force >/dev/null 2>&1 || true
    exit 1
fi
log "Built $IMG"
