#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Sets executable permissions for the core mios- CLI tools, bakes the SSOT-selected native code-server (its [build.pins.code_server] digest, no REST call) with its verified workbench patches and the newest digest-verified Satty release (mios-shot's annotation editor, falling back to [build.pins.satty] by name when GitHub answers empty), and installs auxiliary scripts like mios-toggle-headless.
# AI-doc: usr/share/doc/mios/manual/automation.md
# mios_pinned_asset sets the mios_pin_* variables.
# shellcheck disable=SC2154
set -euo pipefail
# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

mios_log "Configure MiOS CLI tools"

TOOLS=(
    mios
    mios-backup
    mios-build
    mios-chrome
    mios-deploy
    mios-pull
    mios-rebuild
    mios-update
    hermes
)

for tool in "${TOOLS[@]}"; do
    if [ -f "/usr/bin/$tool" ]; then
        chmod +x "/usr/bin/$tool"
    fi
done

[[ -f "/usr/bin/mios-dash" ]] || ln -sf /usr/libexec/mios/mios-dashboard /usr/bin/mios-dash 2>/dev/null || true

# code-server, native: the [image.sidecars].code_server release (":latest" floats
# to upstream's newest release), its workbench stylesheet and both workbench.js
# patches baked and verified. A container that cannot run the sidecar (the
# devcontainer, Codespaces, a cloud session) starts this one on
# [ports].code_server; an upstream release that moves a patch anchor fails the build.
# The RPM is proven by [build.pins.code_server] when that is the release named
# (no REST call), else by the sha256 GitHub publishes for it; the version baked
# is build output (version manifest + SBOM).
mios_log "Install and bake code-server"
_src="$(cd "${SCRIPT_DIR}/.." && pwd)"
_toml_get() { MIOS_TOML_ROOT="$_src" "${MIOS_TOML_GET:-$_src/usr/libexec/mios/mios-toml-get}" --vendor "$@"; }

# BEGIN MIOS OPEN TERMINAL INSTALL
# This optional backend has its own reviewed CPython/platform artifact closure.
# No service is started, and no credential or Open WebUI database is changed.
mios_install_open_terminal() {
    local enabled arch python venv version artifacts tools_lock temporary
    # General sync does not rewrite every service. Project only this owned unit
    # from the same build input so changed identity/ports cannot leave stale bytes.
    temporary="$(mktemp)"
    if ! mios-unit-gen --root "$_src" --render mios-open-terminal.service >"$temporary"; then
        rm -f -- "$temporary"; return 1
    fi
    if ! install -D -m 0644 "$temporary" /usr/lib/systemd/system/mios-open-terminal.service; then
        rm -f -- "$temporary"; return 1
    fi
    rm -f -- "$temporary"
    enabled="$(_toml_get open_terminal.install enable)"
    case "$enabled" in
        false) mios_log "Open Terminal image install disabled"; return 0 ;;
        true) ;;
        *) mios_err "open_terminal.install.enable must be boolean"; return 1 ;;
    esac
    arch="$(_toml_get open_terminal.install architecture)"
    if [[ "$(uname -m)" != "$arch" ]]; then
        mios_warn "Open Terminal artifact lock is unavailable for this architecture; optional backend omitted"
        return 0
    fi
    python="$(_toml_get open_terminal.install python)"
    venv="/usr/lib/mios/open-terminal/.venv"
    version="$(_toml_get open_terminal version)"
    artifacts="$_src$(_toml_get open_terminal.install artifact_lock)"
    tools_lock="$_src$(_toml_get open_terminal.install build_tools)"
    if [[ -e "$venv" || -L "$venv" ]]; then
        # A re-run keeps a venv that already carries the pinned release.
        if "$venv/bin/python" -c 'import importlib.metadata,sys; assert importlib.metadata.version("open-terminal") == sys.argv[1]' "$version" 2>/dev/null; then
            mios_ok "Open Terminal ${version} already baked in ${venv}"
            return 0
        fi
        if [[ "${MIOS_LIVE_APPLY:-0}" != 1 ]]; then
            mios_err "Open Terminal venv already exists; refusing to overwrite it"; return 1
        fi
        local aside
        aside="${venv}.replaced-$(date +%Y%m%d%H%M%S)"
        mv -- "$venv" "$aside"
        mios_warn "Open Terminal venv was not ${version}: moved to ${aside}; rebuilding"
    fi
    [[ -r "$artifacts" && -r "$tools_lock" ]] || {
        mios_err "Open Terminal reviewed artifact locks are missing"; return 1;
    }
    "$python" -c 'import sys; assert sys.version_info[:2] == (3, 13), "artifact lock requires CPython 3.13"'
    temporary="$(mktemp)"
    # Convert the reviewed build-tools manifest to pip's hash-locked input.
    if ! "$python" - "$tools_lock" >"$temporary" <<'PY'
