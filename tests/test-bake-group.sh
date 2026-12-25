#!/usr/bin/env bash
# AI-hint: Tests mios-bake-group against a stubbed podman and a throwaway image store, checking what it pulls.
set -euo pipefail

_self="${BASH_SOURCE[0]}"
_self_dir="$(cd "$(dirname "$_self")" && pwd)"
ROOT="$(cd "$_self_dir/.." && pwd)"

log() { printf '[test-bake-group] %s\n' "$*"; }
die() { printf '[test-bake-group] ERROR: %s\n' "$*" >&2; exit 1; }

tmp_dir="$(mktemp -d /tmp/bake-group-test.XXXXXX)"
trap 'rm -rf "$tmp_dir"' EXIT

# mios-bake-group defaults STORE to /usr/lib/containers/storage, which a
# runner cannot create. The tool already honours an override, so point it
# at the fixture directory rather than requiring root.
export STORE="${tmp_dir}/containers/storage"
mkdir -p "$STORE"

stub_bin="${tmp_dir}/bin"
mkdir -p "$stub_bin"
pull_log="${tmp_dir}/pulls.log"

cat << 'EOF' > "${stub_bin}/podman"
if [[ "$*" == *"pull"* ]]; then
    img="${!#}"
    echo "$img" >> "${MIOS_TEST_PULL_LOG}"
    exit 0
elif [[ "$*" == *"image inspect"* ]]; then
    case "${MIOS_TEST_DIGEST_MODE:-valid}" in
        failed) exit 1 ;;
        missing) exit 0 ;;
        malformed) echo 'sha256:not-a-digest' ;;
        *) printf 'sha256:%064d\n' 1 ;;
    esac
    exit 0
fi
exit 0
EOF
chmod +x "${stub_bin}/podman"

export PATH="${stub_bin}:${PATH}"
export MIOS_TEST_PULL_LOG="$pull_log"

log "Case 1: MIOS_BAKE_BOUND_IMAGES=0 short-circuit"
out="$(MIOS_BAKE_BOUND_IMAGES=0 bash "${ROOT}/usr/libexec/mios/mios-bake-group" sys)"
if [[ "$out" != *"SKIP bound-images bake"* ]]; then
    die "Case 1 failed: output did not contain SKIP message: $out"
fi
if [[ -f "$pull_log" && -s "$pull_log" ]]; then
    die "Case 1 failed: stub podman pulled images despite MIOS_BAKE_BOUND_IMAGES=0"
fi
log "Case 1 passed"

log "Case 2: group .list with N images -> N stub pulls + bound-images.tsv entries"
plan_dir="${tmp_dir}/plan.d"
mkdir -p "$plan_dir"
cat << 'EOF' > "${plan_dir}/01-testgroup.list"
docker.io/library/alpine:3.20
docker.io/library/ubuntu:24.04
EOF

sbom_dir="${tmp_dir}/sbom"
mkdir -p "$sbom_dir"
printf 'image\tdigest\tgroup\tsize_gb\ndocker.io/library/alpine:3.20\tlocal\ttestgroup\t1.5\ndocker.io/library/alpine:3.20\tunknown\ttestgroup\t1.5\ndocker.io/library/ubuntu:24.04\tlocal\ttestgroup\t2.5\n' > "$sbom_dir/bound-images.tsv"

rm -f "$pull_log"
MIOS_PLAN_DIR="$plan_dir" \
STORE="${tmp_dir}/store" \
SCRATCH="${tmp_dir}/scratch" \
SBOM_DIR="$sbom_dir" \
bash "${ROOT}/usr/libexec/mios/mios-bake-group" testgroup

pull_count=0
if [[ -f "$pull_log" ]]; then
    pull_count="$(wc -l < "$pull_log" | tr -d ' ')"
fi

if [[ "$pull_count" -ne 2 ]]; then
    die "Case 2 failed: expected 2 pulls, got $pull_count"
fi

if [[ ! -f "${sbom_dir}/bound-images.tsv" ]]; then
    die "Case 2 failed: bound-images.tsv was not created"
fi

tsv_rows="$(grep -c "docker.io/library/" "${sbom_dir}/bound-images.tsv" || true)"
if [[ "$tsv_rows" -ne 2 ]]; then
    die "Case 2 failed: expected 2 rows in bound-images.tsv, got $tsv_rows"
fi
digest="$(printf 'sha256:%064d' 1)"
awk -F '\t' -v expected="$digest" '
    NR > 1 { if ($2 != expected || NF != 4) exit 1 }
    $1 == "docker.io/library/alpine:3.20" && $4 != "1.5" { exit 1 }
    $1 == "docker.io/library/ubuntu:24.04" && $4 != "2.5" { exit 1 }
' "$sbom_dir/bound-images.tsv" || die 'Case 2: stale digest or lost size column'
log "Case 2 passed"

