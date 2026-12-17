#!/usr/bin/env bash
# Codespaces source overlay: use the checked-out MiOS tree, not a MiOS image.
set -euo pipefail
[[ -f /.dockerenv && ( -n "${CODESPACES:-}" || "${MIOS_CLOUD_SHELL_DEV:-}" == 1 ) ]] || {
    echo 'This startup hook only runs inside a GitHub Codespace or the MiOS Cloud Shell devcontainer.' >&2
    exit 1
}
if [[ $EUID == 0 ]]; then
    cd /workspaces/MiOS
    bash .devcontainer/codespaces/workspace-tools.sh
    exec runuser -u user -- env HOME=/home/user PATH="/usr/local/bin:$PATH" bash .devcontainer/codespaces/startup.sh
fi
root=$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
[[ $(id -u) == 1000 && $(id -un) == user ]]
test -x /usr/bin/python3.13
/usr/bin/python3.13 -c 'import sys; assert sys.version_info[:2] == (3, 13)'
grep -qx 'ID=fedora' /etc/os-release
[[ "$root" == /workspaces/MiOS && -f "$root/mios.code-workspace" ]]
bash -n "$root/.devcontainer/install-root-overlay.sh"
sudo -n bash "$root/.devcontainer/install-root-overlay.sh"
# The shared base ships regular files. cp -as leaves those in place, so
# make the mounted checkout authoritative for the source overlay on rebuilds.
if [[ -x /usr/libexec/mios/tmux-mcp ]]; then
    for src in "$root"/usr/share/mios/mios.toml "$root"/usr/lib/mios/mios_toml.py \
        "$root"/usr/libexec/mios/{mios-mcp-server,mios-terminal,mios-mon.py} "$root"/etc/tmux.conf "$root"/usr/share/mios/tmux/*; do
        [[ -f "$src" ]] || continue
        sudo -n ln -sfnT -- "$src" "${src#"$root"}"
    done
fi
sudo -n visudo -c >/dev/null
test -r /usr/share/mios/mios.toml
test -r "$HOME/.config/mios/mios.toml"
test -x /usr/libexec/mios/mios-toml-get
test "$(opencode --version)" = 1.19.6

# Build native userspace from the same checkout as the root overlay.
# Keep compilation unprivileged and share its cached output between starts.
export CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/mios/codespaces-native"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cargo build --locked --manifest-path "$root/tools/native/Cargo.toml" \
    -p mios-resolver -p mios-ai-config -p mios-gen -p mios-bake-plan -p mios-unit-gen -p mios-toml-get -p mios-agent-relay
cargo build --locked --manifest-path "$root/src/mios-rs/Cargo.toml" -p miosd
for program in mios-resolver mios-ai-config mios-gen mios-bake-plan mios-toml-get miosd; do
    sudo -n install -m 0755 "$CARGO_TARGET_DIR/debug/$program" "/usr/bin/$program"
done
sudo -n ln -sfn /usr/bin/mios-gen /usr/libexec/mios/mios-gen
for program in mios-agent-relay mios-unit-gen; do
    sudo -n install -m 0755 "$CARGO_TARGET_DIR/debug/$program" "/usr/libexec/mios/$program"
done
mcp_python=$(/usr/bin/mios-toml-get mcp python)
wheelhouse=$(/usr/bin/mios-toml-get mcp wheelhouse)
[[ "$mcp_python" == /usr/lib/mios/mcp/.venv/bin/python3 && "$wheelhouse" == usr/share/mios/* ]]
if [[ ! -x "$mcp_python" ]]; then
    sudo -n python3.13 -m venv "${mcp_python%/bin/python3}"
fi
# The wheelhouse is tracked only as its bundles (<wheelhouse>-N.tar): unpack them outside the checkout.
wheel_dir=$(mktemp -d)
trap 'rm -rf "$wheel_dir"' EXIT
for bundle in "$root/$wheelhouse"-*.tar; do
    tar -xf "$bundle" -C "$wheel_dir"
done
sudo -n "$mcp_python" -m pip install --quiet --disable-pip-version-check \
    --no-index --find-links "$wheel_dir/${wheelhouse##*/}" mcp uvicorn openai
"$mcp_python" -c 'import mcp, uvicorn, openai'


# The MiOS prompt renderer and TmuxOS config come from the same SSOT.
if ! command -v oh-my-posh >/dev/null; then
    # The installer appends a runtime SBOM row. Never follow the source
    # overlay's symlink and dirty the Git workspace while installing it.
    sbom=/usr/share/mios/artifacts/sbom/binaries.tsv
    if [[ -L "$sbom" ]]; then
        staged=$(sudo -n mktemp "$sbom.codespaces.XXXXXX")
        sudo -n install -m 0644 -- "$sbom" "$staged"
        sudo -n mv -fT -- "$staged" "$sbom"
    fi
    sudo -n bash "$root/automation/62-oh-my-posh.sh"
fi
command -v oh-my-posh >/dev/null
sudo -n env MIOS_DEVCONTAINER=1 bash "$root/usr/libexec/mios/mios-dev-agents"
bash "$root/.devcontainer/codespaces/native-terminal.sh"
for extension in mios-theme-mobile mios-workspace; do
    dir="$HOME/.local/share/code-server/extensions/$extension"
    mkdir -p "$dir"
    cp -R "$root/usr/share/mios/extensions/$extension/." "$dir/"
done
tmux -V
/usr/bin/miosd terminal-runtime-check --root /
test -x /usr/libexec/mios/mios-terminal

# Codespaces mounts one GitHub checkout. Restore the sibling folders used by
# the existing multi-root workspace without duplicating or updating any checkout.
for repository in mios-bootstrap mios-micro -dev-loop; do
    destination="$(dirname "$root")/$repository"
    if [[ ! -e "$destination" && ! -L "$destination" ]]; then
        if ! GIT_TERMINAL_PROMPT=0 git clone -- "https://github.com/mios-developer/$repository.git" "$destination"; then
            printf 'MiOS workspace: GitHub did not allow checkout of %s.\n' "$repository" >&2
        fi
    fi
done
echo 'MiOS Codespaces: Fedora, source root overlay, TmuxOS runtime, workspace and OpenCode ready.'
