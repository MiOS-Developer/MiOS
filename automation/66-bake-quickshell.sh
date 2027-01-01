#!/bin/bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Installs Qt6 build-time tools, clones the quickshell repository, gates it on closed Qt property update groups
# (src/quickshell/check-update-groups.py; carries the HyprlandToplevel fix for older refs), compiles it, and deploys the default declarative QML pa...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"

DESTDIR="${QUICKSHELL_DESTDIR:-${DESTDIR:-}}"

if [[ "${QUICKSHELL_SKIP_DEPS:-0}" != 1 ]] && command -v install_packages >/dev/null; then
    mios_log "Installing Qt6 build dependencies"
    install_packages "quickshell-build" || mios_log "quickshell-build packages not installable here; using what is present"
fi

mios_log "Compiling quickshell from upstream"
source "${SCRIPT_DIR}/lib/common.sh" 2>/dev/null || true

# Native wallpaper color management host must be built against the exact Qt
# private RHI ABI in this image; the existing Qt desktop build catalog owns
# these dependencies. This small local-source build is independent of the
# upstream Quickshell cache.
_hdr_source="${SCRIPT_DIR}/../tools/native/mios-wallpaper-hdr-host"
_hdr_build="$(mktemp -d /tmp/mios-wallpaper-hdr-build.XXXXXXXX)"
cmake -S "$_hdr_source" -B "$_hdr_build" -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build "$_hdr_build" --parallel 2
DESTDIR="$DESTDIR" cmake --install "$_hdr_build" --prefix /usr
rm -rf -- "$_hdr_build"
# Recompile only the HDR shader from checked-in source using this image Qt;
# keep the existing SDR and simulation binaries unchanged.
_hdr_shaders="${DESTDIR}/usr/share/mios/wallpaper/shaders"
install -d "$_hdr_shaders"
/usr/lib64/qt6/bin/qsb --glsl "300es,330" -O \
    -o "$_hdr_shaders/ocean-present-hdr.frag.qsb" \
    "${SCRIPT_DIR}/../usr/share/mios/wallpaper/shaders/ocean-present-hdr.frag"