log "Case 3: firstboot-token image never appears in group .list files"
fb_file="${ROOT}/usr/lib/mios/bake/plan.d/firstboot.list"
if [[ -f "$fb_file" ]]; then
    while IFS= read -r fb_img; do
        [[ -z "$fb_img" ]] && continue
        for gf in "${ROOT}/usr/lib/mios/bake/plan.d/"[0-9]*-[a-z]*.list; do
            [[ -f "$gf" ]] || continue
            if grep -qF "$fb_img" "$gf"; then
                die "Case 3 failed: firstboot image $fb_img found in group list $gf"
            fi
        done
    done < "$fb_file"
fi
log "Case 3 passed"

log "Case 4: localhost/ ref in a pull group fails fast with zero pulls"
cat << 'EOF' > "${plan_dir}/02-badgroup.list"
localhost/mios-testonly:latest
docker.io/library/alpine:3.20
EOF

rm -f "$pull_log"
set +e
out="$(MIOS_PLAN_DIR="$plan_dir" \
    STORE="${tmp_dir}/store" \
    SCRATCH="${tmp_dir}/scratch" \
    SBOM_DIR="$sbom_dir" \
    bash "${ROOT}/usr/libexec/mios/mios-bake-group" badgroup 2>&1)"
rc=$?
set -e
if [[ "$rc" -eq 0 ]]; then
    die "Case 4 failed: bake-group succeeded on a plan containing a localhost/ ref"
fi
if [[ "$out" != *"locally-built image localhost/mios-testonly:latest"* ]]; then
    die "Case 4 failed: missing fail-fast diagnostic in output: $out"
fi
if [[ -f "$pull_log" && -s "$pull_log" ]]; then
    die "Case 4 failed: pulls were attempted despite localhost/ ref in the plan"
fi
log "Case 4 passed"

log "Case 5: missing, malformed or failed local inspect rejects the bake and preserves SBOM"
for mode in missing malformed failed; do
    before="$(sha256sum "$sbom_dir/bound-images.tsv")"
    if out="$(MIOS_TEST_DIGEST_MODE="$mode" MIOS_PLAN_DIR="$plan_dir" \
        STORE="${tmp_dir}/store" SCRATCH="${tmp_dir}/scratch" SBOM_DIR="$sbom_dir" \
        bash "${ROOT}/usr/libexec/mios/mios-bake-group" testgroup 2>&1)"; then
        die "Case 5 failed: $mode digest accepted"
    fi
    [[ "$out" == *"has no valid SHA-256 digest"* ]] || die "Case 5: $mode not diagnosed"
    [[ "$(sha256sum "$sbom_dir/bound-images.tsv")" == "$before" ]] || die "Case 5: SBOM changed on $mode"
done
log "Case 5 passed"

log "Case 6: registry post-check rejects unavailable or invalid digests without claiming versions"
post_script="$tmp_dir/post-image-digests.sh"
quadlets="$tmp_dir/quadlets"
mkdir -p "$quadlets/vendor" "$quadlets/host"
printf '[Container]\nImage=docker.io/library/alpine:3.20\n' > "$quadlets/vendor/test.container"
python3 - "$ROOT/automation/build.sh" "$post_script" "$quadlets" <<'PY'
from pathlib import Path
import sys
text=Path(sys.argv[1]).read_text()
body=text.split('_post_image_digests() {',1)[1].split('_post_log_chain() {',1)[0]
body='_post_image_digests() {'+body
body=body.replace('/usr/share/containers/systemd/',sys.argv[3]+'/vendor/').replace('/etc/containers/systemd/',sys.argv[3]+'/host/')
body=body.replace('/usr/libexec/mios/mios-bake-plan',sys.argv[3]+'/resolver')
body=body.replace('/usr/bin/mios-toml-get',sys.argv[3]+'/toml-get')
Path(sys.argv[2]).write_text('set -euo pipefail\nrecord_version() { printf "%s\t%s\t%s\n" "$@" >> "$MIOS_TEST_VERSION_LOG"; }\n_finding() { printf "%s\n" "$*" >&2; }\n'+body+'\n_post_image_digests\n')
PY
cat > "$stub_bin/skopeo" <<'EOF'
#!/usr/bin/env bash
mirror=0; [[ "$*" == *mirror.example* ]] && mirror=1
case "${MIOS_TEST_DIGEST_MODE:-valid}" in
    failed) exit 1 ;;
    ratelimit) [[ $mirror == 1 ]] && { printf 'sha256:%064d\n' 2; exit 0; }
               echo 'reading manifest: toomanyrequests: rate limit' >&2; exit 1 ;;
    ratelimit-mirror-down) echo 'reading manifest: toomanyrequests: rate limit' >&2; exit 1 ;;
    notfound) [[ $mirror == 1 ]] && { printf 'sha256:%064d\n' 2; exit 0; }
              echo 'reading manifest: manifest unknown' >&2; exit 1 ;;
    missing) exit 0 ;;
    malformed) echo 'sha256:not-a-digest' ;;
    *) printf 'sha256:%064d\n' 1 ;;
