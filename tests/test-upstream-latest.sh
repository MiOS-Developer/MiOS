#!/usr/bin/env bash
# AI-hint: Hermetic two-sided tests for build-time latest resolution (automation/lib/upstream-latest.sh) and its consumers 25-gpu-cdi-toolkits, 49-cosign-policy, 56-fonts, 57-gnome (Bibata), 59-tools (code-server, satty), 64-bake-fan-control and lib/tmux-desktop (MiOS-Tmux): mocked forge (fake curl + file:// git remotes) inside a user+net+mount namespace, so no network is reachable; proves the newest release is resolved and recorded as build output, that a [build.pins] release bakes with no REST call, that a planted empty GitHub answer bakes the pin by name, that a release with no pin fails by name, and that a failed integrity check aborts without installing anything.
# AI-related: automation/lib/upstream-latest.sh, usr/share/mios/mios.toml, automation/25-gpu-cdi-toolkits.sh, automation/49-cosign-policy.sh, automation/56-fonts.sh, automation/57-gnome.sh, automation/59-tools.sh, automation/64-bake-fan-control.sh, automation/lib/tmux-desktop.sh, tools/native/mios-bake-plan/src/latest.rs
set -euo pipefail
ROOT="${MIOS_TEST_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
SSOT="${MIOS_TEST_SSOT:-$ROOT/usr/share/mios/mios.toml}"

# Private namespaces: no network at all, and install targets can be overmounted.
if [[ "${MIOS_UL_TEST_NS:-}" != 1 ]]; then
    exec env MIOS_UL_TEST_NS=1 unshare --user --map-root-user --net --mount bash "${BASH_SOURCE[0]}" "$@"
fi

PLAN=""
for c in "${MIOS_BAKE_PLAN:-}" "$ROOT/tools/native/target/release/mios-bake-plan" \
         "$ROOT/tools/native/target/debug/mios-bake-plan" /usr/bin/mios-bake-plan; do
    [[ -n "$c" && -x "$c" ]] && { PLAN="$c"; break; }
done
[[ -n "$PLAN" ]] || { echo "FAIL mios-bake-plan not built (needed for latest-git)" >&2; exit 1; }

T="$(mktemp -d /var/tmp/mios-ul-test.XXXXXX)"
trap 'rm -rf "$T"' EXIT
mount -t tmpfs tmpfs /tmp
mkdir -p "$T"/{bin,http,git,root/usr/share/mios,sbom,work,libexec,fonts,vendored}
mount --bind "$T/libexec" /usr/libexec/mios
mount --bind "$T/fonts" /usr/share/fonts
# Hidden, not written: an image without vendored payloads (the CI container) already has nothing to fall back on.
if [[ -d /usr/share/mios/vendored ]]; then
    mount --bind "$T/vendored" /usr/share/mios/vendored
fi

export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
export GIT_CONFIG_NOSYSTEM=1 HOME="$T/home"; mkdir -p "$HOME"
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.file://$T/git/.insteadOf" GIT_CONFIG_VALUE_0="https://github.com/"
export MIOS_ROOT="$T/root" MIOS_TOML_ROOT="$T/root" MIOS_BAKE_PLAN="$PLAN" MIOS_SBOM_DIR="$T/sbom" MIOS_VERSION_MANIFEST="$T/versions.tsv"
export MIOS_UL_RETRY_DELAY=0
export UL_BAKE_PLAN="$PLAN"   # automation/lib/upstream-latest.sh tries this binary first
# Hermetic: a caller's GitHub token must not leak into the fake forge or the assertions.
unset GH_TOKEN GITHUB_TOKEN GHCR_TOKEN

# Temp SSOT: the live [build.float] shapes plus this lane's staged fragment.
python3 - "$SSOT" "$T/root/usr/share/mios/mios.toml" <<'PY'
import sys, tomllib
live = tomllib.load(open(sys.argv[1], "rb"))
f = live["build"]["float"]
q = lambda xs: "[" + ", ".join("'" + x + "'" for x in xs) + "]"
open(sys.argv[2], "w").write(
    "[build.float]\nimage_shapes = " + q(f["image_shapes"]) + "\ngit_shapes = " + q(f["git_shapes"]) + "\n"
    "[build.bake_refs]\nventulusd = \"latest\"\n"
    "[security.sigstore]\ncosign_major = 2\ncosign_release_url = \"https://github.com/sigstore/cosign/releases/download\"\n"
    "[image.sidecars]\ncode_server = \"ghcr.io/coder/code-server:latest\"\n")
