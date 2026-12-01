#!/usr/bin/env bash
# AI-hint: Container dry run of `miosd workspace`: syncs a throwaway workspace root from local mirrors of this checkout (identity and remotes from a throwaway user tier), then mounts the repo overlay in a disposable rootless podman container and checks that repo edits show at their FHS paths, container writes stay out of the repo, excluded and runtime paths keep the container's own copies, watch follows renames, and reset restores the container's own trees. No host change: one mktemp directory and one --rm container.
# AI-related: src/mios-rs/miosd/src/workspace.rs, usr/share/mios/mios.toml, .devcontainer/README.md, .devcontainer/boot-mios-systems.sh
# Usage: [MIOS_MIOSD_BIN=<miosd, static for a foreign image>] [MIOS_DRYRUN_IMAGE=<local image>] bash tests/test-workspace-overlay-dryrun.sh
# The host part (sync, identity, code-workspace, the literal-url refusal) always runs. The
# container part needs podman and the lower-layer image already present: [image].ref
# unless MIOS_DRYRUN_IMAGE names a stand-in. A suite never pulls it; without it the
# container part reports SKIP and only the host part counts.
set -euo pipefail

unset MIOS_TOML MIOS_VENDOR_TOML MIOS_HOST_TOML MIOS_VENDOR_TOML_D MIOS_HOST_TOML_D MIOS_USER_TOML_D MIOS_URLS_REPO MIOS_URLS_BOOTSTRAP_REPO MIOS_URLS_DEV_LOOP_REPO MIOS_URLS_MICRO_REPO

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
miosd="${MIOS_MIOSD_BIN:-}"
if [[ -z "$miosd" ]]; then
    for candidate in "$here"/src/mios-rs/target/x86_64-unknown-linux-musl/release/miosd \
                     "$here"/src/mios-rs/target/release/miosd "$here"/src/mios-rs/target/debug/miosd; do
        if [[ -x "$candidate" ]] && "$candidate" workspace --help >/dev/null 2>&1; then
            miosd="$candidate"
            break
        fi
    done
fi
if [[ -z "$miosd" ]]; then
    echo "Building miosd for testing..."
    (cd "$here/src/mios-rs" && cargo build --locked -p miosd)
    miosd="$here/src/mios-rs/target/debug/miosd"
fi
command -v git >/dev/null 2>&1 || { echo "FAIL git is required"; exit 1; }
image="${MIOS_DRYRUN_IMAGE:-$(MIOS_TOML_ROOT="$here" python3 "$here/usr/libexec/mios/mios-toml-get" image ref)}"

t="$(mktemp -d /var/tmp/mios-workspace-dryrun.XXXXXX)"
cleanup() { { command -v podman >/dev/null 2>&1 && podman unshare rm -rf "$t"; } 2>/dev/null || rm -rf "$t"; }
trap cleanup EXIT

pass=0
fail=0
ok() { echo "PASS $*"; pass=$((pass + 1)); }
no() { echo "FAIL $*"; fail=$((fail + 1)); }
check() { local what="$1"; shift; if "$@"; then ok "$what"; else no "$what"; fi; }
sum() { sha256sum "$1" 2>/dev/null | cut -c1-64; }
state_of() { python3 -c 'import json, sys; print({r["name"]: r["state"] for r in json.load(open(sys.argv[1]))["repos"]}[sys.argv[2]])' "$1" "$2"; }
seed_git() { git -C "$1" -c user.name=seed -c user.email=seed@localhost -c commit.gpgsign=false "${@:2}"; }

# The SSOT under test is this working tree's vendor tier alone (no host tier, no drop-ins).
mkdir -p "$t/ssot/usr/share/mios"
cp "$here/usr/share/mios/mios.toml" "$t/ssot/usr/share/mios/mios.toml"

# Local mirrors stand in for the [urls] remotes: this checkout's HEAD for MiOS, one-commit repos for the rest.
mkdir -p "$t/remotes"
git -c safe.directory='*' clone --quiet --bare --no-local "$here" "$t/remotes/MiOS.git"
for name in mios-bootstrap -dev-loop mios-micro; do
    git init --quiet --bare --initial-branch=main "$t/remotes/$name.git"
    s="$t/seed/$name"
    git init --quiet --initial-branch=main "$s"
    echo "$name" > "$s/README"
    seed_git "$s" add README
    seed_git "$s" commit --quiet -m seed
    seed_git "$s" push --quiet "$t/remotes/$name.git" main
done

user_tier() {  # <file> <workspace root> <remotes dir as the miosd that reads it sees it>
    cat > "$1" <<EOF
[identity]
fullname = "Dry Run"
email = "dry-run@localhost"
[urls]
repo = "file://$3/MiOS.git"
bootstrap_repo = "file://$3/mios-bootstrap.git"
dev_loop_repo = "file://$3/-dev-loop.git"
micro_repo = "file://$3/mios-micro.git"
[workspace]
root = "$2"
EOF
}
user_tier "$t/user-host.toml" "$t/workspaces" "$t/remotes"
user_tier "$t/user-container.toml" "/workspaces" "/dryrun/remotes"
W() { MIOS_USER_TOML="$t/user-host.toml" "$miosd" workspace --root "$t/ssot" "$@"; }