import json
import re
import sys
from urllib.parse import urlsplit
rows = json.load(open(sys.argv[1], encoding="utf-8"))
assert rows, "empty build tool lock"
for row in rows:
    assert re.fullmatch(r"[a-zA-Z0-9_.-]+", row["name"])
    assert re.fullmatch(r"[a-f0-9]{64}", row["sha256"])
    url = urlsplit(row["url"])
    assert url.scheme == "https" and url.netloc == "files.pythonhosted.org"
    assert not url.query and not url.fragment and not any(c.isspace() for c in row["url"])
    print(f'{row["name"]} @ {row["url"]} --hash=sha256:{row["sha256"]}')
PY
    then rm -f -- "$temporary"; return 1; fi
    local rc=0
    "$python" -m venv "$venv" &&
        "$venv/bin/python" -m pip --isolated install --disable-pip-version-check --no-cache-dir --require-hashes --no-deps --no-compile -r "$temporary" &&
        "$venv/bin/python" -m pip --isolated install --disable-pip-version-check --no-cache-dir --require-hashes --no-deps --no-build-isolation --no-compile -r "$artifacts" &&
        "$venv/bin/python" -m pip --isolated check &&
        "$venv/bin/python" -c 'import importlib.metadata,sys; assert importlib.metadata.version("open-terminal") == sys.argv[1]' "$version" || rc=$?
    rm -f -- "$temporary"
    (( rc == 0 )) || { mios_err "Open Terminal pinned install failed"; return "$rc"; }
    mios_ok "Open Terminal ${version} baked; host credential and admin connection still require provisioning"
}
mios_install_open_terminal
# END MIOS OPEN TERMINAL INSTALL

# shellcheck source=automation/lib/upstream-latest.sh
source "${SCRIPT_DIR}/lib/upstream-latest.sh"
# _cs_fetch_rpm IMAGE DIR: fetch the RPM of the release IMAGE names (":latest" ->
# upstream's newest) into DIR. Sets _cs_version, _cs_rpm, _cs_sha and _cs_url.
_cs_fetch_rpm() {
    local image="$1" dir="$2" want
    want="${image##*:}"
    [[ "$image" == *:* ]] || want=latest
    [[ "$want" == latest || "$want" =~ ^[0-9]+(\.[0-9]+)+$ ]] \
        || { mios_err "[image.sidecars].code_server '${image}' names non-release '${want}'"; exit 1; }
    mios_pinned_asset code_server "$want" "$dir" code-server \
        || { mios_err "code-server ${want}: no verified RPM"; exit 1; }
    [[ "$mios_pin_version" =~ ^[0-9]+(\.[0-9]+)+$ ]] \
        || { mios_err "[image.sidecars].code_server '${image}' resolved to non-release '${mios_pin_version}'"; exit 1; }
    _cs_version="$mios_pin_version" _cs_rpm="$mios_pin_file" _cs_sha="$mios_pin_sha" _cs_url="$mios_pin_url"
}
_cs_dl="$(mktemp -d)"
_cs_fetch_rpm "$(_toml_get image.sidecars code_server)" "$_cs_dl"
dnf install -y "$_cs_rpm"
rm -rf -- "$_cs_dl"
mios_record_resolved code-server "$_cs_version" "$_cs_url" "$_cs_sha"
_cs_scrollbar="$(_toml_get theme.edge code_server_scrollbar_px)"
_cs_perimeter="$(_toml_get theme.edge code_server_perimeter_px)"
[[ -n "$_cs_scrollbar" && -n "$_cs_perimeter" ]] \
    || { mios_err "[theme.edge].code_server_scrollbar_px or code_server_perimeter_px is empty"; exit 1; }
_cs_bake=(--target /usr/lib/code-server/lib/vscode/out/vs/code/browser/workbench/workbench.html
          --css "$_src/usr/share/mios/themes/code-server-terminal.css"
          --scrollbar-px "$_cs_scrollbar" --perimeter-px "$_cs_perimeter")
/usr/libexec/mios/mios-vscode-custom-css patch "${_cs_bake[@]}"
/usr/libexec/mios/mios-vscode-custom-css verify "${_cs_bake[@]}"
mios_ok "code-server ${_cs_version} baked and verified"

