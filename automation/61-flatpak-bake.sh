#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Installs operator-selected Flatpaks into the system image during the build process to ensure the final deployment (ISO, VHD...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Resolver defaults must not replace an explicit build-argument selection.
_selected_flatpaks="${MIOS_DESKTOP_FLATPAKS-}"
_selected_flatpaks_set="${MIOS_DESKTOP_FLATPAKS+x}"
source "${SCRIPT_DIR}/lib/common.sh"

FLATPAK_LIST="${MIOS_DESKTOP_FLATPAKS:-}"
if [[ -n "$_selected_flatpaks_set" ]]; then
    FLATPAK_LIST="$_selected_flatpaks"
    export MIOS_DESKTOP_FLATPAKS="$FLATPAK_LIST"
elif [[ -r /tmp/build/usr/share/mios/flatpak-list ]]; then
    FLATPAK_LIST="$(tr '\n' ',' < /tmp/build/usr/share/mios/flatpak-list | sed 's/,*$//')"
fi
if [[ -z "$FLATPAK_LIST" && -z "$_selected_flatpaks_set" ]] && [[ -r /tmp/build/mios.toml ]]; then
    FLATPAK_LIST="$(awk '/^\[desktop\]/,/^\[/{ if ($0 ~ /^\[desktop\]/) next; if ($0 ~ /^\[/) exit; print }' \
                   /tmp/build/mios.toml \
        | grep -oE '"[^"]+"' \
        | tr -d '"' \
        | grep -E '^[A-Za-z][A-Za-z0-9_-]*(\.[A-Za-z][A-Za-z0-9_-]*){2,}$' \
        | tr '\n' ',' \
        | sed 's/,*$//')"
fi

if [[ -z "${FLATPAK_LIST// /}" ]]; then
    mios_skip "no Flatpaks selected (mios.toml [desktop].flatpaks empty)"
    exit 0
fi

if ! command -v flatpak >/dev/null 2>&1; then
    mios_err "Selected Flatpaks require the Flatpak binary"
    exit 1
fi

# Fedora's OCI remote needs a session bus even in a headless image build.
# Always use a private, live bus rather than inheriting a stale desktop address.
if [[ "${1:-}" != --mios-flatpak-session ]]; then
    command -v dbus-run-session >/dev/null 2>&1 || {
        mios_err "Selected Flatpaks require dbus-run-session (dbus-daemon)"
        exit 1
    }
    exec dbus-run-session -- bash "$0" --mios-flatpak-session "$@"
fi
shift

_oci_authenticator_pid=""
_user_sysctl_bound=0
_flatpak_bake_cleanup() {
    if [[ -n "$_oci_authenticator_pid" ]]; then
        kill "$_oci_authenticator_pid" 2>/dev/null || true
        wait "$_oci_authenticator_pid" 2>/dev/null || true
    fi
    if (( _user_sysctl_bound )); then
        umount /proc/sys/user
    fi
}
trap _flatpak_bake_cleanup EXIT

_start_oci_authenticator() {
    [[ -n "$_oci_authenticator_pid" ]] && return 0
    # D-Bus activation crosses the daemon's SELinux domain on live hosts;
    # AT_SECURE then hides the private bus address. A sibling keeps our domain.
    [[ -x /usr/libexec/flatpak-oci-authenticator ]] && command -v gdbus >/dev/null 2>&1 || {
        mios_err "OCI Flatpaks require flatpak-oci-authenticator and gdbus"
        return 1
    }
    /usr/libexec/flatpak-oci-authenticator --no-idle-exit &
    _oci_authenticator_pid=$!
    if ! gdbus wait --session --timeout 15 org.flatpak.Authenticator.Oci ||
        ! kill -0 "$_oci_authenticator_pid" 2>/dev/null; then
        kill "$_oci_authenticator_pid" 2>/dev/null || true
        wait "$_oci_authenticator_pid" 2>/dev/null || true
        _oci_authenticator_pid=""
        mios_err "OCI authenticator did not register on the private session bus"
        return 1
    fi
}

# Bubblewrap disables further user namespaces inside apply_extra's sandbox.
# OCI builders mount /proc/sys read-only, which prevents that sandbox-local
# setting. Give this build process a writable bind mount of only the user
# namespace controls; bubblewrap applies the setting in its child namespace.
# Restore the original mount when this script finishes.
_proc_user_opts="$(findmnt -T /proc/sys/user -n -o VFS-OPTIONS)"
if printf '%s\n' "$_proc_user_opts" | grep -Eq '(^|,)ro(,|$)'; then
    mount --bind /proc/sys/user /proc/sys/user
    _user_sysctl_bound=1
    mount -o remount,bind,rw /proc/sys/user
fi

# Runtime preseed and app installs share the same remote setup. In particular
# a fresh image may not yet have the Fedora OCI remote at preseed time.
_ensure_remote() {
    local remote="$1" ref="$2" _known_remotes
    _known_remotes="$(flatpak remote-list --system --show-disabled --columns=name)" || return 1
    # Not through a pipe: grep -q ends at its match, and pipefail would then call the remote unknown.
    if ! grep -Fxq -- "$remote" <<< "$_known_remotes"; then
        case "$remote" in
            flathub)
                flatpak remote-add --system --if-not-exists flathub \
                    https://dl.flathub.org/repo/flathub.flatpakrepo || return 1 ;;
            flathub-beta)
                flatpak remote-add --system --if-not-exists flathub-beta \
                    https://flathub.org/beta-repo/flathub-beta.flatpakrepo || return 1 ;;
            gnome-nightly)
                flatpak remote-add --system --if-not-exists gnome-nightly \
                    https://nightly.gnome.org/gnome-nightly.flatpakrepo || return 1 ;;
            fedora)
                flatpak remote-add --system --if-not-exists fedora \
                    oci+https://registry.fedoraproject.org || return 1 ;;
            *)
                mios_err "Unknown remote '$remote' for $ref"
                return 1 ;;
        esac
    fi
    # A remote the SSOT names is used even where the host shipped it disabled (WSL's fedora).
    flatpak remote-modify --system --enable -- "$remote"
}