echo "== sync on the host, in a throwaway workspace root"
W sync --json > "$t/sync1.json"
for name in MiOS mios-bootstrap -dev-loop mios-micro; do
    check "sync cloned $name" test "$(state_of "$t/sync1.json" "$name")" = cloned
done
check "commits in a checkout carry [identity] from the tiers" test "$(git -C "$t/workspaces/MiOS" config --local user.name)" = "Dry Run"
check "commit signing follows [workspace.git]" test "$(git -C "$t/workspaces/mios-micro" config --local commit.gpgsign)" = false
check "the code-workspace lists every repo" python3 -c 'import json, sys; f = json.load(open(sys.argv[1]))["folders"]; sys.exit([x["path"] for x in f] != ["MiOS", "mios-bootstrap", "-dev-loop", "mios-micro"])' "$t/workspaces/mios.code-workspace"
echo "upstream" >> "$t/seed/mios-micro/README"
seed_git "$t/seed/mios-micro" commit --quiet -am upstream
seed_git "$t/seed/mios-micro" push --quiet "$t/remotes/mios-micro.git" main
echo "local" >> "$t/workspaces/mios-bootstrap/README"
W sync --json > "$t/sync2.json"
check "a clean checkout fast-forwards to the remote default branch" test "$(state_of "$t/sync2.json" mios-micro)" = fast-forwarded
check "a dirty checkout is kept" test "$(state_of "$t/sync2.json" mios-bootstrap)" = kept
check "the dirty edit survives" grep -qx local "$t/workspaces/mios-bootstrap/README"
cat > "$t/user-literal.toml" <<'EOF'
[workspace]
repos = [ { name = "other", url = "https://example.invalid/other.git" } ]
EOF
rc=0; MIOS_USER_TOML="$t/user-literal.toml" "$miosd" workspace --root "$t/ssot" plan >/dev/null 2>"$t/literal.err" || rc=$?
check "a literal repo url is refused" test "$rc" -ne 0
check "the refusal names the rule" grep -q 'never a literal' "$t/literal.err"

host_ssot_before="$(sum /usr/share/mios/mios.toml)"

cat > "$t/inner.sh" <<'INNER'
set -uo pipefail
M=/opt/mios/bin/miosd
R=/workspaces/MiOS
W() { "$M" workspace --root /dryrun/ssot "$@"; }
ok() { echo "PASS $*"; }
no() { echo "FAIL $*"; }
check() { local what="$1"; shift; if "$@"; then ok "$what"; else no "$what"; fi; }
sum() { sha256sum "$1" 2>/dev/null | cut -c1-64; }
listing() { ls -A "$1" 2>/dev/null || echo absent; }
no_mounts_left() { ! grep -q ' mios-workspace ' /proc/self/mountinfo; }
resolv0="$(sum /etc/resolv.conf)"; hosts0="$(sum /etc/hosts)"; passwd0="$(sum /etc/passwd)"
sudoers0="$(listing /etc/sudoers.d)"; ssot0="$(sum /usr/share/mios/mios.toml)"
# A vendor drop-in only the container has (the repo removed it) and one the repo carries.
mkdir -p /usr/lib/mios/mios.d "$R/usr/lib/mios/mios.d"
echo '# stale' > /usr/lib/mios/mios.d/90-stale.toml
echo '# repo' > "$R/usr/lib/mios/mios.d/10-repo.toml"

W overlay apply || { no "overlay apply"; exit 1; }
check "/usr/share/mios/mios.toml is the repo's vendor SSOT" test "$(sum /usr/share/mios/mios.toml)" = "$(sum "$R/usr/share/mios/mios.toml")"
check "/etc/tmux.conf is the repo's" test "$(sum /etc/tmux.conf)" = "$(sum "$R/etc/tmux.conf")"
printf '\n# dry-run in-place edit\n' >> "$R/etc/tmux.conf"
check "an in-place repo edit is live at /etc/tmux.conf" grep -q 'dry-run in-place edit' /etc/tmux.conf
echo new > "$R/usr/share/mios/dryrun-new.txt"
check "a new repo file is live at /usr/share/mios/dryrun-new.txt" grep -qx new /usr/share/mios/dryrun-new.txt
echo v2 > "$R/usr/share/mios/dryrun-new.txt.tmp"; mv -f "$R/usr/share/mios/dryrun-new.txt.tmp" "$R/usr/share/mios/dryrun-new.txt"
echo "INFO before a remount the rename-replaced file reads: $(cat /usr/share/mios/dryrun-new.txt)"
W overlay refresh >/dev/null
check "after refresh the rename-replaced file reads v2" grep -qx v2 /usr/share/mios/dryrun-new.txt
echo scratch > /usr/share/mios/dryrun-scratch.txt
check "a container write is not written to the repo" test ! -e "$R/usr/share/mios/dryrun-scratch.txt"
check "a container write lands in scratch" test -e /run/mios/workspace-overlay/usr/upper/share/mios/dryrun-scratch.txt
W overlay refresh >/dev/null
check "a refresh keeps scratch" grep -qx scratch /usr/share/mios/dryrun-scratch.txt
check "resolv.conf is still the runtime's" test "$(sum /etc/resolv.conf)" = "$resolv0"
check "hosts is still the runtime's" test "$(sum /etc/hosts)" = "$hosts0"
check "passwd is the container's own" test "$(sum /etc/passwd)" = "$passwd0"
check "sudoers.d is the container's own, not the repo's" test "$(listing /etc/sudoers.d)" = "$sudoers0"
check "a vendor drop-in the repo carries shows" test -e /usr/lib/mios/mios.d/10-repo.toml
check "a vendor drop-in the repo lacks is hidden (opaque)" test ! -e /usr/lib/mios/mios.d/90-stale.toml