# Satty (MPL-2.0, Satty-org/Satty): mios-shot's annotation editor ([desktop.screenshot].editors), run as its own
# program and never linked. The newest upstream release; its prebuilt satty-<arch>-unknown-linux-gnu.tar.gz is
# accepted only against the sha256 GitHub publishes for it or, for the [build.pins.satty] release, the pinned one
# (an empty GitHub answer bakes that pin by name). The licence must still be MPL-2.0, and the version baked is
# build output (version manifest + SBOM).
_satty_repo="$(_toml_get desktop.screenshot satty_repository 2>/dev/null || true)"
if [[ -n "$_satty_repo" ]]; then
    mios_log "Install satty (latest release)"
    _satty_dl="$(mktemp -d)"
    mios_pinned_asset satty latest "$_satty_dl" satty \
        || { mios_err "satty: no verified $(uname -m) release asset"; exit 1; }
    tar -xzf "$mios_pin_file" -C "$_satty_dl" ./satty ./LICENSE
    grep -q '^Mozilla Public License Version 2.0' "${_satty_dl}/LICENSE" \
        || { mios_err "satty LICENSE is no longer MPL-2.0 -- refusing to bake"; exit 1; }
    install -D -m 0755 "${_satty_dl}/satty" /usr/bin/satty
    install -D -m 0644 "${_satty_dl}/LICENSE" /usr/share/licenses/satty/LICENSE
    rm -rf -- "$_satty_dl"
    mios_record_resolved satty "$mios_pin_version" "$mios_pin_url" "$mios_pin_sha"
    mios_ok "satty ${mios_pin_version} installed (mios-shot annotation editor)"
fi

if [ -f "/usr/libexec/mios/mios-vscode-custom-css" ]; then
    chmod +x "/usr/libexec/mios/mios-vscode-custom-css"
    ln -sf "/usr/libexec/mios/mios-vscode-custom-css" "/usr/bin/mios-vscode-custom-css" 2>/dev/null || true
    /usr/libexec/mios/mios-vscode-custom-css install --all 2>/dev/null || true
    mios_ok "Configured VS Code and code-server custom CSS extension across environments"
fi

mios_log "Install mios-toggle-headless"
if [ -f "${SCRIPT_DIR}/mios-toggle-headless" ]; then
    install -Dm0755 "${SCRIPT_DIR}/mios-toggle-headless" "/usr/bin/mios-toggle-headless"
fi

USERENV_SRC=""
for cand in \
    "${SCRIPT_DIR}/../tools/lib/userenv.sh" \
    "/tmp/build/tools/lib/userenv.sh" \
    "/ctx/tools/lib/userenv.sh"
do
    if [[ -f "$cand" ]]; then USERENV_SRC="$cand"; break; fi
done
if [[ -n "$USERENV_SRC" ]]; then
    install -D -m 0644 "$USERENV_SRC" /usr/lib/mios/userenv.sh
    mios_ok "Installed userenv.sh resolver to /usr/lib/mios/userenv.sh"
else
    mios_warn "Tools/lib/userenv.sh not found in build context; mios-env will fall back to legacy env-style files only"
fi

# --- Multi-user Nix Subsystem Setup ---
mios_log "Configure multi-user Nix subsystem"
mkdir -p /etc/nix
if [[ -f /usr/share/mios/nix/nix.conf && ! -f /etc/nix/nix.conf ]]; then
    cp /usr/share/mios/nix/nix.conf /etc/nix/nix.conf
    chmod 0644 /etc/nix/nix.conf
    mios_ok "Deployed default /etc/nix/nix.conf from /usr/share/mios/nix/nix.conf"
fi

mkdir -p /etc/profile.d
cat > /etc/profile.d/nix.sh << 'EOF'
# Nix multi-user environment setup for MiOS
if [ -n "${BASH_VERSION:-}" ] || [ -n "${ZSH_VERSION:-}" ]; then
    export NIX_PROFILES="/nix/var/nix/profiles/default ${HOME}/.nix-profile"
    export PATH="${HOME}/.nix-profile/bin:/nix/var/nix/profiles/default/bin:${PATH}"
    if [ -e /etc/pki/tls/certs/ca-bundle.crt ]; then
        export NIX_SSL_CERT_FILE="/etc/pki/tls/certs/ca-bundle.crt"
    elif [ -e /etc/ssl/certs/ca-certificates.crt ]; then
        export NIX_SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
    fi
