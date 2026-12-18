#!/bin/bash
# AI-hint: Bridges the Windows AppsUseLightTheme registry value to GNOME's
# AI-related: /usr/libexec/mios/wsl-theme-bridge.sh, mios-wsl-theme-bridge, mios-wsl-theme-bridge.service
# AI-functions: query_apps_use_light_theme, apply
set -euo pipefail

WSLG_DIR="${MIOS_THEME_WSLG_DIR:-/mnt/wslg}"
last_scheme=""

[ -d "$WSLG_DIR" ] || exit 0

# [theme.wsl_bridge] in mios.toml (vendor < host < user layers); an env var wins, the literals are the vendor values.
_ssot_wsl_bridge() {
    command -v python3 >/dev/null 2>&1 || return 0
    python3 -I - "${MIOS_VENDOR_TOML:-/usr/share/mios/mios.toml}" "${MIOS_HOST_TOML:-/etc/mios/mios.toml}" \
        "${MIOS_USER_TOML:-${XDG_CONFIG_HOME:-${HOME:-/root}/.config}/mios/mios.toml}" <<'PY' 2>/dev/null || true
import re, sys, tomllib
cfg = {}
for path in sys.argv[1:]:
    try:
        with open(path, "rb") as fh:
            cfg.update(tomllib.load(fh).get("theme", {}).get("wsl_bridge", {}))
    except Exception:
        pass
for key, val in cfg.items():
    if re.fullmatch(r"[a-z_]+", key) and isinstance(val, (str, int)) and not isinstance(val, bool):
        print("%s=%s" % (key, str(val).replace("\n", " ")))
PY
}
_wb_poll_interval_s=""; _wb_dark_color_scheme=""; _wb_dark_gtk_theme=""
_wb_light_color_scheme=""; _wb_light_gtk_theme=""; _wb_reproject_cmd=""; _wb_reproject_set=0
while IFS='=' read -r _k _v; do
    case "$_k" in
        poll_interval_s|dark_color_scheme|dark_gtk_theme|light_color_scheme|light_gtk_theme|reproject_cmd)
            printf -v "_wb_$_k" '%s' "$_v"
            [ "$_k" = reproject_cmd ] && _wb_reproject_set=1 ;;
    esac
done < <(_ssot_wsl_bridge)
INTERVAL="${MIOS_THEME_POLL_INTERVAL:-${_wb_poll_interval_s:-15}}"
case "$INTERVAL" in ''|*[!0-9]*) INTERVAL=15 ;; esac
DARK_SCHEME="${MIOS_THEME_WSL_BRIDGE_DARK_COLOR_SCHEME:-${_wb_dark_color_scheme:-prefer-dark}}"
DARK_GTK="${MIOS_THEME_WSL_BRIDGE_DARK_GTK_THEME:-${_wb_dark_gtk_theme:-adw-gtk3-dark}}"
LIGHT_SCHEME="${MIOS_THEME_WSL_BRIDGE_LIGHT_COLOR_SCHEME:-${_wb_light_color_scheme:-default}}"
LIGHT_GTK="${MIOS_THEME_WSL_BRIDGE_LIGHT_GTK_THEME:-${_wb_light_gtk_theme:-adw-gtk3}}"
if [ -n "${MIOS_THEME_WSL_BRIDGE_REPROJECT_CMD+x}" ]; then
    REPROJECT_CMD="$MIOS_THEME_WSL_BRIDGE_REPROJECT_CMD"
elif [ "$_wb_reproject_set" = 1 ]; then
    REPROJECT_CMD="$_wb_reproject_cmd"
else
    REPROJECT_CMD="/usr/libexec/mios/mios-sync-theme --apply-home"
fi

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
    if [ "$scheme" = "$DARK_SCHEME" ]; then
        gtk_theme="$DARK_GTK"
    else
        gtk_theme="$LIGHT_GTK"
    fi
    gsettings set org.gnome.desktop.interface color-scheme "$scheme" 2>/dev/null || true
    gsettings set org.gnome.desktop.interface gtk-theme "$gtk_theme" 2>/dev/null || true
    # a flip re-projects every SSOT theme surface, not just gsettings (degrade-open)
    if [ -n "$REPROJECT_CMD" ]; then
        # shellcheck disable=SC2086
        $REPROJECT_CMD >/dev/null 2>&1 || true
    fi
}

while :; do
    case "$(query_apps_use_light_theme)" in
        0x0) scheme="$DARK_SCHEME" ;;
        0x1) scheme="$LIGHT_SCHEME" ;;
        *)   scheme="" ;;
    esac
    if [ -n "$scheme" ] && [ "$scheme" != "$last_scheme" ]; then
        apply "$scheme"
        last_scheme="$scheme"
    fi
    [ "${MIOS_THEME_ONCE:-0}" = "1" ] && break
    sleep "$INTERVAL"
done