PIN_REF="${MIOS_BUILD_BAKE_REFS_QUICKSHELL:-latest}"
[ "$PIN_REF" != latest ] || PIN_REF="$(/usr/libexec/mios/mios-bake-plan latest-git "${MIOS_URL_QUICKSHELL:-https://github.com/quickshell-mirror/quickshell.git}")" || { echo "quickshell: newest release could not be resolved" >&2; exit 1; }
mios_log "Quickshell pin ref: ${PIN_REF}"

# fetch-verify (task_1645): the resolved ref goes to the SBOM (ADR-0003), never back into the SSOT.
_FV_SBOM="${MIOS_BUILD_FETCH_VERIFY_SBOM:-/usr/share/mios/artifacts/sbom/fetch-refs.tsv}"
fetch_verify_native() { command -v miosd >/dev/null 2>&1 && miosd fetch-verify --help >/dev/null 2>&1; }
fetch_verify_record() { mkdir -p "$(dirname "$_FV_SBOM")" && printf '%s\t%s\t%s\t%s\t%s\n' "$@" >> "$_FV_SBOM"; }
BUILD_DIR="/tmp/quickshell-build"
QUICKSHELL_OK=""
QS_QMLDIR=/usr/lib64/qt6/qml

quickshell_payload_ready() {
    local root="$1"
    [[ -x "${root}/usr/bin/quickshell" && -s "${root}${QS_QMLDIR}/Quickshell/qmldir" &&
       -s "${root}${QS_QMLDIR}/Quickshell/Hyprland/qmldir" ]]
}

# [build.bake_cache.units.quickshell]: keyed, after the build dependencies are installed, on the
# upstream object(s) PIN_REF names; a hit lays the stored install tree over DESTDIR.
_bake_cache=/usr/libexec/mios/mios-bake-plan
_qs_url="${MIOS_URL_QUICKSHELL:-https://github.com/quickshell-mirror/quickshell.git}"
_qs_commit="$(git ls-remote "$_qs_url" "refs/tags/${PIN_REF}" "refs/heads/${PIN_REF}" | awk '{print $1}' | paste -sd, -)" || _qs_commit=""
[[ -n "$_qs_commit" || ! "$PIN_REF" =~ ^[0-9a-f]{40}$ ]] || _qs_commit="$PIN_REF"
_qs_key=""
if [[ "$_qs_commit" =~ ^[0-9a-f]{40}(,[0-9a-f]{40})*$ ]]; then
    _qs_key="$("$_bake_cache" cache key quickshell --root "${SCRIPT_DIR}/.." \
        --ref "url=${_qs_url}" --ref "ref=${PIN_REF}" --ref "commit=${_qs_commit}")" || _qs_key=""
fi
if [[ -n "$_qs_key" ]] && "$_bake_cache" cache restore quickshell "$_qs_key" "${DESTDIR:-/}" --root "${SCRIPT_DIR}/.." \
    && quickshell_payload_ready "$DESTDIR"; then
    QUICKSHELL_OK=1
fi

for attempt in 1 2 3; do
    [[ -z "$QUICKSHELL_OK" ]] || break
    mios_log "Compilation attempt $attempt/3"
    cd /tmp
    rm -rf "$BUILD_DIR"

    if ! git clone "${MIOS_URL_QUICKSHELL:-https://github.com/quickshell-mirror/quickshell.git}" "$BUILD_DIR"; then
        mios_warn "Git clone failed on attempt $attempt"
        sleep $((attempt * 8))
        continue
    fi

    cd "$BUILD_DIR"
    if ! git checkout "$PIN_REF"; then
        mios_warn "Git checkout to $PIN_REF failed on attempt $attempt"
        sleep $((attempt * 8))
        continue
    fi
    # fetch-verify: the checked-out commit must be one the remote named for PIN_REF (annotated tags peel).
    if fetch_verify_native; then
        miosd fetch-verify git --name quickshell --url "$_qs_url" --ref "$PIN_REF" --dir . --sbom "$_FV_SBOM" || exit 1
    else
        _qs_head="$(git rev-parse HEAD)"
        _qs_want="$(git ls-remote "$_qs_url" "refs/tags/${PIN_REF}^{}" "refs/tags/${PIN_REF}" "refs/heads/${PIN_REF}" | awk '{print $1}' | paste -sd, -)"
        [[ "$PIN_REF" =~ ^[0-9a-f]{40}$ ]] && _qs_want="$PIN_REF"
        if [[ ",${_qs_want}," != *",${_qs_head},"* ]]; then
            mios_err "fetch-verify: quickshell ${PIN_REF} is ${_qs_head}, remote names '${_qs_want:-nothing}'; refusing a tampered or moved source"
            exit 1
        fi
        fetch_verify_record quickshell git "$_qs_url" "$PIN_REF" "$_qs_head"
    fi

    git submodule sync --recursive || true
    if ! git submodule update --init --recursive --force; then
        mios_warn "Git submodule update failed on attempt $attempt"
        sleep $((attempt * 8))
        continue
    fi

    # Every Qt property update group must close on all paths (src/quickshell/check-update-groups.py). Quickshell refs
    # before upstream 1bd5b083 return inside one in HyprlandToplevel::updateFromObject(); the shell's computed
    # bindings then freeze and the status island / dock stop reserving their rows (tiled windows run under them).
    # Carry the fix for such refs; refuse a ref that leaks anywhere else.
    check_tool="${SCRIPT_DIR}/../src/quickshell/check-update-groups.py"
    [[ -f "$check_tool" ]] || check_tool="/src/quickshell/check-update-groups.py"
    patch_file="${SCRIPT_DIR}/../src/quickshell/patches/hyprland-toplevel-update-group.patch"
    [[ -f "$patch_file" ]] || patch_file="/src/quickshell/patches/hyprland-toplevel-update-group.patch"

    if ! python3 -I "$check_tool" "$BUILD_DIR/src"; then
        git -C "$BUILD_DIR" apply --verbose "$patch_file" \
            || { mios_err "Quickshell ${PIN_REF} leaks a Qt property update group and the carried fix no longer applies"; exit 1; }
        python3 -I "$check_tool" "$BUILD_DIR/src" \
            || { mios_err "Quickshell ${PIN_REF} still leaks a Qt property update group"; exit 1; }
        mios_log "Quickshell ${PIN_REF}: carried the HyprlandToplevel update-group fix"
    fi

    # Hyprland closes the event socket of a client that falls behind during an event storm (PeerClosedError); upstream
    # Quickshell then never reconnects and the shell stops seeing fullscreen/workspace/window events (the HUD no longer
    # hides under fullscreen windows). Carry the reconnect-and-resync fix until upstream has its own.
    reconnect_patch="${SCRIPT_DIR}/../src/quickshell/patches/hyprland-event-socket-reconnect.patch"
    [[ -f "$reconnect_patch" ]] || reconnect_patch="/src/quickshell/patches/hyprland-event-socket-reconnect.patch"
    if ! grep -q 'eventReconnecting\|scheduleEventReconnect' "$BUILD_DIR/src/wayland/hyprland/ipc/connection.cpp" 2>/dev/null; then
        git -C "$BUILD_DIR" apply --verbose "$reconnect_patch" \
            || { mios_err "Quickshell ${PIN_REF}: the carried Hyprland event-socket reconnect fix no longer applies"; exit 1; }
        mios_log "Quickshell ${PIN_REF}: carried the Hyprland event-socket reconnect fix"
    fi

    # A window-list refresh frees memory Qt still uses: a QML garbage collection during the update group frees the
    # observers of HyprlandToplevel.lastIpcObject, and the request socket is deleted inside its own readyRead. The Dock
    # then dies in Qt::endPropertyUpdateGroup(). The newest upstream release and master still do both; carry the fix until it does not.
    refresh_patch="${SCRIPT_DIR}/../src/quickshell/patches/hyprland-refresh-use-after-free.patch"
    [[ -f "$refresh_patch" ]] || refresh_patch="/src/quickshell/patches/hyprland-refresh-use-after-free.patch"
    if grep -q 'delete requestSocket;' "$BUILD_DIR/src/wayland/hyprland/ipc/connection.cpp" 2>/dev/null; then
        git -C "$BUILD_DIR" apply --verbose "$refresh_patch" \
            || { mios_err "Quickshell ${PIN_REF}: the carried window-list refresh fix no longer applies"; exit 1; }
        mios_log "Quickshell ${PIN_REF}: carried the window-list refresh fix"
    fi

    # Hermetic pkgconfig for GBM if gbm.pc is absent from host
    if ! pkg-config --exists gbm 2>/dev/null && [[ -e /usr/lib64/libgbm.so.1 ]]; then
        mkdir -p "$BUILD_DIR/pkgconfig"
        cat << 'EOF' > "$BUILD_DIR/pkgconfig/gbm.pc"
prefix=/usr
libdir=/usr/lib64
includedir=/usr/include

Name: gbm
Description: Generic Buffer Management
Version: 26.2.4
Libs: -L${libdir} -lgbm
Cflags: -I${includedir}
EOF
        export PKG_CONFIG_PATH="${BUILD_DIR}/pkgconfig:${PKG_CONFIG_PATH:-}"
    fi

    rm -rf build && mkdir -p build && cd build
    cmake_args=(-DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release
                -DCRASH_HANDLER=OFF "-DINSTALL_QMLDIR=$QS_QMLDIR")
    if (cmake -GNinja "${cmake_args[@]}" .. || cmake "${cmake_args[@]}" ..) && \
       (ninja 2>/dev/null || cmake --build . --parallel "$(nproc)" 2>/dev/null || make -j1) && \
       (DESTDIR="$DESTDIR" cmake --install . 2>/dev/null || make install DESTDIR="$DESTDIR"); then
        if quickshell_payload_ready "$DESTDIR"; then
            QUICKSHELL_OK=1
            if [[ -n "$_qs_key" ]]; then
                _qs_keep="$(mktemp -d)"
                DESTDIR="$_qs_keep" cmake --install . >/dev/null \
                    && quickshell_payload_ready "$_qs_keep" \
                    && "$_bake_cache" cache save quickshell "$_qs_key" "$_qs_keep" --root "${SCRIPT_DIR}/.." \
                    || mios_warn "Quickshell install tree not stored in the bake cache"
                rm -rf -- "$_qs_keep"
            fi
            break
        fi
    fi

    mios_warn "Build failed on attempt $attempt"
    sleep $((attempt * 8))
done

if [[ -z "$QUICKSHELL_OK" ]]; then
    mios_warn "Quickshell build failed after 3 attempts"
    exit 1
fi

record_version quickshell "$PIN_REF" "https://github.com/quickshell-mirror/quickshell/tree/${PIN_REF}"

if [[ ! -s "${DESTDIR}/usr/share/mios/quickshell/Config.qml" ]]; then
    mios_log "Writing canonical ${DESTDIR}/usr/share/mios/quickshell/Config.qml"
    mkdir -p "${DESTDIR}/usr/share/mios/quickshell"
    cat << 'EOF' > "${DESTDIR}/usr/share/mios/quickshell/Config.qml"
import QtQuick
import Quickshell

ShellRoot {
    PanelWindow {}
    Sidebar {}
    Notifications { id: notifs }
}
EOF
    chmod 0644 "${DESTDIR}/usr/share/mios/quickshell/Config.qml"
fi
# Fedora's own package installs the same program; this file tells the two apart on a running machine.
printf '{"ref": "%s", "commit": "%s"}\n' "$PIN_REF" "$_qs_commit" > "${DESTDIR}/usr/share/mios/quickshell/build.json"
mios_ok "Installed ${DESTDIR}/usr/bin/quickshell and verified ${DESTDIR}/usr/share/mios/quickshell/Config.qml"
