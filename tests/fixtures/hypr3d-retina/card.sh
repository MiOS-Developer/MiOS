#!/bin/bash
# AI-hint: Test card for the MiOS terminal: red and blue 4x2-cell markers around the centre, three text rows under the red one, a 2x1 marker in each corner; redrawn on resize.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs
printf '\e[?25l'
at() { printf '\e[%d;%dH' "$1" "$2"; }
blk() { local i; for ((i = 0; i < $4; i++)); do at $(($1 + i)) "$2"; printf '\e[48;2;%d;%d;%dm%*s\e[0m' "$5" "$6" "$7" "$3" ''; done; }
draw() {
  read -r R C < <(stty size)
  cr=$((R / 2)); cc=$((C / 2))
  printf '\e[0m\e[2J'
  blk $((cr - 4)) $((cc - 14)) 4 2 255 0 0
  blk $((cr + 3)) $((cc + 10)) 4 2 0 0 255
  at $((cr - 1)) $((cc - 14)); printf 'MiOS Hypr3D 0123 xhg'
  at "$cr" $((cc - 14)); printf 'xxxx vvvv wwww zzzz'
  at $((cr + 1)) $((cc - 14)); printf 'The quick brown fox'
  blk 1 1 2 1 255 255 0
  blk 1 $((C - 1)) 2 1 0 255 255
  blk "$R" 1 2 1 255 0 255
  blk "$R" $((C - 1)) 2 1 0 255 0
}
trap draw WINCH
draw
while :; do sleep 1 & wait $!; done
