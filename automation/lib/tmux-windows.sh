#!/bin/bash
# AI-hint: Cross-build the native Windows MiOS-Tmux (tmux.exe) in MiOS-DEV: resolve the floating [keybindings.tmux.desktop.source] release and the libevent release of its .windows table (each proven by GitHub's published asset digest, or by a pinned sha256), then run `mios-gen build-tmux-desktop --target windows` (which re-verifies both, applies the desktop and Windows patches with --fuzz=0, builds with the [build.native.windows] toolchain and audits the DLL imports) and install tmux.exe with its build receipt under an install root.
# AI-related: usr/share/mios/mios.toml [keybindings.tmux.desktop.source.windows], usr/share/mios/mios.toml [build.native.windows], tools/native/mios-gen/src/tmux_windows_build.rs, automation/lib/upstream-latest.sh, automation/lib/tmux-desktop.sh
# AI-functions: main

set -euo pipefail

main() {
    local root="${1:?usage: tmux-windows.sh <source-root> <install-root>}"
    local dest="${2:?usage: tmux-windows.sh <source-root> <install-root>}"
    root="$(cd "$root" && pwd)"
    local getter="$root/usr/libexec/mios/mios-toml-get"
    local gen
    gen="$(command -v mios-gen || echo /usr/libexec/mios/mios-gen)"
    [[ -x "$getter" && -x "$gen" ]] || { echo "[tmux-windows] mios-toml-get and mios-gen are required" >&2; return 1; }
    # shellcheck source=automation/lib/upstream-latest.sh
    source "$root/automation/lib/upstream-latest.sh"
    local get=(env MIOS_TOML_ROOT="$root" "$getter" --vendor)
    local s=keybindings.tmux.desktop.source w=keybindings.tmux.desktop.source.windows
    local version template shape pinned le_version le_template le_shape le_pinned binary target
    version="$("${get[@]}" $s version)"; template="$("${get[@]}" $s url)"; shape="$("${get[@]}" $s release_shape)"
    pinned="$("${get[@]}" $s sha256 2>/dev/null || true)"
    le_version="$("${get[@]}" $w libevent_version)"; le_template="$("${get[@]}" $w libevent_url)"
    le_shape="$("${get[@]}" $w libevent_release_shape)"; le_pinned="$("${get[@]}" $w libevent_sha256 2>/dev/null || true)"
    binary="$("${get[@]}" $w binary)"; target="$("${get[@]}" build.native.windows target)"
    [[ -n "$version" && -n "$le_version" && "$binary" == /*.exe && -n "$target" ]] \
        || { echo "[tmux-windows] the source, libevent, binary or target settings are not set" >&2; return 1; }
    # cargo-xwin ([build.native.windows].driver) writes this toolchain file beside its CRT/SDK cache.
    local cache="${XWIN_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cargo-xwin}"
    local toolchain="$cache/cmake/clang-cl/${target}-toolchain.cmake"
    [[ -f "$toolchain" ]] || { echo "[tmux-windows] ${toolchain} is missing: run a cargo-xwin build once" >&2; return 1; }
    local work
    work="$(mktemp -d)"
    # shellcheck disable=SC2064  # expand now: the trap must remove this run's directory
    trap "rm -rf -- '$work'" EXIT
    chmod 0700 "$work"
    local resolved release sha url le_resolved le_release le_sha le_url
    resolved="$(MIOS_ROOT="$root" mios_release_source_fetch "$template" "$version" "$pinned" "$shape" "$work/source.tar.gz" mios-tmux)" \
        || { mios_ul_pass $? || { echo "[tmux-windows] no verified tmux source release" >&2; return 1; }; }
    read -r release sha url <<<"$resolved"
    le_resolved="$(MIOS_ROOT="$root" mios_release_source_fetch "$le_template" "$le_version" "$le_pinned" "$le_shape" "$work/libevent.tar.gz" libevent)" \
        || { mios_ul_pass $? || { echo "[tmux-windows] no verified libevent release" >&2; return 1; }; }
    read -r le_release le_sha le_url <<<"$le_resolved"
    install -d -m 0700 "$work/root"
    "$gen" build-tmux-desktop --target windows --root "$root" --source-archive "$work/source.tar.gz" \
        --build-dir "$work/build" --install-root "$work/root" \
        --source-version "$release" --source-sha256 "$sha" \
        --libevent-archive "$work/libevent.tar.gz" --libevent-version "$le_release" --libevent-sha256 "$le_sha" \
        --cmake-toolchain "$toolchain"
    install -D -m 0755 "$work/root$binary" "${dest%/}$binary"
    install -D -m 0644 "$work/root$binary.build.json" "${dest%/}$binary.build.json"
    mios_record_resolved mios-tmux-windows "$release" "$url" "$sha"
    mios_record_resolved libevent-windows "$le_release" "$le_url" "$le_sha"
    echo "[tmux-windows] installed ${dest%/}$binary (tmux ${release}, libevent ${le_release})"
}

main "$@"
