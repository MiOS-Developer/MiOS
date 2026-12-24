#!/usr/bin/env bash
# AI-hint: Post-create provisioning for the MiOS devcontainer: syncs every [workspace] repo side by side (miosd workspace sync), mounts the repo overlay and the root merge, then renders the agent shims (--render-shims for only that) and the editor projection.
set -euo pipefail

# [workspace] in the SSOT names the root and every MiOS repo; the devcontainer
# opens that root, so a codespace shows all of them, not only the one it cloned.
repo_root="$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/.."
# .claude/commands/ (untracked) is rendered from .agents/workflows/*.md, the one tracked source.
render_harness_shims() {
    local workflow
    for workflow in "${repo_root}"/.agents/workflows/*.md; do
        install -D -m 0644 "$workflow" "${repo_root}/.claude/commands/$(basename "$workflow")"
        install -D -m 0644 "$workflow" "${repo_root}/.opencode/commands/$(basename "$workflow")"
    done
}
[ "${1:-}" != "--render-shims" ] || { render_harness_shims; exit 0; }
TOML_GET="${repo_root}/usr/libexec/mios/mios-toml-get"
WORKSPACE_DIR="$(MIOS_TOML_ROOT="${repo_root}" python3 "${TOML_GET}" workspace root)"
[ -n "$WORKSPACE_DIR" ] || { echo "[devcontainer:setup] ERROR: [workspace].root is empty" >&2; exit 1; }
mkdir -p "$WORKSPACE_DIR"

echo "=== [1/6] Syncing the MiOS workspace ([workspace].repos) ==="
# An existing ~/.dev-loop checkout (where the toolkit's own installer looks) is
# linked in instead of cloned a second time.
if [ ! -e "${WORKSPACE_DIR}/-dev-loop" ] && [ -d "$HOME/.dev-loop/.git" ]; then
    echo "  [LINK] Existing checkout at $HOME/.dev-loop"
    ln -sfn "$HOME/.dev-loop" "${WORKSPACE_DIR}/-dev-loop"
fi
# A failed clone leaves a usable codespace; the folder shows as missing until the next sync.
if miosd workspace --help >/dev/null 2>&1; then
    # This checkout's miosd (boot-mios-systems.sh create builds it first) resolves each
    # url from its ${MIOS_URLS_*} reference, clones the missing repos, fast-forwards clean
    # default-branch checkouts, writes their git identity and signing from [identity] and
    # [workspace.git], and writes the multi-root [workspace].code_workspace.
    miosd workspace --root "${repo_root}" sync || echo "  [WARN] workspace sync reported problems (see above)"
else
    # An older miosd (a lifecycle that did not build this checkout's): clone only.
    while IFS=$'\t' read -r repo ref; do
        target="${WORKSPACE_DIR}/${repo}"
        if [ -e "$target/.git" ]; then
            echo "  [EXISTS] $target"
            continue
        fi
        key="${ref#\$\{MIOS_URLS_}"; key="${key%\}}"
        url="$(MIOS_TOML_ROOT="${repo_root}" python3 "${TOML_GET}" urls "$(printf '%s' "$key" | tr '[:upper:]' '[:lower:]')")"
        echo "  [CLONE] $repo -> $target"
        git clone -- "$url" "$target" || echo "  [WARN] Failed to clone $repo"
    done < <(MIOS_TOML_ROOT="${repo_root}" python3 "${TOML_GET}" workspace repos \
                | python3 -c 'import json, sys; print("\n".join(r["name"] + "\t" + r["url"] for r in json.load(sys.stdin)))')
fi

# ~/.dev-loop is where the toolkit's own installer looks. No second link under
# the workspace root: it would show as a duplicate folder in the opened workspace.
if [ -d "${WORKSPACE_DIR}/-dev-loop" ] || [ -L "${WORKSPACE_DIR}/-dev-loop" ]; then
    if [ ! -d "$HOME/.dev-loop" ] || [ -L "$HOME/.dev-loop" ]; then
        ln -sfn "${WORKSPACE_DIR}/-dev-loop" "$HOME/.dev-loop"
    fi
fi

# Enable nested git repository access and recursive submodule hydration
git config --global --add safe.directory "*"
for repo_dir in "${WORKSPACE_DIR}"/*; do
    if [ -d "$repo_dir/.git" ] || [ -f "$repo_dir/.git" ]; then
        (cd "$repo_dir" && git submodule update --init --recursive 2>/dev/null || true)
    fi
done

echo "=== [2/6] Initializing Root Overlay (MiOS System Repo) ==="
# usr/ and etc/ go over /usr and /etc as the repo overlay ([workspace.overlay]); the
# merge below links the other top-level trees, and usr/ and etc/ as well when the
# container cannot mount (no CAP_SYS_ADMIN).
bash "${WORKSPACE_DIR}/MiOS/.devcontainer/boot-mios-systems.sh" overlay || echo "  [WARN] The repo overlay is not mounted; the root merge covers usr/ and etc/"
# The devcontainer helpers stay in the checkout (the image carries only MiOS);
# mios-agent-pipe-dev is also on the user's PATH as a command.
sudo bash "${WORKSPACE_DIR}/MiOS/.devcontainer/install-root-overlay.sh" || echo "  [WARN] Overlay init completed with warnings"
install -d -m 0755 "$HOME/.local/bin"
printf '#!/bin/sh\nexec bash %s/MiOS/.devcontainer/mios-agent-pipe-dev "$@"\n' "$WORKSPACE_DIR" > "$HOME/.local/bin/mios-agent-pipe-dev"
chmod 0755 "$HOME/.local/bin/mios-agent-pipe-dev"

echo "=== [3/6] Configuring Antigravity Keyring & Shims ==="
# The image bakes agy, so this must NOT be gated on agy being absent: the
# keyring, headless grants and dev-loop skill install are setup-antigravity's
# job too, and that gate skipped all of them on every baked image. Idempotent.
DEVLOOP_ENV="${WORKSPACE_DIR}/-dev-loop/skills/dev-loop/scripts/env"
if [ -r "${DEVLOOP_ENV}/setup-antigravity.sh" ]; then
    bash "${DEVLOOP_ENV}/setup-antigravity.sh" --quiet || echo "  [WARN] Dev-loop setup-antigravity encountered warnings"
fi
if ! command -v agy >/dev/null 2>&1; then
    echo "  [INSTALL] AGY CLI"
    agy_tmp="$(mktemp -d)"
    if bash "${WORKSPACE_DIR}/MiOS/.devcontainer/fetch-installer.sh" \
         https://antigravity.google/cli/install.sh "${agy_tmp}/install.sh" \
       && bash "${agy_tmp}/install.sh"; then
        :
    else
        echo "  [WARN] AGY install failed; install manually when network is available"
    fi
    rm -rf "${agy_tmp}"
fi

echo "=== [4/6] Installing Multi-Harness Shims & Skills ==="
render_harness_shims
if [ -x "${WORKSPACE_DIR}/-dev-loop/skills/dev-loop/scripts/install.sh" ]; then
    sh "${WORKSPACE_DIR}/-dev-loop/skills/dev-loop/scripts/install.sh" --all --user >/dev/null 2>&1 || true
fi

echo "=== [5/6] Checking Toolchain Readiness ==="
echo "  Rust:    $(rustc --version 2>/dev/null || echo 'missing')"
echo "  Cargo:   $(cargo --version 2>/dev/null || echo 'missing')"
echo "  Python:  $(python3 --version 2>/dev/null || echo 'missing') (compat: $(python3.11 --version 2>/dev/null || echo 'missing'))"
echo "  Podman:  $(podman --version 2>/dev/null || echo 'missing')"
echo "  Docker:  $(docker --version 2>/dev/null || echo 'missing (podman-docker shim)')"
echo "  Claude:  $(claude --version 2>/dev/null || echo 'missing')"
echo "  Agy:     $(agy --version 2>/dev/null || echo 'missing')"
echo "  Gemini:  $(gemini -v 2>/dev/null || gemini --version 2>/dev/null || echo 'missing')"
echo "  Posh:    $(oh-my-posh --version 2>/dev/null || echo 'missing')"
echo "  Fastf:   $(fastfetch --version 2>/dev/null | head -n1 || echo 'missing')"
echo "  Btop:    $(btop --version 2>/dev/null || echo 'missing')"

if ! command -v oh-my-posh >/dev/null 2>&1 && [ -x "${WORKSPACE_DIR}/MiOS/automation/62-oh-my-posh.sh" ]; then
    sudo bash "${WORKSPACE_DIR}/MiOS/automation/62-oh-my-posh.sh" || true
fi
for pkg in btop fastfetch; do
    command -v "$pkg" >/dev/null 2>&1 || sudo dnf install -y "$pkg" 2>/dev/null || sudo apt-get install -y "$pkg" 2>/dev/null || true
done

echo "=== [6/6] Ensuring Frameless Edge-to-Edge VSCode Environment & Dotfiles ==="
# The checkout's own build when it has one, else the image's.
vscode_css() {
    local launcher="${WORKSPACE_DIR}/MiOS/tools/lib/miosd.sh" rc=0
    if [ -f "$launcher" ]; then
        bash "$launcher" mios-vscode-custom-css "$@" || rc=$?
        # 127: no miosd here knows the tool.
        [ "$rc" -eq 127 ] || return "$rc"
    fi
    /usr/libexec/mios/mios-vscode-custom-css "$@"
}
CS_CSS="${WORKSPACE_DIR}/MiOS/usr/share/mios/themes/code-server-terminal.css"
[ -f "$CS_CSS" ] || CS_CSS="/usr/share/mios/themes/code-server-terminal.css"
TOML_GET="${WORKSPACE_DIR}/MiOS/usr/libexec/mios/mios-toml-get"
[ -f "$TOML_GET" ] || TOML_GET="/usr/libexec/mios/mios-toml-get"
CS_SCROLLBAR_PX="$(python3 "$TOML_GET" --vendor theme.edge code_server_scrollbar_px)"
CS_PERIMETER_PX="$(python3 "$TOML_GET" --vendor theme.edge code_server_perimeter_px)"
# Fatal: a baked code-server that differs from the checked-out stylesheet or [theme.edge] is a stale image.
vscode_css verify --target /usr/lib/code-server/lib/vscode/out/vs/code/browser/workbench/workbench.html --css "$CS_CSS" --scrollbar-px "$CS_SCROLLBAR_PX" --perimeter-px "$CS_PERIMETER_PX"
css_rc=0
vscode_css install --all || css_rc=$?
if [ "$css_rc" -ne 0 ]; then
    echo "[devcontainer:setup] custom-css extension install failed (exit ${css_rc})"
fi

# Ensure SSOT .dotfiles/vscode/settings.json is projected to all IDE targets
DOTFILES_DIR="${WORKSPACE_DIR}/MiOS/.dotfiles"
if [ -d "$DOTFILES_DIR/vscode" ]; then
    for target_dir in "${WORKSPACE_DIR}/MiOS/.vscode" "$HOME/.vscode-server/data/Machine" "$HOME/.vscode-server-insiders/data/Machine" "$HOME/.vscode-remote/data/Machine" "$HOME/.vscode-remote-insiders/data/Machine" "$HOME/.config/Code/User" "$HOME/.config/Code - Insiders/User" "$HOME/.local/share/code-server/User"; do
        mkdir -p "$target_dir" && cp -f "$DOTFILES_DIR/vscode/settings.json" "$target_dir/settings.json" 2>/dev/null || true
    done
fi

for rc in "$HOME/.bashrc" "$HOME/.zshrc"; do
    if [ -f "$rc" ] && ! grep -q "bashrc.d/mios" "$rc"; then
        printf '\n[ -r "${HOME}/.bashrc.d/mios" ] && . "${HOME}/.bashrc.d/mios"\n' >> "$rc"
    fi
done

if [ -f "${WORKSPACE_DIR}/MiOS/tools/lib/miosd.sh" ]; then
    bash "${WORKSPACE_DIR}/MiOS/tools/lib/miosd.sh" mios-dotfiles apply || true
elif [ -x "/usr/libexec/mios/mios-dotfiles" ]; then
    "/usr/libexec/mios/mios-dotfiles" apply || true
fi

echo "Multi-repo devcontainer setup complete."


