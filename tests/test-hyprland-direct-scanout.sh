#!/usr/bin/env bash
# AI-hint: Has the installed Hyprland check the configuration a MiOS session starts with; the static checks are in mios-tests (glass.rs).
# AI-related: usr/share/mios/hyprland/session.lua, src/mios-rs/mios-tests/src/hyprland_and_3d/glass.rs
set -euo pipefail

session="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/usr/share/mios/hyprland/session.lua"
command -v Hyprland >/dev/null 2>&1 || { echo "skip: no Hyprland here"; exit 0; }
# A check loads no plugins, so it does not know their settings.
errors="$(Hyprland --verify-config -c "$session" 2>&1 | sed '0,/Config parsing result/d' |
    grep -vE "^[[:space:]]*$|config ok|unknown config key 'plugin\." || true)"
[[ -z "$errors" ]] || { echo "Hyprland reported errors in $session: $errors" >&2; exit 1; }
echo "Hyprland accepts $session"