esac
EOF
cat > "$quadlets/resolver" <<'EOF'
#!/usr/bin/env bash
case "${MIOS_TEST_RESOLVER_MODE:-passthrough}" in
    failed) exit 1 ;;
    empty) exit 0 ;;
    float) echo 'code.forgejo.org/forgejo/runner:13' ;;
    *) printf '%s\n' "$2" ;;
esac
EOF
chmod +x "$quadlets/resolver"
cat > "$quadlets/toml-get" <<'TOML'
#!/usr/bin/env bash
case "$*" in
    '--lines build.float.digest_mirrors?') echo docker.io ;;
    'build.float.digest_mirrors docker.io') echo mirror.example ;;
    *) exit 2 ;;
esac
TOML
chmod +x "$quadlets/toml-get"
chmod +x "$stub_bin/skopeo"
export MIOS_TEST_VERSION_LOG="$tmp_dir/versions.tsv"
bash "$post_script"
[[ "$(wc -l < "$MIOS_TEST_VERSION_LOG")" -eq 1 ]] || die 'Case 6: valid digest not recorded'
: > "$MIOS_TEST_VERSION_LOG"
out="$(MIOS_TEST_DIGEST_MODE=ratelimit bash "$post_script")" || die 'Case 6: rate-limited registry with live mirror rejected'
grep -q "sha256:$(printf '%064d' 2) via mirror.example" "$MIOS_TEST_VERSION_LOG" || die 'Case 6: mirror digest not recorded with its source'
[[ "$out" == *"rate-limited; digest read via mirror.example"* ]] || die 'Case 6: mirror use not reported'
for mode in missing malformed failed notfound ratelimit-mirror-down; do
    before="$(sha256sum "$MIOS_TEST_VERSION_LOG")"
    if out="$(MIOS_DRIFT_REQUIRE_TOOLS=1 MIOS_TEST_DIGEST_MODE="$mode" bash "$post_script" 2>&1)"; then
        die "Case 6: $mode registry digest accepted"
    fi
    [[ "$out" == *"no verified SHA-256 digest"* ]] || die "Case 6: $mode not diagnosed"
    [[ "$(sha256sum "$MIOS_TEST_VERSION_LOG")" == "$before" ]] || die "Case 6: $mode falsely recorded"
done
log "Case 6 passed"
log "Case 7: local images are explicit skips; empty census and missing inspector fail loudly"
printf '[Container]\nImage=localhost/mios-fixture:latest\n' > "$quadlets/vendor/local.container"
: > "$MIOS_TEST_VERSION_LOG"
out="$(bash "$post_script")"
[[ "$out" == *"Registry digest for locally-built image"* ]] || die 'Case 7: local skip not explicit'
[[ "$(wc -l < "$MIOS_TEST_VERSION_LOG")" -eq 1 ]] || die 'Case 7: local image claimed registry proof'
mv "$quadlets/vendor/test.container" "$quadlets/vendor/test.disabled"
if out="$(bash "$post_script" 2>&1)"; then die 'Case 7: empty registry census accepted'; fi
[[ "$out" == *"No registry image digest subjects"* ]] || die 'Case 7: empty census not diagnosed'
mkdir -p "$tmp_dir/empty-bin"
if out="$(PATH="$tmp_dir/empty-bin" /bin/bash "$post_script" 2>&1)"; then die 'Case 7: missing inspector accepted'; fi
[[ "$out" == *"Required image digest inspector skopeo unavailable"* ]] || die 'Case 7: missing tool not diagnosed'
log "Case 7 passed"
log "Case 8: canonical floating resolver selects concrete registry ref and fails closed"
printf '[Container]\nImage=code.forgejo.org/forgejo/runner:latest\n' > "$quadlets/vendor/test.container"
cat > "$stub_bin/skopeo" <<'EOF'
#!/usr/bin/env bash
[[ "$*" == *'docker://code.forgejo.org/forgejo/runner:13'* ]] || exit 1
printf 'sha256:%064d\n' 1
EOF
: > "$MIOS_TEST_VERSION_LOG"
MIOS_TEST_RESOLVER_MODE=float bash "$post_script"
grep -q $'\tcode.forgejo.org/forgejo/runner:13\t' "$MIOS_TEST_VERSION_LOG" || die 'Case 8: concrete resolved version not recorded'
for mode in failed empty; do
    before="$(sha256sum "$MIOS_TEST_VERSION_LOG")"
    if out="$(MIOS_TEST_RESOLVER_MODE="$mode" bash "$post_script" 2>&1)"; then die "Case 8: $mode resolver accepted"; fi
    [[ "$out" == *"could not resolve its floating release"* ]] || die "Case 8: $mode resolver not diagnosed"
    [[ "$(sha256sum "$MIOS_TEST_VERSION_LOG")" == "$before" ]] || die "Case 8: $mode resolver falsely recorded"
done
log "Case 8 passed"
python3 -B "$ROOT/tests/test-local-producer-sbom.py"
log "All mios-bake-group unit tests passed"
