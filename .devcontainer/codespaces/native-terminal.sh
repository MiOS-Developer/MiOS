#!/usr/bin/env bash
# AI-hint: Builds and installs the MiOS tmux backend inside the Codespace or Cloud Shell devcontainer when it is missing or older than its patch.
set -euo pipefail
root=/workspaces/MiOS
[[ -f /.dockerenv && ( ${CODESPACES:-} == true || ${MIOS_CLOUD_SHELL_DEV:-} == 1 ) ]]
cd "$root"
backend=$(/usr/bin/mios-toml-get keybindings.tmux.desktop binary)
[[ "$backend" == /usr/libexec/mios/mios-tmux ]]
if [[ ! -x "$backend" || ! -s "$backend.build.json" || "$root/tools/patches/tmux-desktop.patch" -nt "$backend" ]]; then
    mapfile -t deps < <(/usr/bin/mios-toml-get --from usr/share/mios/mios.toml --lines packages.tmux-desktop-build.pkgs)
    (( ${#deps[@]} > 0 ))
    rpm -q "${deps[@]}" >/dev/null || sudo -n dnf5 -y install "${deps[@]}"
    dest=$(mktemp -d)
    trap 'rm -rf -- "$dest"' EXIT
    MIOS_SBOM_DIR="$dest" MIOS_VERSION_MANIFEST="$dest/versions.tsv" bash automation/lib/tmux-desktop.sh "$root" "$dest"
    sudo -n install -m 0755 "$dest$backend" "$backend"
    sudo -n install -m 0644 "$dest$backend.build.json" "$backend.build.json"
fi
"$backend" -V
"$backend" list-commands | grep '^float-pane ' >/dev/null