PY
# [build.pins] fixtures: payloads first, so the fragment carries their real sha256.
_pa=amd64; [[ "$(uname -m)" == aarch64 ]] && _pa=arm64
printf 'cs-rpm-pinned\n' > "$T/cspin"
printf 'satty-pinned\n' > "$T/sattypin"
mkdir -p "$T/vendored/cursors"; printf 'bibata-pinned\n' > "$T/vendored/cursors/bibata.tar.xz"
cat >> "$T/root/usr/share/mios/mios.toml" <<EOF
[theme.cursor_linux]
source_repo = "ful1e5/Bibata_Cursor"
[desktop.screenshot]
satty_repository = "https://github.com/Satty-org/Satty"
[build.pins.code_server]
repository = "coder/code-server"
tag_prefix = "v"
version = "4.139.1"
[build.pins.code_server.assets.$(uname -m)]
name = "code-server-{version}-${_pa}.rpm"
sha256 = "$(sha256sum "$T/cspin" | cut -d" " -f1)"
[build.pins.satty]
repository_from = "desktop.screenshot.satty_repository"
tag_prefix = "v"
version = "0.22.0"
[build.pins.satty.assets.$(uname -m)]
name = "satty-$(uname -m)-unknown-linux-gnu.tar.gz"
sha256 = "$(sha256sum "$T/sattypin" | cut -d" " -f1)"
[build.pins.bibata]
repository_from = "theme.cursor_linux.source_repo"
tag_prefix = "v"
version = "2.0.7"
[build.pins.bibata.assets.noarch]
name = "Bibata-Modern-Classic.tar.xz"
sha256 = "$(sha256sum "$T/vendored/cursors/bibata.tar.xz" | cut -d" " -f1)"
vendored = "$T/vendored/cursors/bibata.tar.xz"
[build.pins.nopin]
repository = "acme/nopin"
tag_prefix = "v"
[build.pins.nopin.assets.noarch]
name = "nopin-{version}.tar"
EOF

# Fake forge over HTTPS: URL -> $T/http/<host>/<path>, '?' kept as '__Q__'.
# <file>.status / .body / .headers override the HTTP answer for -w/-D callers,
# and <file>.curlexit makes curl itself fail with that exit code. Every -H
# header sent is logged to curl.headers as "<url> <header>".
cat > "$T/bin/curl" <<EOF
#!/usr/bin/env bash
out=""; url=""; prev=""; wfmt=""; hdump=""; hdrs=()
for a in "\$@"; do
    case "\$prev" in
        -o|--output) out="\$a" ;;
        -w|--write-out) wfmt="\$a" ;;
        -D|--dump-header) hdump="\$a" ;;
        -H|--header) hdrs+=("\$a") ;;
    esac
    case "\$a" in https://*|http://*) url="\$a" ;; --output=*) out="\${a#--output=}" ;; esac
    prev="\$a"
done
echo "\$url" >> "$T/curl.log"
for h in "\${hdrs[@]}"; do echo "\$url \$h" >> "$T/curl.headers"; done
f="$T/http/\${url#*://}"; f="\${f//\\?/__Q__}"
if [[ -f "\$f.curlexit" ]]; then
    echo "curl: (\$(cat "\$f.curlexit")) simulated transport failure" >&2
    exit "\$(cat "\$f.curlexit")"
fi
if [[ -n "\$wfmt" ]]; then
    code=200; body="\$f"
    if [[ -f "\$f.status" ]]; then code="\$(cat "\$f.status")"; body="\$f.body"
    elif [[ ! -f "\$f" ]]; then code=404; body=/dev/null; fi
    { printf 'HTTP/2 %s\r\n' "\$code"; [[ -f "\$f.headers" ]] && cat "\$f.headers"; } > "\${hdump:-/dev/null}"
    if [[ -n "\$out" ]]; then cat "\$body" > "\$out"; else cat "\$body"; fi
    printf '%s' "\$code"
    exit 0
fi
[[ -f "\$f" ]] || exit 22
[[ -f "\$f.status" ]] && (( \$(cat "\$f.status") >= 400 )) && exit 22  # -f: an HTTP error is curl exit 22
if [[ -n "\$out" ]]; then cp "\$f" "\$out"; else cat "\$f"; fi
EOF
printf '#!/bin/sh\nexit 1\n' > "$T/bin/go"
printf '#!/bin/sh\necho "dnf5 $*" >> "%s/dnf.log"\n' "$T" > "$T/bin/dnf5"
cp "$T/bin/dnf5" "$T/bin/dnf"
chmod +x "$T/bin/"*
export PATH="$T/bin:$PATH"

pass() { echo "PASS $*"; }
fail() { echo "FAIL $*" >&2; exit 1; }
sha() { sha256sum "$1" | awk '{print $1}'; }

# repo OWNER/NAME TAG... : a file:// upstream with lightweight tags, one commit per tag.
repo() {
    local name="$1"; shift
    local w="$T/work/${name//\//_}"
    git init -q "$w"; git -C "$w" commit -q --allow-empty -m init
    git init -q --bare "$T/git/${name}.git"
    for t in "$@"; do git -C "$w" commit -q --allow-empty -m "$t"; git -C "$w" tag -a -m "$t" "$t"; done
    git -C "$w" push -q "$T/git/${name}.git" HEAD:refs/heads/main --tags
}
# asset OWNER/NAME TAG FILE CONTENT_SRC [DIGEST_OVERRIDE]: release asset + release JSON with digest.
asset() {
    local name="$1" tag="$2" file="$3" src="$4" digest="${5:-}"
    local d="$T/http/github.com/${name}/releases/download/${tag}"
    mkdir -p "$d" "$T/http/api.github.com/repos/${name}/releases/tags"
    cp "$src" "$d/$file"
    [[ -n "$digest" ]] || digest="sha256:$(sha "$src")"
    local j="$T/http/api.github.com/repos/${name}/releases/tags/${tag}"
    if [[ -f "$j" ]]; then
        jq --arg n "$file" --arg d "$digest" '.assets += [{name:$n, digest:$d}]' "$j" > "$j.n" && mv "$j.n" "$j"
    else
        jq -n --arg t "$tag" --arg n "$file" --arg d "$digest" '{tag_name:$t, assets:[{name:$n, digest:$d}]}' > "$j"
    fi
}
latest_release() {  # OWNER/NAME TAG: the forge's releases/latest answer
    mkdir -p "$T/http/api.github.com/repos/$1/releases"
    jq -n --arg t "$2" '{tag_name:$t}' > "$T/http/api.github.com/repos/$1/releases/latest"
}

