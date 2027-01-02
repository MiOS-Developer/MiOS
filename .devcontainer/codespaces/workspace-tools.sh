#!/usr/bin/env bash
# AI-hint: Only the running development workspace gets these tools and privileges.
set -euo pipefail
[[ -f /.dockerenv && $EUID == 0 && ( -n ${CODESPACES:-} || ${MIOS_CLOUD_SHELL_DEV:-} == 1 ) ]]
grep -qx 'ID=fedora' /etc/os-release
command -v dnf5 >/dev/null
test -x /usr/libexec/mios/mios-mcp-server
/usr/lib/mios/mcp/.venv/bin/python3 -c 'from mcp import Client; import uvicorn'
/usr/libexec/mios/tmux-mcp --version
packages=(bash ca-certificates cargo curl findutils gcc git glibc-langpack-en gzip iproute nodejs npm openssh-clients procps-ng python3 python3.13 rust shadow-utils sudo tar tmux unzip util-linux xz)
if ! rpm -q "${packages[@]}" >/dev/null; then
    dnf5 -y install "${packages[@]}"
    dnf5 clean all
fi
if ! id user >/dev/null 2>&1; then
    useradd --uid 1000 --create-home --shell /bin/bash user
fi
[[ $(id -u user) == 1000 ]]
install -d -m 0755 /etc/sudoers.d
printf '%s\n' 'user ALL=(ALL:ALL) NOPASSWD: ALL' > /etc/sudoers.d/90-mios-codespaces
chmod 0440 /etc/sudoers.d/90-mios-codespaces
visudo -cf /etc/sudoers.d/90-mios-codespaces
chown user:user /workspaces
lock=$PWD/.devcontainer/cloud-shell/inplace-debian/package-lock.json
opencode=$(node -p 'require(process.argv[1]).packages["node_modules/opencode-ai"].version' "$lock")
if [[ ! -x /usr/local/bin/opencode || $(/usr/local/bin/opencode --version) != "$opencode" ]]; then
    npm install --global --prefix /usr/local "opencode-ai@$opencode"
fi
/usr/local/bin/opencode --version
