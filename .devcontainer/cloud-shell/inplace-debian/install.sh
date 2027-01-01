#!/usr/bin/env bash
# AI-hint: Scoped Debian development setup. Does not convert the production OS.
set -euo pipefail
bundle="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python3 "$bundle/baseline.py"
p=/workspace/mios-inplace-dev
r=/workspace/MiOS
[[ "$(id -u)" = 1000 && -r "$r/AGENTS.md" ]]
[[ -r "$bundle/manage.py" && -r "$bundle/python-requirements.lock" ]]
python3 "$bundle/seed-node.py"
mkdir -p "$p/downloads" "$p/logs" "$p/native"
export CARGO_HOME="$p/cargo" RUSTUP_HOME="$p/rustup"
export CARGO_TARGET_DIR="$p/target" CARGO_BUILD_JOBS=4
export UV_CACHE_DIR="$p/cache/uv" UV_SYSTEM_CERTS=true
export PATH="$p/cargo/bin:$p/debian/usr/bin:$PATH"
if [[ ! -x "$CARGO_HOME/bin/rustc" ]]; then
    curl -fsSL https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o "$p/downloads/rustup-init"
    curl -fsSL https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init.sha256 -o "$p/downloads/rustup-init.sha256"
    echo "$(awk 'NF { print $1; exit }' "$p/downloads/rustup-init.sha256")  $p/downloads/rustup-init" | sha256sum -c --quiet
    chmod 0755 "$p/downloads/rustup-init"
    "$p/downloads/rustup-init" -y --no-modify-path --profile minimal --default-toolchain 1.100.1 --target x86_64-unknown-linux-musl
fi
rustc --version | grep -q 'rustc 1.100.1 '
python3 "$bundle/prepare-debian.py"
[[ -x "$p/venv/bin/python" ]] || uv venv "$p/venv"
uv pip install --python "$p/venv/bin/python" -c "$r/usr/share/mios/agents/constraints.txt" -r "$bundle/python-requirements.lock"
for manifest in "$r/src/mios-rs/Cargo.toml" "$r/tools/native/Cargo.toml"; do
    cargo fetch --locked --manifest-path "$manifest"
done
cargo build --locked --offline --release --manifest-path "$r/src/mios-rs/Cargo.toml"
cargo build --locked --offline --release --workspace --exclude mios-wallpaperd --manifest-path "$r/tools/native/Cargo.toml" --target x86_64-unknown-linux-musl
programs="$(find -L "$p/target/release" "$p/target/x86_64-unknown-linux-musl/release" -maxdepth 1 -type f -perm /111)"
while IFS= read -r program; do
    cmp -s "$program" "$p/native/${program##*/}" || cp -p "$program" "$p/native/"
done <<<"$programs"
setting() { "$p/native/mios-toml-get" --from "$r/usr/share/mios/mios.toml" --value "$1"; }
asset="$r/$(setting mcp.tmux.assets.x86_64.path)"
echo "$(setting mcp.tmux.assets.x86_64.sha256)  $asset" | sha256sum -c --quiet
member="$(tar -tzf "$asset" | awk -F/ '$NF == "tmux-mcp" && !n++')"
[[ -n "$member" ]] || { echo "$asset holds no tmux-mcp" >&2; exit 1; }
tar -xzOf "$asset" "$member" > "$p/downloads/tmux-mcp"
if [[ -e "$p/native/tmux-mcp" ]]; then
    cmp "$p/downloads/tmux-mcp" "$p/native/tmux-mcp"
else
    install -m 0755 "$p/downloads/tmux-mcp" "$p/native/tmux-mcp"
fi
ide="$(setting build.pins.code_server.version)"
if [[ ! -r "$p/downloads/code-server-$ide.tar.gz" ]]; then
    curl -fL "https://github.com/coder/code-server/releases/download/v$ide/code-server-$ide-linux-amd64.tar.gz" -o "$p/downloads/code-server-$ide.tar.gz"
fi
echo "$(setting build.pins.code_server.assets.x86_64_tar.sha256)  $p/downloads/code-server-$ide.tar.gz" | sha256sum -c --quiet
if [[ ! -x "$p/ide/code-server-$ide-linux-amd64/bin/code-server" ]]; then
    mkdir -p "$p/ide"; tar -xzf "$p/downloads/code-server-$ide.tar.gz" -C "$p/ide"
fi
if [[ ! -x "$p/node/node_modules/opencode-linux-x64/bin/opencode" ]]; then
    npm --cache "$p/cache/npm" --prefix "$p/node" ci --ignore-scripts
fi
python3 "$bundle/manage.py" stage
printf '{}\n' | "$p/env" "$p/native/mios-ai-config" --root "$r" --opencode-stdin > "$p/config/opencode-generated.candidate"
python3 "$bundle/manage.py" stage
workbench="$p/ide/code-server-$ide-linux-amd64/lib/vscode/out/vs/code/browser/workbench/workbench.html"
"$p/env" "$r/tools/lib/miosd.sh" mios-vscode-custom-css patch --target "$workbench" --css "$r/usr/share/mios/themes/code-server-terminal.css"
"$p/env" "$r/tools/lib/miosd.sh" mios-vscode-custom-css verify --target "$workbench" --css "$r/usr/share/mios/themes/code-server-terminal.css"
# This no-clobber registration needs permission to write ~/.local/bin, not root.
python3 "$bundle/manage.py" register
bash "$bundle/resume.sh"
"$p/env" "$p/venv/bin/python" "$bundle/mcp-smoke.py"
printf '%s\n' 'Scoped MiOS Debian development setup verified. Production OS/hardware services remain outside this setup.'
