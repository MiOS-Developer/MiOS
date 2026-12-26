#!/usr/bin/env bash
# AI-hint: bash Unified builder script to build localhost/mios-sys and localhost/mios-cuda shared-base images into the additional containers-storage r...
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MIOS_TOML="${MIOS_TOML:-/usr/share/mios/mios.toml}"
export MIOS_VENDOR_TOML="${MIOS_VENDOR_TOML:-$MIOS_TOML}"
STORE="${STORE:-/usr/lib/containers/storage}"
SCRATCH="${SCRATCH:-/var/tmp/mios-bakescratch}"

if [[ -f "/usr/lib/mios/paths.sh" ]]; then
    source "/usr/lib/mios/paths.sh"
else
    source "${SCRIPT_DIR}/../../lib/mios/paths.sh"
fi

log() { printf '[57-mios-sys-build] %s\n' "$*"; }

_write_forge_receipt() {
    local path="$1"; shift
    python3 - "$path" "$@" <<'PYRECEIPTFORGE'
import json,os,re,sys,tempfile
path,ref,commit,base,base_digest,builder,builder_digest,patch,digest=sys.argv[1:]
hex64=r"[0-9a-f]{64}"
if not re.fullmatch(r"v?[0-9]+(?:\.[0-9]+)*",ref) or not re.fullmatch(r"[0-9a-f]{40}",commit): raise SystemExit("invalid Forge source provenance")
if not base or not builder or not all(re.fullmatch("sha256:"+hex64,v) for v in (base_digest,builder_digest,digest)) or not re.fullmatch(hex64,patch): raise SystemExit("invalid Forge image provenance")
payload={"source_ref":ref,"source_commit":commit,"base_image":base,"base_digest":base_digest,"builder_image":builder,"builder_digest":builder_digest,"patch_sha256":patch,"image_digest":digest,"stdin_password":1}
directory=os.path.dirname(os.path.abspath(path)); os.makedirs(directory,mode=0o755,exist_ok=True)
fd,tmp=tempfile.mkstemp(prefix=".forge-build.",dir=directory,text=True)
try:
    with os.fdopen(fd,"w",encoding="utf-8") as stream: json.dump(payload,stream,sort_keys=True,indent=2); stream.write("\n"); stream.flush(); os.fsync(stream.fileno())
    os.chmod(tmp,0o644); os.replace(tmp,path)
finally:
    if os.path.exists(tmp): os.unlink(tmp)
PYRECEIPTFORGE
}

if [[ "${1:-}" == --write-forge-receipt ]]; then
    [[ "$#" == 10 ]] || { log "ERROR: receipt writer expects path and eight provenance values"; exit 2; }
    shift
    _write_forge_receipt "$@"
    exit 0
fi

# A login shell may point podman at the socket of the running system (CONTAINER_HOST). That podman has no --root, and
# the build and the prune below would run in the live image store.
_podman_local() {
    /usr/bin/env -u CONTAINER_HOST -u CONTAINER_CONNECTION \
      /usr/bin/podman --remote=false --root "$STORE" --runroot "$SCRATCH/run" "$@"
}

if [ "${MIOS_BAKE_BOUND_IMAGES:-1}" != "1" ]; then
    log "SKIP bound-images bake for mios-base, mios-sys, mios-cuda and mios-piper"
    exit 0
fi

BASE="${MIOS_BASE_IMAGE:-registry.fedoraproject.org/fedora-minimal:latest}"
SERVICE_BASE="${MIOS_SERVICE_BASE_IMAGE:-localhost/mios-base:latest}"

log "Base image configured: $BASE"
log "Service base image configured: $SERVICE_BASE"
log "Target storage root: $STORE"

# Resolve all service build inputs once, in Rust, before any image mutation.
_resolver="${MIOS_RESOLVER_BIN:-/usr/bin/mios-resolver}"
[[ -x "$_resolver" ]] || _resolver=/usr/libexec/mios/mios-resolver
_inputs="$("$_resolver" --emit=build-shell)" || { log "ERROR: native service build SSOT resolution failed"; exit 1; }
# TD-1: eval-safe, input=mios-resolver --emit=build-shell, not agent-controlled
eval "$_inputs"

