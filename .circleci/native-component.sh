#!/usr/bin/env bash
# AI-hint: Scoped native component proof, not the MiOS image/release pipeline.
# Uses the checked-in workspace, lockfile, generated Cargo target config and SSOT.
set -euo pipefail
umask 077
root="$(git rev-parse --show-toplevel)"
test "$(git -C "$root" rev-parse HEAD)" = "$CIRCLE_SHA1"
export PYTHONDONTWRITEBYTECODE=1
cd "$root"
test "$(uname -m)" = x86_64
python3 tools/ci-suites.py --require-host-cpus
python3 tools/ci-suites.py --check
. /etc/os-release
test "$ID" = fedora
expected_fedora="$(python3 -c 'import tomllib; print(tomllib.load(open("usr/share/mios/mios.toml","rb"))["versions"]["fedora"])')"
test "$VERSION_ID" = "$expected_fedora"
# Source-controlled environment values: verify projection rather than override it.
readarray -t spec < <(python3 - <<'PY'
import tomllib
from pathlib import Path
def load(p): return tomllib.loads(Path(p).read_text())
ssot = load("usr/share/mios/mios.toml")
toolchain = ssot["build"]["toolchain"]
native = ssot["build"]["native"]["linux"]
cargo = load("tools/native/.cargo/config.toml")
rust = load("rust-toolchain.toml")["toolchain"]
target = native["targets"]["x86_64"]
assert rust["channel"] == toolchain["channel"] == "stable"
assert rust["components"] == toolchain["components"]
assert cargo["build"]["target"] == target
assert cargo["build"]["jobs"] == native["jobs"] == 2
assert cargo["target"][target]["linker"] == native["linker"]
assert cargo["target"][target]["rustflags"] == native["rustflags"]
assert native["auditable"] is True and native["pie"]["x86_64"] is True
assert "mios-toml-get" in load("tools/native/Cargo.toml")["workspace"]["members"]
print(toolchain["channel"], target, native["linker"], native["jobs"], *toolchain["components"], sep="\n")
PY
)
test "${#spec[@]}" -ge 5
channel="${spec[0]}"
target="${spec[1]}"
linker="${spec[2]}"
jobs="${spec[3]}"
components=()
for c in "${spec[@]:4}"; do components+=(-c "$c"); done
scratch="$(mktemp -d /root/mios-native-component.XXXXXXXX)"
trap 'rm -rf -- "$scratch"' EXIT
export RUSTUP_HOME="$scratch/rustup" CARGO_HOME="$scratch/cargo"
export PATH="$CARGO_HOME/bin:$PATH"
export CARGO_NET_RETRY=2 CARGO_HTTP_TIMEOUT=60
export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
[[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]]
budget() {
  df -h "$scratch" /var/tmp
  grep -E '^(MemTotal|MemAvailable):' /proc/meminfo
  python3 - "$scratch" <<'PY'
import os, sys
from pathlib import Path
floor = 4 * 1024**3
available = int(next(x.split()[1] for x in Path("/proc/meminfo").read_text().splitlines() if x.startswith("MemAvailable:"))) * 1024
limits = [available]
for f in ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"):
    p = Path(f)
    if p.is_file():
        val = p.read_text().strip()
        if val.isdigit(): limits.append(int(val))
assert min(limits) >= floor, "less than 4 GiB effective memory"
for name in (sys.argv[1], "/var/tmp"):
    s = os.statvfs(name)
    assert s.f_bavail * s.f_frsize >= 10 * 1024**3, "less than 10 GiB free: " + name
PY
}
budget
command -v rustup-init
timeout --kill-after=15s 420s rustup-init -y --no-modify-path --profile minimal --default-toolchain "$channel" --target "$target" "${components[@]}"
rustc -vV
cargo -V
host="$(rustc -vV | sed -n 's/^host: //p')"
test -x "$(rustc --print sysroot)/lib/rustlib/$host/bin/$linker"
libdir="$(rustc --print target-libdir --target "$target")"
compgen -G "$libdir/libstd-*.rlib" >/dev/null
# Install the same auditable wrapper as the canonical Containerfile, using its
# published package lock. Do this outside the source workspace.
(cd "$scratch" && timeout --kill-after=15s 480s cargo install --locked --jobs "$jobs" cargo-auditable)
command -v cargo-auditable
budget
export CARGO_TARGET_DIR="$scratch/target"
cd "$root/tools/native"
timeout --kill-after=15s 720s cargo test --release --locked --target "$target" --jobs "$jobs" -p mios-toml-get
timeout --kill-after=15s 180s cargo auditable build --release --locked --target "$target" --jobs "$jobs" -p mios-toml-get
bin="$CARGO_TARGET_DIR/$target/release/mios-toml-get"
test -x "$bin"
readelf -h "$bin"
readelf -lW "$bin" > "$scratch/program-headers"
! grep -q 'INTERP' "$scratch/program-headers"
readelf -dW "$bin" > "$scratch/dynamic"
! grep -q '(NEEDED)' "$scratch/dynamic"
grep -Eq 'FLAGS_1.*PIE' "$scratch/dynamic"
readelf -SW "$bin" > "$scratch/sections"
grep -Fq '.dep-v0' "$scratch/sections"
test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor versions fedora)" = "$expected_fedora"
test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor build.toolchain channel)" = "$channel"
test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor absent missing sentinel)" = sentinel
set +e
MIOS_TOML_ROOT="$root" "$bin" --help >"$scratch/help" 2>&1
rc=$?
set -e
test "$rc" -eq 2
grep -Fq 'usage: mios-toml-get' "$scratch/help"
git -C "$root" diff --exit-code
test -z "$(git -C "$root" status --porcelain)"
printf 'COMPONENT ONLY: commit=%s target=%s binary_bytes=%s\n' "$CIRCLE_SHA1" "$target" "$(stat -c %s "$bin")"
sha256sum "$root/tools/native/Cargo.lock" "$bin"
# No artifact upload, install, signing, publishing, or deployment.