fi
EOF
chmod 0644 /etc/profile.d/nix.sh

for unit in nix-daemon.socket nix-daemon.service; do
    if systemctl list-unit-files "${unit}" &>/dev/null; then
        systemctl enable "${unit}" 2>/dev/null || true
        mios_ok "Enabled systemd unit: ${unit}"
    fi
done

mios_log "Bake the MiOS desktop tmux ([keybindings.tmux.desktop.source])"
# The patched tmux backend (float-pane) the TTY desktop and the relay's worker placement need.
# Its build-only inputs leave the layer again: only the binary, its receipt and runtime libraries stay.
# shellcheck source=/dev/null
source "${SCRIPT_DIR}/lib/packages.sh"
_td_before="$(mktemp)"
rpm -qa --qf '%{NAME}\n' | sort -u > "$_td_before"
install_packages_strict "tmux-desktop-build"
if ! bash "${SCRIPT_DIR}/lib/tmux-desktop.sh" "${SCRIPT_DIR}/.." /; then
    # Only an admitted context (podman-MiOS-DEV, image-bake, drift-gate) builds mios-tmux. A live
    # host keeps the build it was given; new builds come from that context.
    _td_bin="$("${SCRIPT_DIR}/../usr/libexec/mios/mios-toml-get" keybindings.tmux.desktop binary 2>/dev/null || true)"
    if [[ "${MIOS_LIVE_APPLY:-0}" == 1 && -n "$_td_bin" && -x "$_td_bin" ]]; then
        mios_warn "mios-tmux not rebuilt on this host; keeping the installed ${_td_bin}"
    else
        exit 1
    fi
fi
mapfile -t _td_added < <(rpm -qa --qf '%{NAME}\n' | sort -u | comm -13 "$_td_before" -)
if ((${#_td_added[@]})); then dnf -y remove --noautoremove "${_td_added[@]}"; fi
rm -f -- "$_td_before"
# The runtime libraries must outlive the build set's removal.
"$(/usr/libexec/mios/mios-toml-get keybindings.tmux.desktop binary)" -V

mios_log "Bake the agent CLIs ([agent_cli].tools)"
# Every profile with the tools phase carries the agent catalog ([profiles.core] lists its package
# sections): the IDE and the devcontainer are the image plus account wiring, and mios-dev-agents
# skips a catalog it finds installed. Hermes is not part of it (system_owned: the full image's
# hermes-agent phase owns it), and nothing here pulls a model.
if [[ "$(_toml_get agent_cli enabled)" == true ]] && _in_build_profile "agent_cli"; then
    _ac_prefix="$(_toml_get agent_cli linux_prefix)"
    install_packages_strict "agent_cli"
    _ac_before="$(mktemp)"
    rpm -qa --qf '%{NAME}\n' | sort -u > "$_ac_before"
    install_packages_strict "agent_cli_build"
    if [[ ! -x "$_ac_prefix/npm/bin/codex" || ! -x "$_ac_prefix/native/zcode" || ! -x "$_ac_prefix/bin/vibe" ]]; then
        # An image build has no home: /root is a dangling link to /var/roothome until boot, so
        # npm's cache (~/.npm), pip's and node-gyp's fail with ENOTDIR. Give the install a
        # throwaway HOME; its caches leave with it.
        # A CLI that fails warns; only a [agent_cli].tools row with required = true fails the build.
        _ac_home="$(mktemp -d -t mios-agent-cli-home.XXXXXX)"
        _ac_rc=0
        HOME="$_ac_home" npm_config_cache="$_ac_home/.npm" \
            /usr/libexec/mios/mios-mcp-server --agent-cli --install || _ac_rc=$?
        rm -rf -- "$_ac_home"
        ((_ac_rc == 0)) || exit "$_ac_rc"
    fi
    # node-gyp's compilers are build-only: the ones this step added leave the layer again.
    mapfile -t _ac_added < <(rpm -qa --qf '%{NAME}\n' | sort -u | comm -13 "$_ac_before" -)
    if ((${#_ac_added[@]})); then dnf -y remove --noautoremove "${_ac_added[@]}"; fi
    rm -f -- "$_ac_before"
    if [[ "${MIOS_LIVE_APPLY:-0}" != 1 ]]; then
        # Download caches are no payload: about 2 GB the image would otherwise carry.
        rm -rf -- "$_ac_prefix/cache" /root/.npm /root/.cache/uv /root/.cache/node-gyp
    fi
fi

mios_ok "CLI tools and Nix subsystem configured; run 'mios'"
