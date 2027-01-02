#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs Hyprland tiling compositor, XWayland, window routing helpers, and constructs the base layout configuration inside...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=/dev/null
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/packages.sh"
_rpm_source_root="$(cd "${SCRIPT_DIR}/.." && pwd)"
_rpm_artifacts() { /usr/libexec/mios/mios-gen rpm-artifacts --root / --source-root "$_rpm_source_root" "$@"; }

_check_user_units() (
    local source_root="$1" scope="$1" path
    if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
        # A root Git checkout also contains RPM-owned units. Keep every tracked
        # MiOS unit (including undeclared ones), its current edits and absences.
        scope="$(mktemp -d)"
        trap 'rm -rf -- "$scope"' EXIT
        git -C "$source_root" ls-files -z -- usr/share/mios/mios.toml usr/lib/systemd/user > "$scope/paths"
        while IFS= read -r -d '' path; do
            [[ -e "$source_root/$path" || -L "$source_root/$path" ]] || continue
            (cd "$source_root" && cp --parents -P -- "$path" "$scope")
        done < "$scope/paths"
    fi
    /usr/libexec/mios/mios-unit-gen --root "$scope" --user --check
)

# The inherited hardware phase has already handled the GPU. Only the Full
# Xbox section needs out-of-tree modules and the matching signing policy.
if [[ -n "${MIOS_DELTA_FROM:-}" ]] && _in_build_profile xbox && _is_section_enabled xbox; then
    _kernel="$(find /usr/lib/modules -mindepth 1 -maxdepth 1 -printf '%f\n' | sort -V | tail -1)"
    [[ -n "$_kernel" ]] || exit 1
    mios_install_xbox_modules "$_kernel"
    source "${SCRIPT_DIR}/lib/module-sign.sh"
    mios_sign_modules "$_kernel" "/usr/lib/modules/$_kernel/extra"
fi

