#!/usr/bin/env bash
# Scoped Debian development setup. Does not convert the production OS.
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
    python3 - "$p/downloads" <<'PY'
import hashlib,pathlib,sys
p=pathlib.Path(sys.argv[1]);assert hashlib.sha256((p/'rustup-init').read_bytes()).hexdigest()==(p/'rustup-init.sha256').read_text().split()[0]
PY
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
python3 - "$p" "$r" <<'PY'
from pathlib import Path
import hashlib,shutil,sys,tarfile,tomllib
p,r=map(Path,sys.argv[1:]);d=tomllib.loads((r/'usr/share/mios/mios.toml').read_text())
for folder in [p/'target/release',p/'target/x86_64-unknown-linux-musl/release']:
    for b in folder.iterdir():
        if b.is_file() and b.stat().st_mode & 0o111:
            out=p/'native'/b.name
            if out.exists() and out.read_bytes()==b.read_bytes():continue
            shutil.copy2(b,out)
a=d['mcp']['tmux']['assets']['x86_64'];asset=r/a['path'];assert hashlib.sha256(asset.read_bytes()).hexdigest()==a['sha256']
out=p/'native/tmux-mcp'
with tarfile.open(asset) as tar:
    m=next(x for x in tar.getmembers() if x.isfile() and x.name.split('/')[-1]=='tmux-mcp');data=tar.extractfile(m).read()
    if out.exists():assert out.read_bytes()==data
    else:out.write_bytes(data);out.chmod(0o755)
PY
if [[ ! -r "$p/downloads/code-server.tar.gz" ]]; then
    curl -fL https://github.com/coder/code-server/releases/download/v4.139.1/code-server-4.139.1-linux-amd64.tar.gz -o "$p/downloads/code-server.tar.gz"
fi
python3 - "$p" <<'PY'
import pathlib,hashlib,sys
p=pathlib.Path(sys.argv[1]);assert hashlib.sha256((p/'downloads/code-server.tar.gz').read_bytes()).hexdigest()=='53029be6c5781b7bca49b815fcc9a2a3fc111813ad8c9965b2c0f0d2985a0674'
PY
if [[ ! -x "$p/ide/code-server-4.139.1-linux-amd64/bin/code-server" ]]; then
    mkdir -p "$p/ide"; tar -xzf "$p/downloads/code-server.tar.gz" -C "$p/ide"
fi
if [[ ! -x "$p/node/node_modules/opencode-linux-x64/bin/opencode" ]]; then
    npm --cache "$p/cache/npm" --prefix "$p/node" ci --ignore-scripts
fi
python3 "$bundle/manage.py" stage
printf '{}\n' | "$p/env" "$p/native/mios-ai-config" --root "$r" --opencode-stdin > "$p/config/opencode-generated.candidate"
python3 "$bundle/manage.py" stage
workbench="$p/ide/code-server-4.139.1-linux-amd64/lib/vscode/out/vs/code/browser/workbench/workbench.html"
"$p/env" "$p/venv/bin/python" "$r/usr/libexec/mios/mios-vscode-custom-css" patch --target "$workbench" --css "$r/usr/share/mios/themes/code-server-terminal.css"
"$p/env" "$p/venv/bin/python" "$r/usr/libexec/mios/mios-vscode-custom-css" verify --target "$workbench" --css "$r/usr/share/mios/themes/code-server-terminal.css"
# This no-clobber registration needs permission to write ~/.local/bin, not root.
python3 "$bundle/manage.py" register
bash "$bundle/resume.sh"
"$p/env" "$p/venv/bin/python" "$bundle/mcp-smoke.py"
printf '%s\n' 'Scoped MiOS Debian development setup verified. Production OS/hardware services remain outside this setup.'