# A bare preseed ID is ambiguous on a rolling remote with several runtime
# branches. Resolve the runtime the selected app actually declares, not the
# host's Fedora version: the remote can publish apps on a different branch.
_preseed_actual_refs() {
    local requested_remote="$1" requested_id="$2" raw ref remote app actual
    local -a refs
    IFS=',' read -ra refs <<< "$FLATPAK_LIST"
    for raw in "${refs[@]}"; do
        ref="$(echo "$raw" | xargs)"
        [[ -z "$ref" || "$ref" == \#* ]] && continue
        remote=flathub; app="$ref"
        if [[ "$ref" == *:* ]]; then remote="${ref%%:*}"; app="${ref#*:}"; fi
        [[ "$remote" == "$requested_remote" ]] || continue
        # Vendored bundles are installed directly; don't query an unrelated
        # online app's runtime when its selected install is an offline payload.
        [[ ! -f "${MIOS_SHARE_DIR}/vendored/${app}.flatpak" ]] || continue
        if ! actual="$(flatpak remote-info --system --show-runtime "$remote" "$app")"; then
            mios_warn "[runtime] $remote:$app runtime metadata unavailable; application install will decide" >&2
            continue
        fi
        actual="${actual#runtime/}"
        if [[ "$actual" == "$requested_id/"* && "$actual" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
            printf 'runtime/%s\n' "$actual"
        fi
    done | sort -u
}

mios_log "Selected refs: ${FLATPAK_LIST}"
mios_log "System-wide install"

INSTALLED=0
FAILED=0
# [desktop].runtime_preseed: each runtime prerequisite is installed once, ahead of the applications.
PRESEED="${MIOS_DESKTOP_RUNTIME_PRESEED-}"
if [[ -z "${MIOS_DESKTOP_RUNTIME_PRESEED+x}" && -r /tmp/build/mios.toml ]]; then
    PRESEED="$(awk '/^\[desktop\]/{d=1;next} d&&/^\[/{exit} d&&/^runtime_preseed *= *\[/{p=1;next} p&&/^\]/{exit} p{print}' \
        /tmp/build/mios.toml | grep -oE '"[^"]+"' | tr -d '"' | tr '\n' ',' | sed 's/,*$//')"
fi
if [[ -n "$PRESEED" ]]; then
    declare -A _preseeded=()
    IFS=',' read -ra _RT <<< "$PRESEED"
    for _r in "${_RT[@]}"; do
        _r="$(echo "$_r" | xargs)"; [[ "$_r" == *:* ]] || continue
        _rt_remote="${_r%%:*}"; _rt_ref="${_r#*:}"
        if ! _ensure_remote "$_rt_remote" "$_r"; then
            mios_warn "[runtime] $_r remote setup failed; application install will decide"
            continue
        fi
        if ! _rt_remotes="$(flatpak remote-list --system --show-disabled --columns=name,url)"; then
            mios_warn "[runtime] $_r remote lookup failed; application install will decide"
            continue
        fi
        _rt_url="$(awk -v r="$_rt_remote" '$1==r{print $2}' <<< "$_rt_remotes")"
        if [[ "$_rt_url" == oci+* ]] && ! _start_oci_authenticator; then
            mios_warn "[runtime] $_r OCI setup failed; application install will decide"
            continue
        fi
        if [[ "$_rt_ref" == */* ]]; then
            _actual_refs="$_rt_ref"
        else
            _actual_refs="$(_preseed_actual_refs "$_rt_remote" "$_rt_ref")"
        fi
        if [[ -z "$_actual_refs" ]]; then
            mios_log "[runtime] No selected online application declares $_r; skipping optional preseed"
            continue
        fi
        while IFS= read -r _actual_ref; do
            [[ -n "$_actual_ref" ]] || continue
            _runtime_key="$_rt_remote:$_actual_ref"
            [[ -z ${_preseeded[$_runtime_key]+x} ]] || continue
            _preseeded[$_runtime_key]=1
            mios_log "[runtime] Installing $_actual_ref once from $_rt_remote"
            flatpak install --system --noninteractive --assumeyes --or-update "$_rt_remote" "$_actual_ref" ||
                mios_warn "[runtime] $_rt_remote:$_actual_ref install returned non-zero"
        done <<< "$_actual_refs"
    done
fi
IFS=',' read -ra REFS <<< "$FLATPAK_LIST"
for raw in "${REFS[@]}"; do
    ref="$(echo "$raw" | xargs)"
    [[ -z "$ref" ]] && continue

    case "$ref" in
        \#*) continue ;;
    esac

    case "$ref" in
        *:*)
            remote="${ref%%:*}"
            app="${ref#*:}"
            ;;
        *)
            remote="flathub"
            app="$ref"
            ;;
    esac

    _ensure_remote "$remote" "$ref"

    local_flatpak=""
    if [ -f "${MIOS_SHARE_DIR}/vendored/${app}.flatpak" ]; then
        local_flatpak="${MIOS_SHARE_DIR}/vendored/${app}.flatpak"
    fi

    if [[ -z "$local_flatpak" ]]; then
        _remotes_tbl="$(flatpak remote-list --system --show-disabled --columns=name,url)"
        remote_url="$(awk -v remote="$remote" '$1 == remote { print $2 }' <<< "$_remotes_tbl")"
        if [[ "$remote_url" == oci+* ]]; then
            _start_oci_authenticator
        fi
    fi

    mios_log "[application] Installing ${app}"
    if [ -n "$local_flatpak" ]; then
        mios_log "Offline vendored flatpak file: ${local_flatpak}"
        install_cmd=(flatpak install --system --noninteractive --assumeyes --or-update "$local_flatpak")
    else
        install_cmd=(flatpak install --system --noninteractive --assumeyes --or-update "$remote" "$app")
    fi

    set +e
    install_out=$("${install_cmd[@]}" 2>&1)
    install_status=$?
    set -e

    if [[ -n "$install_out" ]]; then
        # apply_extra's preceding stderr contains the cause; keep it intact.
        printf '%s\n' "$install_out"
    fi

    if [[ $install_status -eq 0 ]]; then
        INSTALLED=$((INSTALLED + 1))
    else
        FAILED=$((FAILED + 1))
        mios_warn "${remote}:${app} install returned non-zero"
    fi
done

if (( FAILED > 0 )); then
    mios_err "${INSTALLED} refs installed, ${FAILED} failed"
else
    mios_ok "${INSTALLED} refs installed, 0 failed"
fi

install -d -m 0755 "${MIOS_USR_DIR}/state"
{
    echo '# AI-hint: Result of the Flatpak bake: date, installed, failed and the list; written by automation/61-flatpak-bake.sh.'
    printf 'MIOS_FLATPAK_BAKE_DATE=%s\n' "$(date -u +%FT%TZ)"
    printf 'MIOS_FLATPAK_BAKE_INSTALLED=%d\n' "$INSTALLED"
    printf 'MIOS_FLATPAK_BAKE_FAILED=%d\n'    "$FAILED"
    printf 'MIOS_FLATPAK_BAKE_LIST=%q\n'      "$FLATPAK_LIST"
} > "${MIOS_USR_DIR}/state/flatpak-bake.env"
chmod 0644 "${MIOS_USR_DIR}/state/flatpak-bake.env"

(( FAILED == 0 ))
