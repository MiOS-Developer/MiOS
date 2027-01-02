#!/usr/bin/env bash
# AI-hint: Run the Codespaces profile alongside the Google Cloud Shell web editor.
set -euo pipefail
root=$(git -C "$(dirname -- "$0")" rev-parse --show-toplevel)
cli=$(command -v devcontainer || printf '%s' "$HOME/.local/bin/devcontainer")
[[ -x "$cli" ]] || { echo 'Install the Dev Containers CLI first.' >&2; exit 1; }
config="$root/.devcontainer/codespaces/devcontainer.json"
args=(--workspace-folder "$root" --config "$config")
case "${1:-shell}" in
    up)
        docker info >/dev/null
        "$cli" up "${args[@]}" --remote-env MIOS_CLOUD_SHELL_DEV=1 --remote-env CARGO_BUILD_JOBS=2
        ;;
    shell) exec "$cli" exec "${args[@]}" runuser -u user -- env HOME=/home/user bash -l ;;
    check)
        # Expand the probes inside the guest.
        # shellcheck disable=SC2016
        exec "$cli" exec "${args[@]}" runuser -u user -- env HOME=/home/user bash -ec '
            test "$(id -u)" = 1000
            test "$(git rev-parse HEAD)" = "$1"
            /usr/bin/miosd terminal-runtime-check --root /
            tmux -V
            /usr/lib/mios/mcp/.venv/bin/python3 -c "import mcp,uvicorn,openai"
        ' check "$(git -C "$root" rev-parse HEAD)"
        ;;
    *) echo 'usage: source-dev.sh [up|shell|check]' >&2; exit 2 ;;
esac