W overlay watch > /tmp/watch.log 2>&1 &
wpid=$!
sleep 2
cat /usr/share/mios/dryrun-late.txt >/dev/null 2>&1 || true
echo late > "$R/usr/share/mios/dryrun-late.txt"
echo v3 > "$R/usr/share/mios/dryrun-new.txt.tmp"; mv -f "$R/usr/share/mios/dryrun-new.txt.tmp" "$R/usr/share/mios/dryrun-new.txt"
sleep 3
check "watch: a rename-replaced repo file is live" grep -qx v3 /usr/share/mios/dryrun-new.txt
check "watch: a repo file created after a cached miss is live" grep -qx late /usr/share/mios/dryrun-late.txt
W overlay status
W overlay reset
kill "$wpid" 2>/dev/null; wait "$wpid" 2>/dev/null
sed 's/^/INFO watch: /' /tmp/watch.log | head -20
check "reset: no overlay mount is left" no_mounts_left
check "reset: /usr/share/mios/mios.toml is the container's own again" test "$(sum /usr/share/mios/mios.toml)" = "$ssot0"
check "reset: the container's own drop-in is back" test -e /usr/lib/mios/mios.d/90-stale.toml
check "reset: scratch is gone" test ! -e /usr/share/mios/dryrun-scratch.txt
check "reset: resolv.conf is the runtime's" test "$(sum /etc/resolv.conf)" = "$resolv0"
INNER

ran_container=0
if ! command -v podman >/dev/null 2>&1; then
    echo "SKIP container part: podman is not installed"
elif ! podman image exists "$image" 2>/dev/null; then
    echo "SKIP container part: the lower-layer image is not present locally (set MIOS_DRYRUN_IMAGE to a local image)"
else
    echo "== overlay in a throwaway container from $image"
    ran_container=1
    podman run --rm --cap-add SYS_ADMIN --security-opt label=disable \
        -v "$t/workspaces:/workspaces" -v "$t/remotes:/dryrun/remotes:ro" -v "$t/ssot:/dryrun/ssot:ro" \
        -v "$t/user-container.toml:/dryrun/user.toml:ro" -v "$miosd:/opt/mios/bin/miosd:ro" \
        -v "$t/inner.sh:/dryrun/inner.sh:ro" -e MIOS_USER_TOML=/dryrun/user.toml \
        "$image" bash /dryrun/inner.sh | tee "$t/inner.log" || true
    pass=$((pass + $(grep -c '^PASS' "$t/inner.log" || true)))
    fail=$((fail + $(grep -c '^FAIL' "$t/inner.log" || true)))
    grep -q '^PASS reset: resolv.conf' "$t/inner.log" || no "the container run finished"
fi

echo "== the host and the repo afterwards"
no_host_mounts() { ! grep -q ' mios-workspace ' /proc/self/mountinfo; }
check "the host has no overlay mount" no_host_mounts
check "the host's /usr/share/mios/mios.toml is unchanged" test "$(sum /usr/share/mios/mios.toml)" = "$host_ssot_before"
if [[ "$ran_container" == 1 ]]; then
    git -C "$t/workspaces/MiOS" status --porcelain --untracked-files=all > "$t/repo-status.txt"
    sed 's/^/INFO repo: /' "$t/repo-status.txt"
    check "the repo edit made through the checkout is in git status" grep -qx ' M etc/tmux.conf' "$t/repo-status.txt"
    only_own_edits() { ! grep -Evx ' M etc/tmux.conf|\?\? usr/lib/mios/mios\.d/10-repo\.toml|\?\? usr/share/mios/dryrun-(late|new)\.txt' "$t/repo-status.txt"; }
    check "the repo holds only the edits made to it (no scratch write, no whiteout)" only_own_edits
    no_devices() { [ -z "$(find "$t/workspaces/MiOS" -path "$t/workspaces/MiOS/.git" -prune -o -type c -print)" ]; }
    check "no whiteout reached the repo" no_devices
fi

echo "dry run: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