# shellcheck source=automation/lib/upstream-latest.sh
source "$ROOT/automation/lib/upstream-latest.sh"

# --- network really is unreachable ------------------------------------------
if command -v getent >/dev/null && getent hosts github.com >/dev/null 2>&1 && \
   timeout 3 bash -c 'exec 3<>/dev/tcp/140.82.112.3/443' 2>/dev/null; then
    fail "test namespace can reach the network"
fi
pass "test namespace has no network"

# --- lib: highest tag of a shape, pre-releases never win ----------------------
repo acme/tool v1.2.0 v1.10.0 v2.0.0-rc1
[[ "$(mios_latest_git_tag_matching https://github.com/acme/tool.git '^v[0-9]+(\.[0-9]+)*$')" == v1.10.0 ]] \
    || fail "tag shape resolution"
[[ "$(mios_latest_git_ref https://github.com/acme/tool.git 2>/dev/null)" == v1.10.0 ]] || fail "latest-git fallback"
pass "lib resolves the newest release tag (v1.10.0, rc ignored)"

# --- 49-cosign-policy: newest v2 release, proven by cosign_checksums.txt ------
grep -q 'mios_cosign_fetch_latest' "$ROOT/automation/49-cosign-policy.sh" || fail "49 does not use the resolver"
! grep -qE 'COSIGN_VERSION:\?|v2\.6\.4' "$ROOT/automation/49-cosign-policy.sh" || fail "49 still reads a pinned version"
repo sigstore/cosign v2.4.0 v2.6.9 v2.7.0-rc1 v3.0.1
printf 'cosign-binary-v2.6.9\n' > "$T/cos"
asset sigstore/cosign v2.6.9 cosign-linux-amd64 "$T/cos"
printf '%s  cosign-linux-amd64\n%s  cosign-linux-arm64\n' "$(sha "$T/cos")" "$(printf 0%.0s {1..64})" > "$T/sums"
asset sigstore/cosign v2.6.9 cosign_checksums.txt "$T/sums"
out="$(mios_cosign_fetch_latest https://github.com/sigstore/cosign/releases/download 2 "$T/out/cosign" amd64)"
read -r tag got <<< "$out"
[[ "$tag" == v2.6.9 && "$got" == "$(sha "$T/cos")" && -x "$T/out/cosign" ]] || fail "cosign latest-in-major: $out"
mios_record_resolved cosign "$tag" "https://github.com/sigstore/cosign/releases/tag/$tag" "$got"
grep -qP "^cosign\tv2\.6\.9\t$got$" "$T/sbom/binaries.tsv" || fail "cosign not recorded in SBOM"
grep -qP "^cosign\tv2\.6\.9\t" "$T/versions.tsv" || fail "cosign not recorded in version manifest"
pass "cosign: newest v2 (v2.6.9, not v3/rc) resolved, verified, recorded"
printf 'tampered\n' > "$T/http/github.com/sigstore/cosign/releases/download/v2.6.9/cosign-linux-amd64"
set +e; ( mios_cosign_fetch_latest https://github.com/sigstore/cosign/releases/download 2 "$T/out/cosign-bad" amd64 ) 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && ! -e "$T/out/cosign-bad" ]] && grep -q INTEGRITY "$T/err" || fail "cosign tamper not aborted (rc=$rc)"
pass "cosign: checksum mismatch aborts (exit 3) and installs nothing"

# --- 64-bake-fan-control: latest release, clone proven against the advertised commit
grep -q 'mios_git_bake_checkout' "$ROOT/automation/64-bake-fan-control.sh" || fail "64 does not use the resolver"
! grep -q 'echo v5\.1\.0' "$ROOT/automation/64-bake-fan-control.sh" || fail "64 keeps the v5.1.0 fallback"
repo Plan-B-Development/ventulusd v5.1.0 v5.2.0
latest_release Plan-B-Development/ventulusd v5.2.0
want="$(git --git-dir="$T/git/Plan-B-Development/ventulusd.git" rev-parse 'v5.2.0^{commit}')"
out="$(mios_git_bake_checkout https://github.com/Plan-B-Development/ventulusd.git latest "$T/out/vsrc")"
[[ "$out" == "v5.2.0 $want" && "$(git -C "$T/out/vsrc" rev-parse HEAD)" == "$want" ]] || fail "ventulusd latest: $out"
grep -q 'api.github.com/repos/Plan-B-Development/ventulusd/releases/latest' "$T/curl.log" || fail "forge latest not consulted"
pass "ventulusd: latest -> v5.2.0 at the advertised commit"
# A forged advertisement (ls-remote says another commit) must abort the bake.
cat > "$T/bin/git" <<EOF
#!/usr/bin/env bash
if [[ "\$1" == ls-remote ]]; then /usr/bin/git "\$@" | sed -E 's/^[0-9a-f]{40}/0123456789abcdef0123456789abcdef01234567/'; exit "\${PIPESTATUS[0]}"; fi
exec /usr/bin/git "\$@"
EOF
chmod +x "$T/bin/git"; hash -r
set +e; ( mios_git_bake_checkout https://github.com/Plan-B-Development/ventulusd.git v5.2.0 "$T/out/vbad" ) >/dev/null 2>"$T/err"; rc=$?; set -e
rm -f "$T/bin/git"; hash -r
[[ $rc -eq 3 ]] && grep -q INTEGRITY "$T/err" || fail "ventulusd commit mismatch not aborted (rc=$rc)"
pass "ventulusd: commit != advertised id aborts (exit 3)"

# --- 25-gpu-cdi-toolkits: no fallback tags; assets proven by GitHub digests ---
! grep -qE 'FALLBACK_TAG|v1\.3\.0|v0\.7\.0' "$ROOT/automation/25-gpu-cdi-toolkits.sh" || fail "25 keeps fallback tags"
# shellcheck source=/dev/null  # the two consumer functions, excerpted at run time
source <(sed -n '/^AMD_REPO=/p;/^INTEL_REPO=/p;/^_install_amd_ctk() {/,/^}/p;/^_install_intel_sg() {/,/^}/p' "$ROOT/automation/25-gpu-cdi-toolkits.sh")
warn() { echo "WARN $*" >&2; }; mios_ok() { echo "OK $*" >&2; }
repo ROCm/container-toolkit v1.3.0 v1.4.0
latest_release ROCm/container-toolkit v1.4.0
printf 'rpm-payload\n' > "$T/rpm"
asset ROCm/container-toolkit v1.4.0 amd-container-toolkit-1.4.0-1.el9.x86_64.rpm "$T/rpm"
_install_amd_ctk 2>"$T/err"
grep -q 'amd-container-toolkit-1.4.0-1.el9.x86_64.rpm' "$T/dnf.log" || fail "AMD RPM not installed: $(cat "$T/err")"
grep -qP "^amd-container-toolkit\tv1\.4\.0\t$(sha "$T/rpm")$" "$T/sbom/binaries.tsv" || fail "AMD not recorded"
pass "amd-container-toolkit: latest v1.4.0 resolved, digest-verified, recorded"
repo intel/intel-resource-drivers-for-kubernetes specs-generator-v0.7.0 gpu-v0.9.0 specs-generator-v0.8.1
printf 'intel-bin\n' > "$T/ibin"
asset intel/intel-resource-drivers-for-kubernetes specs-generator-v0.8.1 intel-cdi-specs-generator-linux-amd64 "$T/ibin"
_install_intel_sg 2>"$T/err"
[[ -x /usr/libexec/mios/intel-cdi-specs-generator ]] || fail "Intel generator not installed: $(cat "$T/err")"
grep -qP "^intel-cdi-specs-generator\tspecs-generator-v0\.8\.1\t$(sha "$T/ibin")$" "$T/sbom/binaries.tsv" || fail "Intel not recorded"
pass "intel-cdi-specs-generator: latest specs-generator-v0.8.1 (not gpu-*) resolved, verified, recorded"
rm -f /usr/libexec/mios/intel-cdi-specs-generator
asset intel/intel-resource-drivers-for-kubernetes specs-generator-v0.8.1 intel-cdi-specs-generator-linux-amd64 "$T/ibin" "sha256:$(printf 1%.0s {1..64})"
jq '.assets |= [.[-1]]' "$T/http/api.github.com/repos/intel/intel-resource-drivers-for-kubernetes/releases/tags/specs-generator-v0.8.1" > "$T/j" \
    && mv "$T/j" "$T/http/api.github.com/repos/intel/intel-resource-drivers-for-kubernetes/releases/tags/specs-generator-v0.8.1"
set +e; ( _install_intel_sg ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && ! -e /usr/libexec/mios/intel-cdi-specs-generator ]] && grep -q INTEGRITY "$T/err" \
    || fail "Intel digest mismatch not aborted (rc=$rc)"
pass "intel-cdi-specs-generator: digest mismatch aborts (exit 3), nothing installed"
jq '.assets[0] |= del(.digest)' "$T/http/api.github.com/repos/intel/intel-resource-drivers-for-kubernetes/releases/tags/specs-generator-v0.8.1" > "$T/j" \
    && mv "$T/j" "$T/http/api.github.com/repos/intel/intel-resource-drivers-for-kubernetes/releases/tags/specs-generator-v0.8.1"
: > "$T/curl.log"
_install_intel_sg 2>"$T/err"
[[ ! -e /usr/libexec/mios/intel-cdi-specs-generator ]] || fail "Intel installed without a published digest"
! grep -q 'releases/download' "$T/curl.log" || fail "Intel asset downloaded without a digest"
pass "intel-cdi-specs-generator: no published digest -> not downloaded, not installed"

# --- 56-fonts: Symbols-Only Nerd Font, no fallback tag ------------------------
! grep -q 'NERD_FALLBACK_TAG' "$ROOT/automation/56-fonts.sh" || fail "56 keeps NERD_FALLBACK_TAG"
# shellcheck source=/dev/null
source <(sed -n '/^_install_nerd_symbols() {/,/^}/p' "$ROOT/automation/56-fonts.sh")
mios_log() { echo "LOG $*" >&2; }
repo ryanoasis/nerd-fonts v3.4.0 v3.5.0
latest_release ryanoasis/nerd-fonts v3.5.0
mkdir -p "$T/z"; printf 'ttf' > "$T/z/SymbolsNerdFont-Regular.ttf"
(cd "$T/z" && python3 -c 'import zipfile; z=zipfile.ZipFile("../nerd.zip","w"); z.write("SymbolsNerdFont-Regular.ttf")')
asset ryanoasis/nerd-fonts v3.5.0 NerdFontsSymbolsOnly.zip "$T/nerd.zip"
_install_nerd_symbols 2>"$T/err"
[[ -f /usr/share/fonts/nerd-symbols/SymbolsNerdFont-Regular.ttf ]] || fail "nerd font not installed: $(cat "$T/err")"
grep -qP "^NerdFontsSymbolsOnly\tv3\.5\.0\t$(sha "$T/nerd.zip")$" "$T/sbom/binaries.tsv" || fail "nerd not recorded"
pass "nerd-fonts: latest v3.5.0 resolved, digest-verified, recorded"
rm -rf /usr/share/fonts/nerd-symbols
printf 'evil' > "$T/http/github.com/ryanoasis/nerd-fonts/releases/download/v3.5.0/NerdFontsSymbolsOnly.zip"
set +e; ( _install_nerd_symbols ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && ! -e /usr/share/fonts/nerd-symbols/SymbolsNerdFont-Regular.ttf ]] || fail "nerd tamper not aborted (rc=$rc)"
pass "nerd-fonts: tampered zip aborts (exit 3), no font installed"
# F36: an asset the forge publishes no digest for is a hard failure (die, exit 1),
# never a warning; nothing is downloaded or installed.
eval "$(grep -E '^(log_ts|die)\(\)' "$ROOT/automation/lib/common.sh")"
_nj="$T/http/api.github.com/repos/ryanoasis/nerd-fonts/releases/tags/v3.5.0"
jq '.assets |= map(del(.digest))' "$_nj" > "$_nj.n" && mv "$_nj.n" "$_nj"
cp "$T/nerd.zip" "$T/http/github.com/ryanoasis/nerd-fonts/releases/download/v3.5.0/NerdFontsSymbolsOnly.zip"
set +e; ( _install_nerd_symbols ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 1 && ! -e /usr/share/fonts/nerd-symbols/SymbolsNerdFont-Regular.ttf ]] \
    && grep -q 'Nerd Font not installed (no verified artefact)' "$T/err" \
    || fail "nerd no-digest did not hard-fail (rc=$rc): $(cat "$T/err")"