mios_log "Installing Hyprland compositor & tools"
# Select the compositor before installation using the same ABI hold as its native rebuild/plugins.
_hl_package="$(/usr/libexec/mios/mios-gen build-hyprland --root / --package-spec)"
# A live host keeps the build it has: a newer stock release would replace the patched one and strand its plugins.
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]] && rpm -q --quiet hyprland; then _hl_package="$(rpm -q hyprland)"; fi
install_packages_strict "hyprland" "hyprland" "$_hl_package"
# MiOS compositor patch series ([desktop.hyprland.compositor]): rebuild the installed release with it and replace the
# stock package (Release tagged, e.g. 2.mios1) before any plugin is built against it.
# Remove build-only dependencies after retaining the patched compositor/SDK runtime closure.
_hl_rpms="$(mktemp -d)"
# The provider may own the SDK in the main RPM or in a matching devel RPM.
_hl_select_rpms() {
    _hl_binary_rpms=("$_hl_rpms"/hyprland-[0-9]*.rpm)
    [[ ${#_hl_binary_rpms[@]} -eq 1 && -f "${_hl_binary_rpms[0]}" ]] \
        || { mios_err "Exactly one patched compositor binary RPM is required"; return 1; }
    local sdk
    for sdk in "$_hl_rpms"/hyprland-devel-[0-9]*.rpm; do
        [[ -f "$sdk" ]] && _hl_binary_rpms+=("$sdk")
    done
    return 0
}
_hl_cleanup_builddeps() {
    local before="$1" keep current
    keep="$(mktemp)" current="$(mktemp)"
    rpm -qp --qf '%{NAME}\n' "${_hl_binary_rpms[@]}" > "$keep"
    mapfile -t _hl_keep_names < "$keep"
    # A system-SDK compositor needs its runtime libraries and the SDK's own
    # dependencies. Never remove them as newly installed build dependencies.
    if ! dnf -q --cacheonly repoquery --installed --providers-of=requires --recursive \
            --queryformat '%{name}\n' "${_hl_keep_names[@]}" >> "$keep"; then
        rm -f -- "$keep" "$current"
        mios_err "Cannot resolve the installed compositor/SDK dependency closure"
        return 1
    fi
    sort -u -o "$keep" "$keep"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$current"
    mapfile -t _hl_added < <(comm -13 "$before" "$current" | grep -vxFf "$keep" || true)
    if ((${#_hl_added[@]})); then
        dnf -y remove --noautoremove "${_hl_added[@]}" || { rm -f -- "$keep" "$current"; return 1; }
    fi
    rm -f -- "$keep" "$current"
}
_hl_produce() {
    _hl_before="$(mktemp)"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$_hl_before"
    # [build.bake_cache.units.hyprland]: the RPMs this rebuild consumes, keyed on the stock release it rebuilds.
    # The cache holds the unsigned build output only. Both paths sign the binary RPMs here, so a signature never
    # depends on cache contents, and a signing failure is fatal on either path (there is no unsigned fallback).
    # A stored RPM that fails to install is rebuilt from source like any miss.
    _bake_cache=/usr/libexec/mios/mios-bake-plan
    _hl_key="$("$_bake_cache" cache key hyprland --root "${SCRIPT_DIR}/..")" || _hl_key=""
    _hl_sign_install() {
        _hl_select_rpms || return 1
        _rpm_artifacts sign --rpm "${_hl_binary_rpms[@]}" \
            || { mios_err "The patched compositor RPMs could not be signed"; exit 1; }
        dnf -y install "${_hl_binary_rpms[@]}"
    }
    if ! { [[ -n "$_hl_key" ]] && "$_bake_cache" cache restore hyprland "$_hl_key" "$_hl_rpms" --root "${SCRIPT_DIR}/.." \
            && _hl_sign_install; }; then
        find "$_hl_rpms" -mindepth 1 -delete
        /usr/libexec/mios/mios-gen build-hyprland --root / --out "$_hl_rpms"
        # Store the build output before signing rewrites the binary RPMs in place.
        if [[ -n "$_hl_key" ]]; then
            _hl_keep="$(mktemp -d)"
            mkdir -p "$_hl_keep/source"
            _hl_select_rpms
            cp -- "${_hl_binary_rpms[@]}" "$_hl_keep/" && cp -- "$_hl_rpms"/source/*.src.rpm "$_hl_keep/source/" \
                && "$_bake_cache" cache save hyprland "$_hl_key" "$_hl_keep" --root "${SCRIPT_DIR}/.." \
                || mios_warn "Patched compositor RPMs not stored in the bake cache"
            rm -rf -- "$_hl_keep"
        fi
        _hl_sign_install
    fi
    unset -f _hl_sign_install
    _hl_cleanup_builddeps "$_hl_before" || return 1
    rm -f -- "$_hl_before"
    _hl_sources=("$_hl_rpms"/source/*.src.rpm)
    [[ ${#_hl_sources[@]} -eq 1 && -f "${_hl_sources[0]}" ]] || { mios_err "Matching compositor SDK source is missing or ambiguous"; exit 1; }
    _rpm_artifacts retain --producer hyprland --rpm "${_hl_binary_rpms[@]}" --source-rpm "${_hl_sources[@]}"
}
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    # Only the build container compiles the plugins, which must match the compositor. A live host keeps
    # both: a compositor installed here from the bake cache would leave the desktop without its plugins.
    _hl_rc=1
    mios_warn "Patched compositor not rebuilt on this host; keeping the installed compositor and plugins"
else
    _hl_produce
    _hl_rc=0
fi
install_packages_strict "console-pointer"
# ShaderGlass overlay pane ([desktop.shaderglass]): Wine + DXVK, then the GPL-3 release itself.
install_packages "shaderglass"
# [desktop.shaderglass.bake]: the [build.pins.shaderglass] release (proven by its pinned sha256) and WineCap
# built from the same tag plus the MiOS patches by `miosd shaderglass bake`, into install_dir, with the GPL-3
# section 6 Corresponding Source in bake.source_dir. The builder packages are build-only and leave with it.
# Hosts update it with `miosd shaderglass install` (into update_dir; /usr is the image's).
_sg_bake() {
    local miosd="" c pin version dir before after
    local -a builder added
    for c in /usr/bin/miosd /usr/libexec/mios/miosd; do [[ -x "$c" ]] && { miosd="$c"; break; }; done
    [[ -n "$miosd" ]] || { mios_err "ShaderGlass bake: no miosd in the image"; return 1; }
    pin="$(/usr/libexec/mios/mios-toml-get desktop.shaderglass.bake pin)"
    version="$(MIOS_TOML_ROOT="$_rpm_source_root" "$_rpm_source_root/usr/libexec/mios/mios-toml-get" --vendor "build.pins.${pin}" version)"
    [[ -n "$pin" && -n "$version" ]] || { mios_err "ShaderGlass bake: [build.pins.${pin:-?}] pins no version"; return 1; }
    if [[ -z "$(MIOS_TOML_ROOT="$_rpm_source_root" "$_rpm_source_root/usr/libexec/mios/mios-toml-get" --vendor "build.pins.${pin}.assets.$(uname -m)" name)" ]]; then
        mios_warn "ShaderGlass: [build.pins.${pin}] has no $(uname -m) release; this image carries none"
        return 0
    fi
    # shellcheck source=automation/lib/upstream-latest.sh
    source "${SCRIPT_DIR}/lib/upstream-latest.sh"
    dir="$(mktemp -d)" before="$(mktemp)" after="$(mktemp)"
    # Every command is checked: this runs under `||`, where set -e does not apply. An empty snapshot would
    # make every installed package look new below.
    rpm -qa --qf '%{NAME}\n' | sort -u > "$before" && [[ -s "$before" ]] || return 1
    mapfile -t builder < <(/usr/libexec/mios/mios-toml-get desktop.shaderglass.winecap.builder packages | jq -r '.[]')
    ((${#builder[@]})) || { mios_err "ShaderGlass bake: [desktop.shaderglass.winecap.builder].packages is empty"; return 1; }
    _dnf_retry_exec "$DNF_BIN" "${DNF_SETOPT[@]}" install -y "${DNF_OPTS[@]}" --exclude=PackageKit "${builder[@]}" \
        || { mios_err "ShaderGlass bake: the WineCap builder packages did not install"; return 1; }
    mios_pinned_asset "$pin" "$version" "$dir" ShaderGlass \
        || { mios_err "ShaderGlass ${version}: no verified release asset"; return 1; }
    "$miosd" shaderglass bake --root / --archive "$mios_pin_file" --patch-root "$_rpm_source_root" || return 1
    mios_record_resolved ShaderGlass "$version" "${mios_pin_url} (${mios_pin_source})" "$mios_pin_sha"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$after" && [[ -s "$after" ]] || return 1
    mapfile -t added < <(comm -13 "$before" "$after")
    if ((${#added[@]})); then
        dnf -y remove --noautoremove "${added[@]}" || { mios_err "ShaderGlass bake: builder packages not removed"; return 1; }
    fi
    rm -rf -- "$dir" "$before" "$after"
}
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    mios_warn "ShaderGlass not baked on a live host (/usr is the image's); \`miosd shaderglass install\` updates it"
elif ! _in_build_profile shaderglass; then
    mios_log "ShaderGlass: outside the build profile; not baked"
elif [[ "$(/usr/libexec/mios/mios-toml-get desktop.shaderglass.bake enabled)" != true ]]; then
    mios_log "ShaderGlass: [desktop.shaderglass.bake].enabled = false; not baked"
else
    _sg_bake || { mios_err "ShaderGlass was not baked"; exit 1; }
fi
systemctl enable gpm.service mios-console-theme.service mios-boot-display-report.service

# Render each imperative generator's installed surface from the merged build SSOT (MIOS_VENDOR_TOML), so operator edits ship.
for _gen in ux/wm_config_gen.py desktop/gpu_terminal.py win/wt_profile_inject.py; do
    python3 "/usr/libexec/mios/${_gen}" --write-fixture /
done
# The plugins build against the compositor source this run produced.
if (( _hl_rc == 0 )); then
    _hl_sources=("$_hl_rpms"/source/*.src.rpm)
    /usr/libexec/mios/mios-gen build-hyprglass --root / --srpm "${_hl_sources[0]}"
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name hyprbars --srpm "${_hl_sources[0]}"
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name windowshade --srpm "${_hl_sources[0]}"
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name mios-wobbly --srpm "${_hl_sources[0]}"
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name hypr3d --srpm "${_hl_sources[0]}"
    # Compiled CRT interface is an image-producer postcondition, not a lean source-CI assumption.
    if [[ "$(/usr/libexec/mios/mios-toml-get desktop.hyprland.hypr3d enabled)" == true ]]; then
        _h3d_artifact="$(/usr/libexec/mios/mios-toml-get desktop.hyprland.hypr3d path)"
        MIOS_HYPR3D_SO="$_h3d_artifact" python3 "${SCRIPT_DIR}/../tests/test-hypr3d-crt.py" TestHypr3DCrtBinary
    fi
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name mios-pacing --srpm "${_hl_sources[0]}"
    /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name mios-appmenu --srpm "${_hl_sources[0]}"
    # Upstream's cursor hooks support x86_64 only. Other architectures use the native cursor.
    if [[ $(uname -m) == x86_64 ]]; then
        /usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name dynamic-cursors --srpm "${_hl_sources[0]}"
    fi
fi
rm -rf -- "$_hl_rpms"

# Rebuild xdg-desktop-portal-hyprland with the PipeWire reconnect patch
# ([desktop.hyprland.xdph]). A live host keeps the running portal binary.
_xdph_bake() {
    local url version patch binary tag build before after body
    # shellcheck source=/dev/null
    source "${SCRIPT_DIR}/lib/common.sh"
    url="${MIOS_DESKTOP_HYPRLAND_XDPH_SOURCE_REPOSITORY:-}"
    version="${MIOS_DESKTOP_HYPRLAND_XDPH_VERSION:-}"
    patch="${MIOS_DESKTOP_HYPRLAND_XDPH_PATCH:-}"
    binary="${MIOS_DESKTOP_HYPRLAND_XDPH_BINARY:-}"
    [[ -n "$url" && -n "$version" && -n "$patch" && -n "$binary" ]] \
        || { mios_err "xdph bake: [desktop.hyprland.xdph] is missing source_repository, version, patch or binary"; return 1; }
    [[ "$patch" = /* ]] || patch="${_rpm_source_root}/${patch}"
    [[ -f "$patch" ]] || { mios_err "xdph bake: reconnect patch is missing: $patch"; return 1; }
    if [[ ! -x "$binary" ]] && ! rpm -q --quiet xdg-desktop-portal-hyprland; then
        mios_log "xdph bake: portal backend is not installed; skip"
        return 0
    fi
    tag="v${version#v}"
    before="$(mktemp)"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$before" && [[ -s "$before" ]] || return 1
    install_packages "xdph-build" || { mios_err "xdph bake: builder packages did not install"; rm -f -- "$before"; return 1; }
    # v1.5.0 configures its share-picker unconditionally. The compositor RPM
    # cleanup may legitimately have removed its build-only SDK, and the
    # category installer can skip unavailable packages. Prove the upstream
    # pkg-config constraints before fetching or configuring the source.
    pkg-config --print-errors --exists 'hyprtoolkit >= 0.6.0' \
        || { mios_err "xdph bake: hyprtoolkit SDK unavailable or too old"; rm -f -- "$before"; return 1; }
    # Fedora ships hyprwayland-scanner-devel without proxy() support required by
    # XDPH WorkspaceTracker.cpp and it conflicts on /usr/bin/hyprwayland-scanner
    # with nett00n-hyprland's hyprwayland-scanner; swap it before compile.
    local _hws_ver=""
    if rpm -q --quiet hyprwayland-scanner-devel; then
        dnf -y remove --noautoremove hyprwayland-scanner-devel || true
        dnf -y install --allowerasing hyprwayland-scanner || true
    fi
    if ! pkg-config --exists hyprwayland-scanner; then
        _hws_ver="$(rpm -q --qf '%{VERSION}' hyprwayland-scanner 2>/dev/null || true)"
        [[ -x /usr/bin/hyprwayland-scanner && -n "$_hws_ver" ]] \
            || { mios_err "xdph bake: hyprwayland-scanner unavailable"; rm -f -- "$before"; return 1; }
    fi
    build="$(mktemp -d)"
    local _pc_path="${PKG_CONFIG_PATH:-}"
    if [[ -n "$_hws_ver" ]]; then
        mkdir -p "$build/pkgconfig"
        printf 'Name: hyprwayland-scanner\nDescription: Hyprland wayland scanner\nVersion: %s\n' "$_hws_ver" \
            > "$build/pkgconfig/hyprwayland-scanner.pc"
        _pc_path="$build/pkgconfig${_pc_path:+:$_pc_path}"
        PKG_CONFIG_PATH="$_pc_path" pkg-config --print-errors --exists hyprwayland-scanner \
            || { mios_err "xdph bake: hyprwayland-scanner pkg-config synthesis failed"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    fi
    git clone --branch "$tag" --depth 1 --recurse-submodules "$url" "$build/src" \
        || { mios_err "xdph bake: clone of ${url} ${tag} failed"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    body="$build/reconnect.patch"
    grep -v '^#' "$patch" > "$body"
    git -C "$build/src" apply --verbose "$body" \
        || { mios_err "xdph bake: reconnect patch no longer applies to ${tag}"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    PKG_CONFIG_PATH="$_pc_path" cmake -S "$build/src" -B "$build/out" -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release -DSYSTEMD_SERVICES=OFF \
        && cmake --build "$build/out" --parallel "$(nproc)" \
        || { mios_err "xdph bake: compile of ${tag} failed"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    install -D -m 0755 "$build/out/xdg-desktop-portal-hyprland" "$binary" \
        || { mios_err "xdph bake: could not install $binary"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    grep -aFq 'PipeWire reconnect failed after a stale portal backend' "$binary" \
        || { mios_err "xdph bake: installed binary is missing the reconnect fix"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    local picker="${MIOS_DESKTOP_HYPRLAND_XDPH_STOCK_PICKER:-hyprland-share-picker}" picker_out=""
    [[ "$picker" = /* ]] || picker="/usr/bin/${picker}"
    for _pc in "$build/out/hyprland-share-picker/hyprland-share-picker" "$build/out/hyprland-share-picker"; do
        if [[ -f "$_pc" ]]; then picker_out="$_pc"; break; fi
    done
    [[ -n "$picker_out" ]] \
        || { mios_err "xdph bake: rebuilt hyprland-share-picker artifact missing from build output"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    install -D -m 0755 "$picker_out" "$picker" \
        || { mios_err "xdph bake: could not install $picker"; rm -rf -- "$build"; rm -f -- "$before"; return 1; }
    after="$(mktemp)"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$after" && [[ -s "$after" ]] || { rm -rf -- "$build"; rm -f -- "$before" "$after"; return 1; }
    mapfile -t added < <(comm -13 "$before" "$after")
    # Remove only build-only SDKs (-devel/-static/-headers) so newly pulled
    # runtime libraries (such as hyprtoolkit) remain for the installed daemon
    # and share-picker.
    local -a remove_sdk=()
    local _pkg
    for _pkg in "${added[@]}"; do
        case "$_pkg" in
            *-devel|*-static|*-headers) remove_sdk+=("$_pkg") ;;
        esac
    done
    if ((${#remove_sdk[@]})); then
        dnf -y remove --noautoremove "${remove_sdk[@]}" || { mios_err "xdph bake: builder SDK packages not removed"; rm -rf -- "$build"; rm -f -- "$before" "$after"; return 1; }
    fi
    rm -rf -- "$build"
    # Post-cleanup runtime closure gate: both rebuilt daemon and share-picker
    # must remain executable with zero missing shared libraries under a clean loader env.
    local _bin _ldd_out
    for _bin in "$binary" "$picker"; do
        [[ -x "$_bin" ]] || { mios_err "xdph bake: post-cleanup binary not executable: $_bin"; rm -f -- "$before" "$after"; return 1; }
        _ldd_out="$(unset LD_LIBRARY_PATH; ldd "$_bin" 2>&1)" || { mios_err "xdph bake: ldd failed on $_bin: $_ldd_out"; rm -f -- "$before" "$after"; return 1; }
        if printf '%s\n' "$_ldd_out" | grep -q 'not found'; then
            mios_err "xdph bake: runtime closure broken for $_bin: $(printf '%s\n' "$_ldd_out" | grep 'not found')"
            rm -f -- "$before" "$after"; return 1
        fi
    done
    rm -f -- "$before" "$after"
    mios_ok "xdph ${tag}: installed PipeWire reconnect rebuild at ${binary} and picker at ${picker}"
}
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    mios_warn "xdph not rebuilt on a live host; keeping the installed portal backend"
else
    _xdph_bake || { mios_err "xdph PipeWire reconnect rebuild failed"; exit 1; }
fi

# The fallback and remote greeters share an owned GNU/NSS RPM. A stock distro
# upgrade must not quietly replace the login-name/display-name correction.
_tg_root="$(cd "${SCRIPT_DIR}/.." && pwd)"
_tg_get() { MIOS_TOML_ROOT="$_tg_root" "$_tg_root/usr/libexec/mios/mios-toml-get" --vendor desktop.greeter.tuigreet_source "$1"; }
_tg_package="$(_tg_get package_name)"
_tg_sources="$(_tg_get source_install_dir)"
_tg_out="$(mktemp -d)"
_tg_before="$(mktemp)"
rpm -qa --qf '%{NAME}\n' | sort -u > "$_tg_before"
install_packages_strict "tuigreet-build"
_tg_produce() {
    /usr/libexec/mios/mios-gen build-tuigreet --root "$_tg_root" --out "$_tg_out"
    _tg_rpms=("$_tg_out"/*.rpm)
    _tg_srpms=("$_tg_out"/source/*.src.rpm)
    [[ ${#_tg_rpms[@]} -eq 1 && -f "${_tg_rpms[0]}" && ${#_tg_srpms[@]} -eq 1 && -f "${_tg_srpms[0]}" ]] \
        || { mios_err "The patched greeter must have one binary RPM and its matching source RPM"; exit 1; }
    _rpm_artifacts sign --rpm "${_tg_rpms[@]}"
    if ! _tg_provider="$(rpm -q --whatprovides /usr/bin/tuigreet --qf '%{NAME}\n')"; then
        [[ ! -e /usr/bin/tuigreet && ! -L /usr/bin/tuigreet ]] \
            || { mios_err "Refusing to replace an unowned greeter executable"; exit 1; }
        dnf -y install "${_tg_rpms[0]}"
    elif [[ "$_tg_provider" == "$_tg_package" ]]; then
        dnf -y reinstall "${_tg_rpms[0]}"
    else
        rpm -qp --qf '[%{CONFLICTNAME}\n]' "${_tg_rpms[0]}" | grep -Fx -- "$_tg_provider" \
            || { mios_err "Unreviewed installed greeter provider: $_tg_provider"; exit 1; }
        dnf -y swap "$_tg_provider" "${_tg_rpms[0]}"
    fi
    rpm -q --quiet -- "$_tg_package"
    _rpm_artifacts retain --producer tuigreet --rpm "${_tg_rpms[@]}" --source-rpm "${_tg_srpms[@]}"
    _rpm_artifacts seal
    install -D -m 0644 "${_tg_srpms[0]}" "$_tg_sources/$(basename "${_tg_srpms[0]}")"
    install -D -m 0644 "$_tg_out/build.json" "$_tg_sources/build.json"
    install -D -m 0644 "$_tg_out/source/vendor-inventory.json" "$_tg_sources/vendor-inventory.json"
}
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]]; then
    # As with the compositor: a live host that cannot build the patched greeter keeps its installed one.
    set +e; ( set -e; _tg_produce ); _tg_rc=$?; set -e
    (( _tg_rc == 0 )) || mios_warn "Patched greeter not rebuilt on this host; keeping the installed greeter"
else
    _tg_produce
fi
mapfile -t _tg_added < <(rpm -qa --qf '%{NAME}\n' | sort -u | comm -13 "$_tg_before" - | grep -vxF -- "$_tg_package")
if ((${#_tg_added[@]})); then dnf -y remove --noautoremove "${_tg_added[@]}"; fi
rm -f -- "$_tg_before"
rm -rf -- "$_tg_out"
unset -f _tg_get
/usr/libexec/mios/mios-gen render-hyprland --root /
# Check before rendering can overwrite a drifted or missing tracked unit.
_check_user_units "$_rpm_source_root"
# Project the user session from the same SSOT before registering the login entry.
while IFS= read -r _unit; do
    _rendered="$(mktemp)"
    /usr/libexec/mios/mios-unit-gen --root / --user --render "$_unit" > "$_rendered"
    install -D -m 0644 "$_rendered" "/usr/lib/systemd/user/$_unit"
    rm -f -- "$_rendered"
done < <(/usr/libexec/mios/mios-unit-gen --root / --user --list)
/usr/libexec/mios/mios-gen render-console-theme --root /
/usr/libexec/mios/mios-sync-theme --bridge-only
/usr/libexec/mios/mios-dotfiles-render render rofi
install -D -m 0644 /usr/share/mios/rofi/config.rasi /etc/skel/.config/rofi/config.rasi
python3 /usr/libexec/mios/mios-theme-render --gtk --qt --config-root /etc/skel/.config
/usr/libexec/mios/mios-gen render-tmux-theme --write-fixture /
# The whole merged SSOT: the renderer reads [keybindings] and the tables it names ([theme.tmux.console], ...).
python3 -c 'import json,sys; sys.path.insert(0,"/usr/lib/mios"); import mios_toml; json.dump(mios_toml.load_merged(),open("/tmp/mios-keybindings-build.json","w"))'
/usr/libexec/mios/mios-unit-gen keybindings --from-json /tmp/mios-keybindings-build.json --emit-json | \
    python3 -c 'import json,sys,pathlib; d=json.load(sys.stdin); [(pathlib.Path("/")/p).parent.mkdir(parents=True,exist_ok=True) or (pathlib.Path("/")/p).write_text(v) for p,v in d.items()]'
rm -f /tmp/mios-keybindings-build.json
command -v dconf >/dev/null && dconf update
mios_ok "Rendered Hyprland, Sway, Alacritty, WSL terminal profile and tmux theme from mios.toml"

# After the RPM, which ships its own copy at this path; the tracked overlay file is the one source.
_session="${SCRIPT_DIR}/../usr/share/wayland-sessions/hyprland.desktop"
[ -f "$_session" ] || _session="${CTX:-/ctx}/usr/share/wayland-sessions/hyprland.desktop"
[[ "$_session" -ef /usr/share/wayland-sessions/hyprland.desktop ]] || install -D -m 0644 "$_session" /usr/share/wayland-sessions/hyprland.desktop
mios_ok "Registered /usr/share/wayland-sessions/hyprland.desktop"

mkdir -p /etc/hypr
if [[ ! -e /etc/hypr/hyprland.conf ]]; then
    ln -sf /usr/share/mios/hyprland/hyprland.conf /etc/hypr/hyprland.conf
fi

# Seed the native Lua entry used by current Hyprland.
install -D -m 0644 /etc/skel/.config/hypr/hyprland.lua /etc/hypr/hyprland.lua