_sunshine_inputs() {
    _sunshine_base="$("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" services.sunshine base)"
    _sunshine_image="$("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" services.sunshine image)"
    _sunshine_packages="$("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" services.sunshine runtime_packages)"
    [[ -n "$_sunshine_base" && "$_sunshine_image" == localhost/* && -n "$_sunshine_packages" ]] || {
        log "ERROR: Sunshine build inputs are incomplete"; return 1;
    }
    read -r -a _sunshine_package_args <<< "$_sunshine_packages"
    for _package in "${_sunshine_package_args[@]}"; do
        [[ "$_package" =~ ^[a-zA-Z0-9][a-zA-Z0-9+.:_-]*$ ]] || {
            log "ERROR: invalid Sunshine package argument"; return 1;
        }
    done
}
_sunshine_inputs
_node_inputs() {
    _node_image="$("${MIOS_TOML_GET:-/usr/bin/mios-toml-get}" services.node image)"
    [[ "$_node_image" =~ ^localhost/[a-z0-9][a-z0-9._/-]*(:[a-zA-Z0-9._-]+)?$ ]] || {
        log "ERROR: node image must resolve to a local build target"; return 1;
    }
}
_node_inputs

_forge_inputs() {
    local getter="${MIOS_TOML_GET:-/usr/bin/mios-toml-get}"
    _forge_base="$("$getter" services.forge base_image)"
    _forge_image="$("$getter" services.forge image)"
    _forge_source="$("$getter" services.forge source_url)"
    _forge_builder="$("$getter" services.forge builder_image)"
    _forge_jobs="$("$getter" services.forge build_jobs)"
    _forge_memory="$("$getter" services.forge build_memory)"
    _forge_go_memory="$("$getter" services.forge go_memory_limit)"
    [[ "$_forge_image" =~ ^localhost/[a-z0-9][a-z0-9._/-]*(:[a-zA-Z0-9._-]+)?$ && "$_forge_source" == https://* && "$_forge_jobs" =~ ^[1-9][0-9]*$ && "$_forge_memory" =~ ^[1-9][0-9]*[mg]$ && "$_forge_go_memory" =~ ^[1-9][0-9]*[MG]iB$ && -n "$_forge_base" && -n "$_forge_builder" ]] || {
        log "ERROR: Forgejo build inputs are incomplete or invalid"; return 1;
    }
}
_forge_inputs

# The shared login database: the pgvector image with Patroni from its own PGDG repository ([shared_login]).
_login_db_inputs() {
    local getter="${MIOS_TOML_GET:-/usr/bin/mios-toml-get}"
    _login_db_image="$("$getter" image.sidecars login_db)"
    _login_db_base="$("$getter" image.sidecars pgvector)"
    _login_db_patroni="$("$getter" shared_login patroni_version)"
    [[ "$_login_db_image" =~ ^localhost/[a-z0-9][a-z0-9._/-]*(:[a-zA-Z0-9._-]+)?$ && -n "$_login_db_base" && "$_login_db_patroni" =~ ^[0-9]+(\.[0-9]+)+$ ]] || {
        log "ERROR: login database build inputs are incomplete or invalid"; return 1;
    }
}
_login_db_inputs

install -d -m 0700 "$SCRATCH"
install -d -m 0700 "$SCRATCH/tmp" "$SCRATCH/run"
CONF="$SCRATCH/storage.conf"
cat > "$CONF" <<'SC'
[storage]
driver = "overlay"
[storage.options]
[storage.options.overlay]
mountopt = "nodev"
[storage.options.pull_options]
enable_partial_images = "true"
convert_images = "true"
use_hard_links = "true"
SC

REG_CONF="$SCRATCH/registries.conf"
cat > "$REG_CONF" <<'RC'
short-name-mode = "permissive"
[[registry]]
location = "docker.io"
[[registry.mirror]]
location = "mirror.gcr.io"
RC


build_image_with_retry() {
    local target_tag="$1"
    local build_dir="$2"
    shift 2
    local attempt=1
    local max_attempts=3
    local backoff=5
    local success=0

    while [[ $attempt -le $max_attempts ]]; do
        log "Attempt $attempt/$max_attempts: Building $target_tag"
        if CONTAINERS_STORAGE_CONF="$CONF" CONTAINERS_REGISTRIES_CONF="$REG_CONF" TMPDIR="$SCRATCH/tmp" \
          _podman_local build \
          --network=host \
          --cap-add all \
          --security-opt seccomp=unconfined \
          --security-opt apparmor=unconfined \
          --layers \
          -t "$target_tag" \
          "$@" \
          "$build_dir"; then
            success=1
            break
        else
            log "WARNING: Build $target_tag failed on attempt $attempt/$max_attempts"
            if [[ $attempt -lt $max_attempts ]]; then
                log "Backing off $backoff seconds before retry"
                sleep "$backoff"
                backoff=$((backoff * 2))
            fi
        fi
        attempt=$((attempt + 1))
    done

    if [[ $success -ne 1 ]]; then
        log "ERROR: Persistent build failure for $target_tag after $max_attempts attempts"
        exit 1
    fi

    if ! CONTAINERS_STORAGE_CONF="$CONF" _podman_local image exists "$target_tag"; then
        log "ERROR: Image verification failed: $target_tag does not exist after build"
        exit 1
    fi
    log "Image $target_tag verified successfully"
}

# Validate the requested sandbox inputs before mutating the export store.
if [[ "${1:-}" == --coderun-sandbox ]]; then
    [[ "$#" == 3 && -d "$2" && ! -L "$2" ]] || {
        log "ERROR: sandbox bake expects a real source directory and tool shim"; exit 2;
    }
    for sandbox_input in "$2/Dockerfile" "$2/exec-init.c" "$3"; do
        [[ -f "$sandbox_input" && ! -L "$sandbox_input" ]] || {
            log "ERROR: sandbox bake inputs must be regular files, not symlinks"; exit 2;
        }
    done
fi

log "Building localhost/mios-base"
build_image_with_retry "localhost/mios-base:latest" "/usr/share/mios/base" \
  --build-arg MIOS_BASE_IMAGE="$BASE" \
  --build-arg "MIOS_MCP_PACKAGES=${MIOS_MCP_PACKAGES:?SSOT packages unresolved}" \
  --build-arg "MIOS_AGENT_CLI_BUILD_PACKAGES=${MIOS_AGENT_CLI_BUILD_PACKAGES:?SSOT packages.agent_cli_build unresolved}" \
  --build-context mios=/

case "${1:-}" in
    --base-only)
        exit 0 ;;
    --coderun-sandbox)
        sandbox_ctx="$(mktemp -d "$SCRATCH/tmp/coderun-context.XXXXXXXX")"
        trap 'rm -rf -- "$sandbox_ctx"' EXIT
        install -m 0644 -- "$2/Dockerfile" "$2/exec-init.c" "$sandbox_ctx/"
        install -m 0644 -- "$3" "$sandbox_ctx/mios_tools.py"
        build_image_with_retry "localhost/mios-coderun-sandbox:latest" "$sandbox_ctx" --pull=missing
        exit 0 ;;
esac

log "Building localhost/mios-sys"
build_image_with_retry "localhost/mios-sys" "/usr/share/mios/sys" \
  --build-arg BASE_IMAGE="$SERVICE_BASE" \
  --build-arg SEARXNG_REF="$SEARXNG_REF"

log "Building localhost/mios-cuda"
build_image_with_retry "localhost/mios-cuda" "/usr/share/mios/cuda" \
  --build-arg BASE_IMAGE="$SERVICE_BASE"

# Native RPC support is absent from the upstream llama-swap engines. Produce a
# matching CPU client/worker pair once, then ship the same immutable bundle in
# every bootc/WSL/installer image instead of enabling an unbacked model route.
_native_getter="${MIOS_TOML_GET:-/usr/bin/mios-toml-get}"
_native_image="$("$_native_getter" llamacpp.distributed image)"
_native_base="$("$_native_getter" llamacpp.distributed build_base)"
_native_commit="$("$_native_getter" llamacpp.distributed source_commit)"
_native_jobs="$("$_native_getter" llamacpp.distributed build_jobs)"
_native_dir="$("$_native_getter" llamacpp.distributed artifact_dir)"
[[ "$_native_image" =~ ^localhost/[a-z0-9][a-z0-9._/-]*(:[a-zA-Z0-9._-]+)?$ &&
   "$_native_commit" =~ ^[0-9a-f]{40}$ && "$_native_jobs" =~ ^[1-8]$ &&
   "$_native_dir" == /usr/libexec/mios/llamacpp-native && -n "$_native_base" ]] || {
    log "ERROR: native llama.cpp producer inputs are incomplete or invalid"; exit 1;
}
/usr/bin/mios-gen distributed-inference build-inputs >/dev/null
/usr/bin/mios-gen mem-admit
build_image_with_retry "$_native_image" /usr/share/mios/llamacpp/native \
  --build-arg "BUILD_BASE=$_native_base" --build-arg "SOURCE_COMMIT=$_native_commit" \
  --build-arg "BUILD_JOBS=$_native_jobs"
install -d -m 0755 "$_native_dir"
CONTAINERS_STORAGE_CONF="$CONF" _podman_local run \
  --rm --network=none --read-only --cap-drop=all --security-opt=no-new-privileges \
  --entrypoint=/usr/bin/tar "$_native_image" -C /usr/libexec/mios/llamacpp-native -cf - . \
  | tar -xf - -C "$_native_dir" --no-same-owner
/usr/bin/mios-gen distributed-inference verify-artifact >/dev/null

# localhost/mios-piper bakes the [services.piper] voice (Law 12); every build
# arg comes from the resolver, and an empty one fails the bake.
log "Building localhost/mios-piper"
_piper_args=()
for _k in MIOS_SERVICES_PIPER_BASE MIOS_SERVICES_PIPER_VERSION MIOS_SERVICES_PIPER_VOICE MIOS_SERVICES_PIPER_UID MIOS_SERVICES_PIPER_GID; do
    _v="${!_k}"
    if [[ -z "$_v" ]]; then
        log "ERROR: ${_k} resolved empty; set [services.piper] in mios.toml"
        exit 1
    fi
    _piper_args+=(--build-arg "${_k}=${_v}")
done
build_image_with_retry "localhost/mios-piper:latest" "/usr/share/mios/piper" "${_piper_args[@]}"

# Complete the rootless portal runtime in the same bound store as the other
# local images. All mutable inputs are selected by the layered SSOT.
build_image_with_retry "$_sunshine_image" "/usr/share/mios/sunshine" \
  --build-arg "BASE_IMAGE=$_sunshine_base" \
  --build-arg "MIOS_SERVICES_SUNSHINE_PACKAGES=$_sunshine_packages"

build_image_with_retry "$_login_db_image" "/usr/share/mios/login-db" \
  --build-arg "BASE_IMAGE=$_login_db_base" \
  --build-arg "PATRONI_VERSION=$_login_db_patroni"

# Ship the same source-built edge runtime instead of depending on an unpublished registry tag.
build_image_with_retry "$_node_image" "/usr/share/mios/node" \
  --build-arg "BASE_IMAGE=$SERVICE_BASE" --build-context mios=/

# Resolve latest stable once; released assets must match the source release.
# Immutable digests/revision are build provenance, not permanent version pins.
_forge_ref="$(/usr/bin/mios-bake-plan latest-git "$_forge_source")"
[[ "$_forge_ref" =~ ^v?[0-9]+(\.[0-9]+)*$ ]] || { log "ERROR: Forgejo source has no stable release"; exit 1; }
_forge_version="${_forge_ref#v}"
_forge_base="$(/usr/bin/mios-bake-plan latest-image "$_forge_base")"
_forge_builder="$(/usr/bin/mios-bake-plan latest-image "$_forge_builder")"
_forge_base_version="$(skopeo inspect --format '{{ index .Labels "org.opencontainers.image.version" }}' "docker://${_forge_base}")"
[[ "$_forge_base_version" == "$_forge_version" ]] || { log "ERROR: Forgejo source and official image release differ"; exit 1; }
_forge_base_digest="$(skopeo inspect --format '{{.Digest}}' "docker://${_forge_base}")"
_forge_builder_digest="$(skopeo inspect --format '{{.Digest}}' "docker://${_forge_builder}")"
_forge_refs="$(git ls-remote --tags "$_forge_source" "refs/tags/${_forge_ref}" "refs/tags/${_forge_ref}^{}")"
_forge_commit="$(printf '%s\n' "$_forge_refs" | awk -v tag="refs/tags/${_forge_ref}" '$2==tag {direct=$1} $2==tag "^{}" {peeled=$1} END {print peeled ? peeled : direct}')"
[[ "$_forge_commit" =~ ^[0-9a-f]{40}$ && "$_forge_base_digest" =~ ^sha256:[0-9a-f]{64}$ && "$_forge_builder_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { log "ERROR: Forgejo source/image provenance is incomplete"; exit 1; }
_forge_patch_sha="$(sha256sum /usr/share/mios/forge/password-stdin.patch | cut -d ' ' -f 1)"
build_image_with_retry "$_forge_image" "/usr/share/mios/forge" \
  --cpu-period=100000 --cpu-quota="$((_forge_jobs * 100000))" --memory="$_forge_memory" --memory-swap="$_forge_memory" --jobs=1 \
  --build-arg "BASE_IMAGE=${_forge_base}@${_forge_base_digest}" \
  --build-arg "BUILDER_IMAGE=${_forge_builder}@${_forge_builder_digest}" \
  --build-arg "SOURCE_URL=$_forge_source" --build-arg "SOURCE_REF=$_forge_ref" \
  --build-arg "SOURCE_COMMIT=$_forge_commit" --build-arg "RELEASE_VERSION=$_forge_version" \
  --build-arg "PATCH_SHA256=$_forge_patch_sha" --build-arg "BUILD_JOBS=$_forge_jobs" \
  --build-arg "GO_MEMORY_LIMIT=$_forge_go_memory"

# Reject a successful build that did not retain the exact source and patch provenance.
_forge_digest="$(CONTAINERS_STORAGE_CONF="$CONF" _podman_local image inspect "$_forge_image" --format '{{.Digest}}')"
[[ "$_forge_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { log "ERROR: Forge image digest is invalid"; exit 1; }
_forge_labels="$(CONTAINERS_STORAGE_CONF="$CONF" _podman_local image inspect "$_forge_image" --format '{{json .Labels}}')"
python3 - "$_forge_labels" "$_forge_ref" "$_forge_commit" "$_forge_patch_sha" <<'PYVERIFYFORGE' || { log "ERROR: Forge image provenance labels mismatch"; exit 1; }
import json,sys
l=json.loads(sys.argv[1])
assert l.get("org.mios.forge.source-ref")==sys.argv[2]
assert l.get("org.mios.forge.source-commit")==sys.argv[3]
assert l.get("org.mios.forge.patch-sha256")==sys.argv[4]
assert l.get("org.mios.forge.stdin-password")=="1"
PYVERIFYFORGE
SBOM_DIR="${SBOM_DIR:-/usr/share/mios/artifacts/sbom}"
# Validate every local producer output before changing any SBOM or provenance file.
_sbom_images=("localhost/mios-base:latest" "localhost/mios-sys:latest" "localhost/mios-cuda:latest"
  "localhost/mios-piper:latest" "$_sunshine_image" "$_node_image" "$_native_image" "$_forge_image")
_sbom_groups=(base sys cuda sys sys sys sys sys)
_sbom_digests=()
for _image in "${_sbom_images[@]}"; do
    if ! _digest="$(CONTAINERS_STORAGE_CONF="$CONF" _podman_local image inspect "$_image" --format '{{.Digest}}')" \
        || [[ ! "$_digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
_login_db_digest="$(CONTAINERS_STORAGE_CONF="$CONF" _podman_local image inspect "$_login_db_image" --format '{{.Digest}}')"
        log "ERROR: local producer image $_image has no valid SHA-256 digest; refusing SBOM update"
        exit 1
    fi
    _sbom_digests+=("$_digest")
done
_base_digest="${_sbom_digests[0]}"; _sys_digest="${_sbom_digests[1]}"; _cuda_digest="${_sbom_digests[2]}"
_piper_digest="${_sbom_digests[3]}"; _sunshine_digest="${_sbom_digests[4]}"; _node_digest="${_sbom_digests[5]}"
_native_digest="${_sbom_digests[6]}"; _forge_digest="${_sbom_digests[7]}"
install -d -m 0755 "$SBOM_DIR"
# Both spellings are emitted by the bake-plan generator; keep their verified
# digests in sync so later plan regeneration cannot restore a placeholder.
printf '%s\t%s\t%s\n' "$_login_db_image" "${_login_db_digest:-local}" "sys" >> "$SBOM_DIR/bound-images.tsv"
_sbom_images+=("localhost/mios-sys" "localhost/mios-cuda")
_sbom_groups+=(sys cuda)
_sbom_digests+=("$_sys_digest" "$_cuda_digest")
_sbom_updates="$(mktemp "$SBOM_DIR/.local-images.XXXXXX")"
_sbom_tmp="$(mktemp "$SBOM_DIR/.bound-images.XXXXXX")"
for _i in "${!_sbom_images[@]}"; do
    printf '%s\t%s\t%s\n' "${_sbom_images[$_i]}" "${_sbom_digests[$_i]}" "${_sbom_groups[$_i]}"
done > "$_sbom_updates"
_sbom_fresh=0
if [[ ! -f "$SBOM_DIR/bound-images.tsv" ]]; then
    _sbom_input=/dev/null
    _sbom_fresh=1
else
    _sbom_input="$SBOM_DIR/bound-images.tsv"
fi
awk -F '\t' -v OFS='\t' -v fresh="$_sbom_fresh" '
    BEGIN { if(fresh) print "image","digest","group","size_gb" }
    NR == FNR { digest[$1]=$2; group[$1]=$3; order[++n]=$1; next }
    $1 in digest { if (!seen[$1]++) { $2=digest[$1]; $3=group[$1]; print }; next }
    { print }
    END { for(i=1;i<=n;i++) if(!seen[order[i]]) print order[i],digest[order[i]],group[order[i]] }
' "$_sbom_updates" "$_sbom_input" > "$_sbom_tmp" 2>/dev/null || {
    rm -f -- "$_sbom_updates" "$_sbom_tmp"; log "ERROR: local SBOM update failed"; exit 1;
}
chmod 0644 "$_sbom_tmp"
mv -f -- "$_sbom_tmp" "$SBOM_DIR/bound-images.tsv"
rm -f -- "$_sbom_updates"
_forge_receipt="${MIOS_FORGE_BUILD_RECEIPT:-$SBOM_DIR/forge-build.json}"
_write_forge_receipt "$_forge_receipt" "$_forge_ref" "$_forge_commit" "$_forge_base" "$_forge_base_digest" "$_forge_builder" "$_forge_builder_digest" "$_forge_patch_sha" "$_forge_digest"
install -m 0644 "$_native_dir/manifest.json" "$SBOM_DIR/llamacpp-native-build.json"

log "Pruning build-stage images from ${STORE}"
while read -r _img; do
    [[ "$_img" == "$_sunshine_image" || "$_img" == "$_login_db_image" || "$_img" == "$_node_image" || "$_img" == "$_forge_image" || "$_img" == "$_native_image" ]] && continue
    case "$_img" in
        localhost/mios-base:latest|localhost/mios-base|localhost/mios-sys:latest|localhost/mios-sys|localhost/mios-cuda:latest|localhost/mios-cuda|localhost/mios-piper:latest|localhost/mios-piper|"<none>:<none>") continue ;;
    esac
    CONTAINERS_STORAGE_CONF="$CONF" _podman_local rmi -f "$_img" >/dev/null 2>&1 || true
done < <(CONTAINERS_STORAGE_CONF="$CONF" _podman_local images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | sort -u)
CONTAINERS_STORAGE_CONF="$CONF" _podman_local image prune -f >/dev/null 2>&1 || true

log "Consolidated shared base images built successfully"
