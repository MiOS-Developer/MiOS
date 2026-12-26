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
component="${MIOS_COMPONENT:-mios-toml-get}"
case "$component" in mios-toml-get|mios-resolver|mios-displays) ;; *) echo "Unsupported component" >&2; exit 2;; esac
export MIOS_COMPONENT="$component"
python3 tools/ci-suites.py --require-host-cpus
python3 tools/ci-suites.py --check
. /etc/os-release
test "$ID" = fedora
expected_fedora="$(python3 -c 'import tomllib; print(tomllib.load(open("usr/share/mios/mios.toml","rb"))["versions"]["fedora"])')"
test "$VERSION_ID" = "$expected_fedora"
# Source-controlled environment values: verify projection rather than override it.
readarray -t spec < <(python3 - <<'PY'
import os, tomllib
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
assert os.environ["MIOS_COMPONENT"] in load("tools/native/Cargo.toml")["workspace"]["members"]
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
observer_pid=
cleanup() {
  if [[ -n "$observer_pid" ]]; then
    kill "$observer_pid" 2>/dev/null || true
    wait "$observer_pid" 2>/dev/null || true
  fi
  if test -d "$scratch/stage"; then chmod u+w "$scratch/stage"; fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT
if [[ "$component" == mios-resolver ]]; then
# Preserve the 30-minute hard bound while collecting real child-process
# evidence from /proc (names, state, cumulative CPU ticks, RSS pages).
# Do not print command arguments or treat an observer sample as test progress.
python3 -u - "$$" <<'PROC' &
import os, sys, time
from pathlib import Path
parent = int(sys.argv[1])
observer = os.getpid()
def descendants(pid):
    try:
        children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
    except OSError:
        return
    for item in children:
        child = int(item)
        if child != observer:
            yield child
            yield from descendants(child)
while Path(f"/proc/{parent}").is_dir():
    time.sleep(60)
    rows = []
    for pid in descendants(parent):
        try:
            raw = Path(f"/proc/{pid}/stat").read_text()
            name = raw[raw.index("(")+1:raw.rindex(")")]
            fields = raw[raw.rindex(")")+2:].split()
            rows.append((pid, name, fields[0], int(fields[11])+int(fields[12]), int(fields[21])))
        except (OSError, ValueError, IndexError):
            continue
    if rows:
        print("Native process sample (pid, comm, state, cpu_ticks, rss_pages):", sorted(rows)[:24])
PROC
observer_pid=$!
fi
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
# Scope by explicit allowlist; resolver also exercises the existing differential feature.
test_features=()
test_args=()
if [[ "$component" == mios-resolver ]]; then
  command -v bash
  command -v python3
  test_features=(--features difftest)
elif [[ "$component" == mios-displays ]]; then
  # Preserve the output of the existing optional installed-projector check.
  # This hosted component is not a live Hyprland acceptance environment.
  test_args=(-- --show-output)
fi
timeout --kill-after=15s 1200s cargo test --release --locked --target "$target" --jobs "$jobs" -p "$component" "${test_features[@]}" "${test_args[@]}"
timeout --kill-after=15s 300s cargo auditable build --release --locked --target "$target" --jobs "$jobs" -p "$component"
bin="$CARGO_TARGET_DIR/$target/release/$component"
test -x "$bin"
readelf -h "$bin"
readelf -lW "$bin" > "$scratch/program-headers"
! grep -q 'INTERP' "$scratch/program-headers"
readelf -dW "$bin" > "$scratch/dynamic"
! grep -q '(NEEDED)' "$scratch/dynamic"
grep -Eq 'FLAGS_1.*PIE' "$scratch/dynamic"
readelf -SW "$bin" > "$scratch/sections"
grep -Fq '.dep-v0' "$scratch/sections"
if [[ "$component" == mios-toml-get ]]; then
  test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor versions fedora)" = "$expected_fedora"
test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor build.toolchain channel)" = "$channel"
test "$(MIOS_TOML_ROOT="$root" "$bin" --vendor absent missing sentinel)" = sentinel
set +e
MIOS_TOML_ROOT="$root" "$bin" --help >"$scratch/help" 2>&1
rc=$?
set -e
test "$rc" -eq 2
  grep -Fq 'usage: mios-toml-get' "$scratch/help"