pass "nerd-fonts: no published digest dies (exit 1), nothing installed"

# --- 59-tools: code-server :latest -> newest release RPM, digest-verified -----
# shellcheck source=/dev/null
source <(sed -n '/^_cs_repo=/p;/^_cs_fetch_rpm() {/,/^}/p' "$ROOT/automation/59-tools.sh")
repo coder/code-server v4.139.1 v4.142.0
latest_release coder/code-server v4.142.0
arch=amd64; [[ "$(uname -m)" == aarch64 ]] && arch=arm64
printf 'cs-rpm\n' > "$T/csrpm"
asset coder/code-server v4.142.0 "code-server-4.142.0-${arch}.rpm" "$T/csrpm"
mkdir -p "$T/csdl"
_cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csdl" 2>"$T/err"
# shellcheck disable=SC2154  # _cs_version/_cs_sha are set by the excerpted _cs_fetch_rpm
[[ "$_cs_version" == 4.142.0 && "$_cs_sha" == "$(sha "$T/csrpm")" && -f "$T/csdl/code-server-4.142.0-${arch}.rpm" ]] \
    || fail "code-server latest: ${_cs_version:-} $(cat "$T/err")"
pass "code-server: :latest -> 4.142.0, RPM digest-verified"
printf 'evil\n' > "$T/http/github.com/coder/code-server/releases/download/v4.142.0/code-server-4.142.0-${arch}.rpm"
mkdir -p "$T/csbad"; set +e; ( _cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csbad" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && -z "$(ls -A "$T/csbad")" ]] && grep -q INTEGRITY "$T/err" || fail "code-server tamper not aborted (rc=$rc)"
pass "code-server: tampered RPM aborts (exit 3)"
cp "$T/csrpm" "$T/http/github.com/coder/code-server/releases/download/v4.142.0/code-server-4.142.0-${arch}.rpm"

# A rate-limited API is reported as such (status, GitHub's message, the limit
# headers), never as a missing digest, and the unproven release is not downloaded.
_csj="$T/http/api.github.com/repos/coder/code-server/releases/tags/v4.142.0"
printf '403' > "$_csj.status"
printf '{"message":"API rate limit exceeded for 203.0.113.7."}' > "$_csj.body"
printf 'x-ratelimit-limit: 60\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 1795000000\r\n' > "$_csj.headers"
: > "$T/curl.log"
mkdir -p "$T/csrl"; set +e; ( _cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csrl" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 1 && -z "$(ls -A "$T/csrl")" ]] || fail "code-server rate limit: rc=$rc $(cat "$T/err")"
grep -qF 'HTTP 403 (API rate limit exceeded for 203.0.113.7.), unauthenticated, x-ratelimit-remaining 0, x-ratelimit-reset 1795000000' "$T/err" \
    || fail "rate limit not reported with status and limit headers: $(cat "$T/err")"
grep -q 'metadata unavailable from the GitHub API' "$T/err" || fail "rate limit not named as unavailable metadata: $(cat "$T/err")"
! grep -q 'publishes no digest' "$T/err" || fail "rate limit misreported as a missing digest: $(cat "$T/err")"
! grep -q 'releases/download/v4.142.0' "$T/curl.log" || fail "asset downloaded without release metadata"
# [build.pins]: the rate limit falls back to the pinned 4.139.1 by name; this fixture
# publishes no pinned asset yet, so the fallback fails too rather than guess.
grep -q 'MIOS-PIN-FALLBACK: code-server 4.142.0' "$T/err" || fail "rate limit did not fall back to the pin by name: $(cat "$T/err")"
pass "code-server: API HTTP 403 rate limit reported as such (not 'no digest'), unproven release not downloaded, pin fallback named"
rm -f "$_csj.status" "$_csj.body" "$_csj.headers"

# A transport failure names curl's error.
printf '6' > "$_csj.curlexit"
mkdir -p "$T/csnet"; set +e; ( _cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csnet" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 1 && -z "$(ls -A "$T/csnet")" ]] || fail "code-server transport failure: rc=$rc"
grep -qF 'request failed (curl exit 6: curl: (6) simulated transport failure)' "$T/err" \
    || fail "transport failure not reported with curl's error: $(cat "$T/err")"
! grep -q 'publishes no digest' "$T/err" || fail "transport failure misreported as a missing digest"
pass "code-server: curl transport failure reported with its exit code and message"
rm -f "$_csj.curlexit"

# A release that really lists no digest keeps its own message.
cp "$_csj" "$T/csj.keep"
jq '.assets |= map(del(.digest))' "$T/csj.keep" > "$_csj"
mkdir -p "$T/csnd"; set +e; ( _cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csnd" ) >/dev/null 2>"$T/err"; rc=$?; set -e
{ [[ $rc -eq 1 && -z "$(ls -A "$T/csnd")" ]] && grep -q 'publishes no digest' "$T/err" && ! grep -q 'GitHub API' "$T/err"; } \
    || fail "missing digest not reported as such: rc=$rc $(cat "$T/err")"
pass "code-server: a release without a digest is still reported as 'publishes no digest'"
cp "$T/csj.keep" "$_csj"

# The build secret authenticates GitHub API calls; the token reaches no log.
mkdir -p "$T/secrets"; printf 'ghs_TESTTOKEN0123456789\n' > "$T/secrets/mios_github_token"
printf '403' > "$_csj.status"; printf '{"message":"Forbidden"}' > "$_csj.body"
: > "$T/curl.headers"
mkdir -p "$T/csauth"
set +e; ( export SCURL_SECRETS_DIR="$T/secrets"; _cs_fetch_rpm "ghcr.io/coder/code-server:latest" "$T/csauth" ) >"$T/out.log" 2>"$T/err"; rc=$?; set -e
grep -qx 'https://api.github.com/repos/coder/code-server/releases/tags/v4.142.0 Authorization: token ghs_TESTTOKEN0123456789' "$T/curl.headers" \
    || fail "build secret not sent to the GitHub API: $(cat "$T/curl.headers")"
grep -qF 'HTTP 403 (Forbidden), authenticated' "$T/err" || fail "authenticated call not reported as such: $(cat "$T/err")"
! grep -q 'ghs_TESTTOKEN' "$T/err" "$T/out.log" || fail "token leaked into the log"
pass "code-server: the mios_github_token build secret authenticates the API call and stays out of the log"
rm -f "$_csj.status" "$_csj.body" "$T/secrets/mios_github_token"

# --- [build.pins]: the pinned release needs no REST call; an empty answer bakes the pin
arch=amd64; [[ "$(uname -m)" == aarch64 ]] && arch=arm64
d="$T/http/github.com/coder/code-server/releases/download/v4.139.1"; mkdir -p "$d"
cp "$T/cspin" "$d/code-server-4.139.1-${arch}.rpm"
grep -q 'mios_pinned_asset code_server' "$ROOT/automation/59-tools.sh" || fail "59 code-server does not use the pin resolver"
grep -q 'mios_pinned_asset satty' "$ROOT/automation/59-tools.sh" || fail "59 satty does not use the pin resolver"
grep -q 'mios_pinned_asset bibata' "$ROOT/automation/57-gnome.sh" || fail "57 does not use the pin resolver"
! grep -q 'api.github.com' "$ROOT/automation/57-gnome.sh" || fail "57 still calls api.github.com itself"
# cs_try IMAGE DIR: _cs_fetch_rpm exits on failure, so run it in a subshell and fail by name.
cs_try() {
    ( _cs_fetch_rpm "$@" && printf '_cs_version=%q _cs_sha=%q mios_pin_source=%q\n' "$_cs_version" "$_cs_sha" "$mios_pin_source" > "$T/csvars" ) 2>"$T/err" \
        || fail "_cs_fetch_rpm $1 failed: $(cat "$T/err")"
    # shellcheck source=/dev/null
    source "$T/csvars"
}

: > "$T/curl.log"; mkdir -p "$T/cs1"
cs_try "ghcr.io/coder/code-server:4.139.1" "$T/cs1"
[[ "$_cs_version" == 4.139.1 && "$_cs_sha" == "$(sha "$T/cspin")" && "$mios_pin_source" == pin && -f "$T/cs1/code-server-4.139.1-${arch}.rpm" ]] \
    || fail "code-server pinned release: ${_cs_version:-} ${mios_pin_source:-} $(cat "$T/err")"
! grep -q 'api.github.com' "$T/curl.log" || fail "pinned code-server release still asked the REST API"
pass "code-server: the [build.pins] release bakes from the pinned sha256 with no REST call"

# Planted empty lookup: the forge answers 200 with an empty body for every release query.
_api="$T/http/api.github.com/repos/coder/code-server/releases"
: > "$_api/latest"; : > "$_api/tags/v4.142.0"
: > "$T/curl.log"; mkdir -p "$T/cs2"
cs_try "ghcr.io/coder/code-server:latest" "$T/cs2"
[[ "$_cs_version" == 4.139.1 && "$_cs_sha" == "$(sha "$T/cspin")" && "$mios_pin_source" == pin ]] \
    || fail "code-server empty lookup did not bake the pin: ${_cs_version:-} $(cat "$T/err")"
grep -q 'MIOS-PIN-FALLBACK: code-server 4.142.0' "$T/err" || fail "code-server fallback not named: $(cat "$T/err")"
! grep -q 'releases/download/v4.142.0' "$T/curl.log" || fail "unproven 4.142.0 RPM was downloaded"
pass "code-server: planted empty GitHub answer bakes pinned 4.139.1, named MIOS-PIN-FALLBACK"

printf 'evil\n' > "$d/code-server-4.139.1-${arch}.rpm"
mkdir -p "$T/cs3"; set +e; ( _cs_fetch_rpm "ghcr.io/coder/code-server:4.139.1" "$T/cs3" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && -z "$(ls -A "$T/cs3")" ]] && grep -q INTEGRITY "$T/err" || fail "pinned code-server tamper not aborted (rc=$rc)"
pass "code-server: an asset that is not the pinned sha256 aborts (exit 3)"

# Satty: no upstream reachable at all (no git remote, no API) -> the pin.
d="$T/http/github.com/Satty-org/Satty/releases/download/v0.22.0"; mkdir -p "$d"
cp "$T/sattypin" "$d/satty-$(uname -m)-unknown-linux-gnu.tar.gz"
mios_pinned_asset satty latest "$T/sat" satty 2>"$T/err" || fail "satty pin fallback failed: $(cat "$T/err")"
[[ "$mios_pin_version" == 0.22.0 && "$mios_pin_sha" == "$(sha "$T/sattypin")" ]] || fail "satty pin fallback: $(cat "$T/err")"
grep -q 'MIOS-PIN-FALLBACK: satty: newest release could not be resolved' "$T/err" || fail "satty fallback not named"
[[ "$mios_pin_url" == https://github.com/Satty-org/Satty/releases/tag/v0.22.0 ]] || fail "satty release URL: $mios_pin_url"
pass "satty: unresolvable newest release bakes pinned 0.22.0, named MIOS-PIN-FALLBACK"

# Bibata (57-gnome): newest == pin -> the vendored copy, no network download.
repo ful1e5/Bibata_Cursor v2.0.6 v2.0.7
mkdir -p "$T/http/api.github.com/repos/ful1e5/Bibata_Cursor/releases"; : > "$T/http/api.github.com/repos/ful1e5/Bibata_Cursor/releases/latest"
: > "$T/curl.log"
mios_pinned_asset bibata latest "$T/bib" Bibata 2>"$T/err" || fail "bibata vendored pin failed: $(cat "$T/err")"
[[ "$mios_pin_version" == 2.0.7 && "$mios_pin_source" == vendored && -f "$T/bib/Bibata-Modern-Classic.tar.xz" ]] \
    || fail "bibata vendored pin: ${mios_pin_version:-} ${mios_pin_source:-} $(cat "$T/err")"
! grep -q 'releases/download' "$T/curl.log" || fail "bibata downloaded despite a matching vendored copy"
pass "Bibata: empty releases/latest -> ls-remote v2.0.7 == pin -> vendored copy, nothing downloaded"
printf 'tampered\n' > "$T/vendored/cursors/bibata.tar.xz"
set +e; ( mios_pinned_asset bibata latest "$T/bib2" Bibata ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 ]] && grep -q INTEGRITY "$T/err" || fail "bibata vendored mismatch not aborted (rc=$rc)"
pass "Bibata: a vendored copy that is not the pinned sha256 aborts (exit 3)"

# No pin to fall back on: the empty answer fails by name and downloads nothing.
repo acme/nopin v1.0.0
mkdir -p "$T/http/api.github.com/repos/acme/nopin/releases/tags"; : > "$T/http/api.github.com/repos/acme/nopin/releases/tags/v1.0.0"
: > "$T/curl.log"
set +e; ( mios_pinned_asset nopin latest "$T/np" nopin ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 1 && -z "$(ls -A "$T/np" 2>/dev/null)" ]] && grep -q 'MIOS-PIN-MISSING: nopin 1.0.0' "$T/err" \
    || fail "unpinned empty lookup did not fail by name (rc=$rc): $(cat "$T/err")"
! grep -q 'releases/download' "$T/curl.log" || fail "unpinned asset downloaded without a digest"
pass "no pin: an empty GitHub answer fails by name (MIOS-PIN-MISSING, exit 1), nothing downloaded"


# --- tmux-desktop: MiOS-Tmux floats to the newest release, proven by its asset digest
grep -q 'mios_tmux_source_fetch' "$ROOT/automation/lib/tmux-desktop.sh" || fail "tmux-desktop.sh does not use the resolver"
python3 - "$SSOT" <<'PY' || fail "[keybindings.tmux.desktop.source] does not float"
import sys, tomllib
s = tomllib.load(open(sys.argv[1], "rb"))["keybindings"]["tmux"]["desktop"]["source"]
assert s["version"] == "latest" and "{version}" in s["url"] and "sha256" not in s, s
PY
_tt='https://github.com/tmux/tmux/releases/download/{version}/tmux-{version}.tar.gz'
_ts='^[0-9]+\.[0-9]+[a-z]?$'
repo tmux/tmux 3.7c 3.8 3.9-rc
latest_release tmux/tmux 3.8
printf 'tmux-3.8-source\n' > "$T/tsrc"
asset tmux/tmux 3.8 tmux-3.8.tar.gz "$T/tsrc"
out="$(mios_tmux_source_fetch "$_tt" latest "" "$_ts" "$T/out/tmux.tar.gz")"
[[ "$out" == "3.8 $(sha "$T/tsrc") https://github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz" \
    && "$(sha "$T/out/tmux.tar.gz")" == "$(sha "$T/tsrc")" ]] || fail "tmux latest: $out"
grep -q 'api.github.com/repos/tmux/tmux/releases/latest' "$T/curl.log" || fail "tmux: forge latest not consulted"
pass "tmux: latest -> 3.8 (not 3.9-rc), tarball proven by its published digest"
# A letter point release is the newest release when upstream says so.
latest_release tmux/tmux 3.8a
printf 'tmux-3.8a-source\n' > "$T/tsrc_a"
asset tmux/tmux 3.8a tmux-3.8a.tar.gz "$T/tsrc_a"
read -r _tv _ <<<"$(mios_tmux_source_fetch "$_tt" latest "" "$_ts" "$T/out/tmux-a.tar.gz")"
[[ "$_tv" == 3.8a ]] || fail "tmux letter release: $_tv"
pass "tmux: a letter point release (3.8a) floats in"
# A latest release outside the shape, a tampered tarball, or no published digest: nothing usable.
latest_release tmux/tmux next-3.9
set +e; ( mios_tmux_source_fetch "$_tt" latest "" "$_ts" "$T/out/tmux-n.tar.gz" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -ne 0 && ! -e "$T/out/tmux-n.tar.gz" ]] || fail "tmux: off-shape latest accepted"
latest_release tmux/tmux 3.8
printf 'evil\n' > "$T/http/github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz"
set +e; ( mios_tmux_source_fetch "$_tt" latest "" "$_ts" "$T/out/tmux-bad.tar.gz" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && ! -e "$T/out/tmux-bad.tar.gz" ]] && grep -q INTEGRITY "$T/err" || fail "tmux tamper not aborted (rc=$rc)"
jq '.assets |= map(del(.digest))' "$T/http/api.github.com/repos/tmux/tmux/releases/tags/3.8" > "$T/j" \
    && mv "$T/j" "$T/http/api.github.com/repos/tmux/tmux/releases/tags/3.8"
set +e; ( mios_tmux_source_fetch "$_tt" latest "" "$_ts" "$T/out/tmux-nod.tar.gz" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -ne 0 && ! -e "$T/out/tmux-nod.tar.gz" ]] || fail "tmux fetched without a published digest"
pass "tmux: off-shape latest, tampered tarball (exit 3) and missing digest all fetch nothing"
# A pinned version is proven by its SSOT digest, not by the forge.
cp "$T/tsrc" "$T/http/github.com/tmux/tmux/releases/download/3.8/tmux-3.8.tar.gz"
out="$(mios_tmux_source_fetch "$_tt" 3.8 "$(sha "$T/tsrc")" "$_ts" "$T/out/tmux-pin.tar.gz")"
[[ "$out" == "3.8 $(sha "$T/tsrc") "* ]] || fail "tmux pinned: $out"
set +e; ( mios_tmux_source_fetch "$_tt" 3.8 "$(printf 0%.0s {1..64})" "$_ts" "$T/out/tmux-pbad.tar.gz" ) >/dev/null 2>"$T/err"; rc=$?; set -e
[[ $rc -eq 3 && ! -e "$T/out/tmux-pbad.tar.gz" ]] || fail "tmux pinned mismatch not aborted (rc=$rc)"
pass "tmux: a pinned release is proven by its SSOT sha256"

echo "PASS test-upstream-latest: all consumers resolve latest, record it, and abort on integrity failure"
