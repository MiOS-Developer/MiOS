#!/usr/bin/env bash
# Codespaces source overlay: use the checked-out MiOS tree, not a MiOS image.
set -euo pipefail
root=$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
[[ -n "${CODESPACES:-}" && -f /.dockerenv ]] || {
    echo 'This startup hook only runs inside a GitHub Codespace.' >&2
    exit 1
}
[[ $(id -u) == 1000 && $(id -un) == user ]]
grep -qx 'ID=fedora' /etc/os-release
[[ "$root" == /workspaces/MiOS && -f "$root/mios.code-workspace" ]]
bash -n "$root/.devcontainer/install-root-overlay.sh"
sudo -n bash "$root/.devcontainer/install-root-overlay.sh"
sudo -n visudo -c >/dev/null
test -r /usr/share/mios/mios.toml
test -r "$HOME/.config/mios/mios.toml"
test -x /usr/libexec/mios/mios-toml-get
test "$(opencode --version)" = 1.19.6
echo 'MiOS Codespaces: Fedora, source root overlay, workspace and OpenCode ready.'