elif [[ "$component" == mios-displays ]]; then
  "$bin" --help > "$scratch/help"
  grep -Fq -- 'mios-displays -- MiOS monitor settings backend' "$scratch/help"
  grep -Fq -- '--color-mode hdr|sdr' "$scratch/help"
  set +e
  "$bin" invalid-fixture > "$scratch/displays-invalid.json" 2> "$scratch/displays-invalid.stderr"
  rc=$?
  set -e
  test "$rc" -eq 1
  python3 - "$scratch/displays-invalid.json" <<'PYJSON'
import json, sys
from pathlib import Path
d = json.loads(Path(sys.argv[1]).read_text())
assert d.get("ok") is False and "unknown command" in d.get("error", "")
PYJSON
else
  "$bin" --root "$root" --check-parse
  "$bin" --root "$root" --emit=json > "$scratch/resolver-json"
  python3 - "$scratch/resolver-json" <<'PY'
import json, sys
from pathlib import Path
d = json.loads(Path(sys.argv[1]).read_text())
assert isinstance(d, dict) and d
PY
  set +e
  "$bin" --root "$root" --emit=invalid-fixture >"$scratch/invalid" 2>&1
  rc=$?
  set -e
  test "$rc" -eq 1
  grep -Fq 'Unsupported emit format' "$scratch/invalid"
fi
git -C "$root" diff --exit-code
test -z "$(git -C "$root" status --porcelain)"
# Stage only after tests and identity gates. The stage is private to this job,
# immutable by convention (read-only mode), content-addressed, and deleted by
# EXIT trap; no provider artifact upload from a public source project.
stage="$scratch/stage"
mkdir "$stage"
digest="$(sha256sum "$bin" | cut -d' ' -f1)"
name="${component}-${digest}"
install -m 0555 "$bin" "$stage/$name"
test "$(sha256sum "$stage/$name" | cut -d' ' -f1)" = "$digest"
python3 - "$root" "$stage" "$name" "$component" "$target" "$SOURCE_DATE_EPOCH" <<'PY'
import hashlib, json, os, re, subprocess, sys
from pathlib import Path
root, stage = map(Path, sys.argv[1:3])
name, component, target, epoch = sys.argv[3:]
def sha(p): return hashlib.sha256(p.read_bytes()).hexdigest()
def run(*args): return subprocess.check_output(args, cwd=root, text=True).strip()
images = set(re.findall(r"registry\.fedoraproject\.org/fedora@sha256:[0-9a-f]{64}", (root/".circleci/config.yml").read_text()))
assert len(images) == 1
manifest = {
 "configured_public_image": next(iter(images)),
 "provider": "circleci",
 "pipeline_number": os.environ.get("CIRCLE_PIPELINE_NUMBER"),
 "job_number": os.environ.get("CIRCLE_BUILD_NUM"),
 "schema": "mios.component-probe.v1",
 "source_commit": run("git","rev-parse","HEAD"),
 "source_tree": run("git","rev-parse","HEAD^{tree}"),
 "source_epoch": int(epoch),
 "cargo_lock_sha256": sha(root/"tools/native/Cargo.lock"),
 "ssot_sha256": sha(root/"usr/share/mios/mios.toml"),
 "recipe_sha256": sha(root/".circleci/native-component.sh"),
 "config_sha256": sha(root/".circleci/config.yml"),
 "component": component,
 "target": target,
 "rustc": run("rustc","-vV"),
 "cargo": run("cargo","-V"),
 "binary": {"name": name, "sha256": sha(stage/name), "bytes": (stage/name).stat().st_size},
 "evidence": ["release-tests", "static-pie", "auditable", "positive-negative-cli"],
 "release": False, "published": False,
}
path = stage/"manifest.json"
path.write_text(json.dumps(manifest, sort_keys=True, indent=2)+"\n")
path.chmod(0o444)
print(path.read_text(),end="")
print("Manifest SHA256:",sha(path))
PY
chmod 0555 "$stage"
df -h "$scratch" /var/tmp
du -sh "$scratch"
for f in /sys/fs/cgroup/memory.peak /sys/fs/cgroup/memory/memory.max_usage_in_bytes; do
  if test -r "$f"; then printf 'Memory peak %s: ' "$f"; cat "$f"; fi
done
# No artifact upload, install, signing, publishing, or deployment.
