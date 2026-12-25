#!/bin/sh
# AI-hint: Starts a test window: window.sh card|dark|terminal|browser NAME HOME WIDTH HEIGHT COLOUR COLOUR [fixed]. The applications get a new home and nothing of the desktop's environment.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs
set -eu
here=$(dirname "$(realpath "$0")")
program=$1 name=$2 home=$3
shift 3
app() {
  exec env -i HOME="$home" PATH=/usr/bin:/bin LANG=C.UTF-8 XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" \
    WAYLAND_DISPLAY="$WAYLAND_DISPLAY" DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus" \
    GSETTINGS_BACKEND=memory GIO_USE_VFS=local GTK_USE_PORTAL=0 NO_AT_BRIDGE=1 GTK_A11Y=none "$@"
}
case $program in
card)
  unset QT_QPA_PLATFORMTHEME QT_SCALE_FACTOR
  export QT_QPA_PLATFORM=wayland QT_NO_XDG_DESKTOP_PORTAL=1 QT_WAYLAND_DISABLE_WINDOWDECORATION=1
  export QT_SCALE_FACTOR_ROUNDING_POLICY=PassThrough GSETTINGS_BACKEND=memory GIO_USE_VFS=local
  export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
  exec /usr/lib64/qt6/bin/qml "$here/win.qml" -- "$name" "$@"
  ;;
dark)
  app alacritty --config-file /dev/null -o "colors.primary.background='#101010'" --class "$name" \
    -e sh -c "printf '\\033[?25l'; sleep 300"
  ;;
terminal)
  # the MiOS font and size, black on white and without decorations
  cat >"$home/alacritty.toml" <<'EOF'
[general]
import = ['/etc/skel/.config/alacritty/alacritty.toml']
live_config_reload = false
[window]
opacity = 1.0
decorations = 'None'
[colors.primary]
background = '#ffffff'
foreground = '#000000'
[cursor]
style = { shape = 'Block', blinking = 'Never' }
EOF
  app alacritty --config-file "$home/alacritty.toml" --class "$name" -e bash "$here/card.sh"
  ;;
browser)
  mkdir -p "$home/profile"
  cp "$here/user.js" "$home/profile/"
  # its own network namespace keeps it away from the desktop's services
  app MOZ_ENABLE_WAYLAND=1 MOZ_APP_REMOTINGNAME="$name" MOZ_CRASHREPORTER_DISABLE=1 MOZ_NO_REMOTE=1 \
    unshare -U --map-current-user -n /usr/lib/mios/portal/mios-portal --name "$name" --class "$name" \
    --profile "$home/profile" --no-remote --new-instance "file://$here/card.html"
  ;;
esac
