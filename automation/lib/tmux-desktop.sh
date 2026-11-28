#!/bin/bash
# AI-hint: Resolve the [keybindings.tmux.desktop.source] release (version "latest" floats to the newest upstream tmux release, proven by GitHub's published asset digest; a concrete version is proven by its pinned sha256), build the patched MiOS desktop tmux through `mios-gen build-tmux-desktop` (which re-verifies the digest, the patch and an admitted build context), install the binary with its build receipt under an install root, and record the resolved release as build output. The image bake (59-tools.sh) and CI's drift-gate job both run it.
# AI-related: usr/share/mios/mios.toml [keybindings.tmux.desktop.source], tools/native/mios-gen/src/tmux_desktop_build.rs, automation/lib/upstream-latest.sh, automation/59-tools.sh, .github/workflows/mios-ci.yml
# AI-functions: main

set -euo pipefail

main() {
    local root="${1:?usage: tmux-desktop.sh <source-root> <install-root>}"
    local dest="${2:?usage: tmux-desktop.sh <source-root> <install-root>}"
    root="$(cd "$root" && pwd)"
    local getter="$root/usr/libexec/mios/mios-toml-get"
    local gen
    gen="$(command -v mios-gen || echo /usr/libexec/mios/mios-gen)"
    [[ -x "$getter" && -x "$gen" ]] || { echo "[tmux-desktop] mios-toml-get and mios-gen are required" >&2; return 1; }
    # shellcheck source=automation/lib/upstream-latest.sh
    source "$root/automation/lib/upstream-latest.sh"
    local get=(env MIOS_TOML_ROOT="$root" "$getter" --vendor)
    local version template shape pinned binary
    version="$("${get[@]}" keybindings.tmux.desktop.source version)"
    template="$("${get[@]}" keybindings.tmux.desktop.source url)"
    shape="$("${get[@]}" keybindings.tmux.desktop.source release_shape)"
    pinned="$("${get[@]}" keybindings.tmux.desktop.source sha256 2>/dev/null || true)"
    binary="$("${get[@]}" keybindings.tmux.desktop binary)"
    [[ -n "$version" && -n "$shape" && "$template" == https://* && "$binary" == /* ]] \
        || { echo "[tmux-desktop] source version, url, release_shape or binary is not set" >&2; return 1; }
    local work
    work="$(mktemp -d)"
    # shellcheck disable=SC2064  # expand now: the trap must remove this run's directory
    trap "rm -rf -- '$work'" EXIT
    chmod 0700 "$work"
    local resolved release sha url
    # [build.float] comes from the same source root as the table above.
    resolved="$(MIOS_ROOT="$root" mios_tmux_source_fetch "$template" "$version" "$pinned" "$shape" "$work/source.tar.gz")" \
        || { mios_ul_pass $? || { echo "[tmux-desktop] no verified tmux source release" >&2; return 1; }; }
    read -r release sha url <<<"$resolved"
    install -d -m 0700 "$work/root"
    "$gen" build-tmux-desktop --root "$root" --source-archive "$work/source.tar.gz" \
        --build-dir "$work/build" --install-root "$work/root" \
        --source-version "$release" --source-sha256 "$sha"
    install -D -m 0755 "$work/root$binary" "${dest%/}$binary"
    install -D -m 0644 "$work/root$binary.build.json" "${dest%/}$binary.build.json"
    mios_record_resolved mios-tmux "$release" "$url" "$sha"
    echo "[tmux-desktop] installed ${dest%/}$binary ($("${dest%/}$binary" -V)) from ${version} -> ${release}"
}

main "$@"
