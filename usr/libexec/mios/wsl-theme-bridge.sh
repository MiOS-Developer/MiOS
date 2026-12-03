#!/bin/bash
# AI-hint: Bridges the Windows AppsUseLightTheme registry value to GNOME's
# AI-related: /usr/libexec/mios/wsl-theme-bridge.sh, mios-wsl-theme-bridge, mios-wsl-theme-bridge.service
# AI-functions: query_apps_use_light_theme, apply
set -euo pipefail

INTERVAL="${MIOS_THEME_POLL_INTERVAL:-15}"
WSLG_DIR="${MIOS_THEME_WSLG_DIR:-/mnt/wslg}"
last_scheme=""

[ -d "$WSLG_DIR" ] || exit 0

_find_win_exe() {
    local name="$1" override_var="$2" candidate mnt fstype rest
    local override_val="${!override_var:-}"
    if [ -n "$override_val" ] && [ -x "$override_val" ]; then
        printf '%s\n' "$override_val"
        return 0
    fi
    if command -v "$name" >/dev/null 2>&1; then
        command -v "$name"
        return 0
    fi
    if [ -n "${MIOS_WSL_SYSTEM32_DIR:-}" ]; then
        if [ -x "${MIOS_WSL_SYSTEM32_DIR}/${name}" ]; then
            printf '%s\n' "${MIOS_WSL_SYSTEM32_DIR}/${name}"
            return 0
        fi
        return 1
    fi
    if [ -r /proc/mounts ]; then
        while read -r _ mnt fstype rest; do
            case "$fstype" in
                drvfs|9p)
                    for candidate in "${mnt}/Windows/System32/${name}" "${mnt}/WINDOWS/System32/${name}"; do
                        if [ -x "$candidate" ]; then
                            printf '%s\n' "$candidate"
                            return 0
                        fi
                    done
                    ;;
            esac
        done < /proc/mounts
    fi
    for candidate in /mnt/[a-z]/Windows/System32/"$name" /mnt/[a-z]/WINDOWS/System32/"$name"; do
        if [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

REG_EXE="$(_find_win_exe reg.exe MIOS_WSL_REG_EXE || true)"
CMD_EXE="$(_find_win_exe cmd.exe MIOS_WSL_CMD_EXE || true)"

if [ -n "$REG_EXE" ]; then
    query_apps_use_light_theme() {
        { "$REG_EXE" query \
            'HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize' \
            /v AppsUseLightTheme 2>/dev/null || true; } \
        | tr -d '\r' \
        | awk '/AppsUseLightTheme/ {print $NF}' || true
    }
elif [ -n "$CMD_EXE" ]; then
    query_apps_use_light_theme() {
        { "$CMD_EXE" /c reg query \
            'HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize' \
            /v AppsUseLightTheme 2>/dev/null || true; } \
        | tr -d '\r' \
        | awk '/AppsUseLightTheme/ {print $NF}' || true
    }
else
    exit 0
fi

command -v gsettings >/dev/null 2>&1 || exit 0

apply() {
    local scheme="$1" gtk_theme
    case "$scheme" in
        prefer-dark) gtk_theme="adw-gtk3-dark" ;;
        default)     gtk_theme="adw-gtk3" ;;
    esac
    gsettings set org.gnome.desktop.interface color-scheme "$scheme" 2>/dev/null || true
    gsettings set org.gnome.desktop.interface gtk-theme "$gtk_theme" 2>/dev/null || true
}

while :; do
    case "$(query_apps_use_light_theme)" in
        0x0) scheme="prefer-dark" ;;
        0x1) scheme="default" ;;
        *)   scheme="" ;;
    esac
    if [ -n "$scheme" ] && [ "$scheme" != "$last_scheme" ]; then
        apply "$scheme"
        last_scheme="$scheme"
    fi
    [ "${MIOS_THEME_ONCE:-0}" = "1" ] && break
    sleep "$INTERVAL"
done
