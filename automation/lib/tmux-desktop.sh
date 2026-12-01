#!/bin/bash
# AI-hint: Resolve the [keybindings.tmux.desktop.source] release (latest, digest-verified, or pinned) and build MiOS-Tmux via `mios-gen build-tmux-desktop`: the Linux binary, or with --target windows tmux.exe; install it with its receipt.
# AI-related: usr/share/mios/mios.toml [keybindings.tmux.desktop.source], usr/share/mios/mios.toml [build.native.windows], tools/native/mios-gen/src/tmux_desktop_build.rs, automation/lib/upstream-latest.sh, automation/59-tools.sh, .github/workflows/mios-ci.yml
# AI-functions: main

set -euo pipefail

main() {
    local usage="usage: tmux-desktop.sh [--target linux|windows] <source-root> <install-root>"
    local target=linux
    if [[ "${1:-}" == --target ]]; then target="${2:?$usage}"; shift 2; fi
    [[ "$target" == linux || "$target" == windows ]] || { echo "[tmux-desktop] ${usage}" >&2; return 2; }
    local root="${1:?$usage}" dest="${2:?$usage}"
    root="$(cd "$root" && pwd)"
    local getter="$root/usr/libexec/mios/mios-toml-get"
    local gen
    gen="$(command -v mios-gen || echo /usr/libexec/mios/mios-gen)"
    [[ -x "$getter" && -x "$gen" ]] || { echo "[tmux-desktop] mios-toml-get and mios-gen are required" >&2; return 1; }
    # shellcheck source=automation/lib/upstream-latest.sh
    source "$root/automation/lib/upstream-latest.sh"
    local get=(env MIOS_TOML_ROOT="$root" "$getter" --vendor)
    local s=keybindings.tmux.desktop.source w=keybindings.tmux.desktop.source.windows
    local version template shape pinned binary name=mios-tmux
    version="$("${get[@]}" $s version)"; template="$("${get[@]}" $s url)"
    shape="$("${get[@]}" $s release_shape)"; pinned="$("${get[@]}" $s sha256 2>/dev/null || true)"
    binary="$("${get[@]}" keybindings.tmux.desktop binary)"
    local le_version le_template le_shape le_pinned triple toolchain
    if [[ "$target" == windows ]]; then
        name=mios-tmux-windows; binary="$("${get[@]}" $w binary)"
        le_version="$("${get[@]}" $w libevent_version)"; le_template="$("${get[@]}" $w libevent_url)"
        le_shape="$("${get[@]}" $w libevent_release_shape)"; le_pinned="$("${get[@]}" $w libevent_sha256 2>/dev/null || true)"
        triple="$("${get[@]}" build.native.windows target)"
        [[ -n "$le_version" && "$binary" == /*.exe && -n "$triple" ]] \
            || { echo "[tmux-desktop] the libevent, .exe binary or target settings are not set" >&2; return 1; }
        # cargo-xwin ([build.native.windows].driver) writes this toolchain file beside its CRT/SDK cache.
        toolchain="${XWIN_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cargo-xwin}/cmake/clang-cl/${triple}-toolchain.cmake"
        [[ -f "$toolchain" ]] || { echo "[tmux-desktop] ${toolchain} is missing: run a cargo-xwin build once" >&2; return 1; }
    fi
    [[ -n "$version" && -n "$shape" && "$template" == https://* && "$binary" == /* ]] \
        || { echo "[tmux-desktop] source version, url, release_shape or binary is not set" >&2; return 1; }
    local work
    work="$(mktemp -d)"
    # shellcheck disable=SC2064  # expand now: the trap must remove this run's directory
    trap "rm -rf -- '$work'" EXIT
    chmod 0700 "$work"
    local resolved release sha url le_release="" le_sha le_url
    # [build.float] comes from the same source root as the table above.
    resolved="$(MIOS_ROOT="$root" mios_tmux_source_fetch "$template" "$version" "$pinned" "$shape" "$work/source.tar.gz")" \
        || { mios_ul_pass $? || { echo "[tmux-desktop] no verified tmux source release" >&2; return 1; }; }
    read -r release sha url <<<"$resolved"
    local args=(--root "$root" --source-archive "$work/source.tar.gz" --build-dir "$work/build"
        --install-root "$work/root" --source-version "$release" --source-sha256 "$sha")
    if [[ "$target" == windows ]]; then
        resolved="$(MIOS_ROOT="$root" mios_release_source_fetch "$le_template" "$le_version" "$le_pinned" "$le_shape" "$work/libevent.tar.gz" libevent)" \
            || { mios_ul_pass $? || { echo "[tmux-desktop] no verified libevent release" >&2; return 1; }; }
        read -r le_release le_sha le_url <<<"$resolved"
        args+=(--target windows --libevent-archive "$work/libevent.tar.gz" --libevent-version "$le_release"
            --libevent-sha256 "$le_sha" --cmake-toolchain "$toolchain")
    fi
    install -d -m 0700 "$work/root"
    "$gen" build-tmux-desktop "${args[@]}"
    install -D -m 0755 "$work/root$binary" "${dest%/}$binary"
    install -D -m 0644 "$work/root$binary.build.json" "${dest%/}$binary.build.json"
    mios_record_resolved "$name" "$release" "$url" "$sha"
    [[ -z "$le_release" ]] || mios_record_resolved libevent-windows "$le_release" "$le_url" "$le_sha"
    echo "[tmux-desktop] installed ${dest%/}$binary (${target}) from ${version} -> ${release}${le_release:+, libevent ${le_release}}"
}

main "$@"
