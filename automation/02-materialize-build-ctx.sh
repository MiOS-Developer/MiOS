#!/bin/bash
# MIOS_APPLY_CLASS=bake-only
# AI-hint: Gated build context materializer. Runs materialize-build-ctx.py if build_catalog_authoritative is true.
# AI-related: /usr/libexec/mios/materialize-build-ctx.py
set -euo pipefail
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
source "${SCRIPT_DIR}/lib/packages.sh"

# --pin-base: build-host step. Resolve [image].base to a digest, verify it is a
# cosign-signed image from an allowed registry namespace, record the digest row
# in bound-images.tsv and print BASE_IMAGE=<repo>@<digest> for the build. With
# [image].base_pin=false (or no digest) it prints the tag: the :latest fallback.
# Env: MIOS_SKOPEO / MIOS_COSIGN (tool overrides), MIOS_PIN_SBOM_DIR (tsv dir),
# MIOS_BASE_POLICY_OUT (where the containers policy for `--signature-policy` goes).
_image_key() {
    awk -v k="$2" '/^\[/ {in_s = ($0 == "[image]")} in_s && $1 == k && $2 == "=" {
        v = $0; sub(/^[^=]*=[[:space:]]*/, "", v); sub(/[[:space:]]+#.*$/, "", v)
        gsub(/^"|"$/, "", v); print v; exit }' "$1"
}
mios_pin_base() {
    local toml="$1" base pin ns key tsv digest repo ref policy
    base="$(_image_key "$toml" base)"
    [[ -n "$base" ]] || { echo "[MISSING] [image].base" >&2; return 1; }
    pin="$(_image_key "$toml" base_pin)"
    if [[ "${pin:-true}" != "true" ]]; then echo "BASE_IMAGE=${base}"; return 0; fi
    ns="$(_image_key "$toml" base_allowed_namespace)"; ns="${ns:-ghcr.io/ublue-os}"
    key="$(_image_key "$toml" base_cosign_key)"
    if [[ "$base" != "$ns"/* ]]; then
        echo "[REJECT] base image ${base} is outside the allowed namespace ${ns}" >&2; return 1
    fi
    repo="${base%@*}"; repo="${repo%:*}"
    if [[ "$base" == *@sha256:* ]]; then digest="${base##*@}"
    else
        digest="$("${MIOS_SKOPEO:-skopeo}" inspect --format '{{.Digest}}' "docker://${base}")" || return 1
    fi
    [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "[REJECT] unusable digest '${digest}'" >&2; return 1; }
    ref="${repo}@${digest}"
    [[ -n "$key" ]] || { echo "[REJECT] [image].base_cosign_key unset: cannot verify ${ref}" >&2; return 1; }
    "${MIOS_COSIGN:-cosign}" verify --key "$key" "$ref" >/dev/null \
        || { echo "[REJECT] ${ref} has no valid signature for ${key}" >&2; return 1; }
    policy="${MIOS_BASE_POLICY_OUT:-}"
    if [[ -n "$policy" ]]; then
        printf '{"default":[{"type":"reject"}],"transports":{"docker":{"%s":[{"type":"sigstoreSigned","keyPath":"%s","signedIdentity":{"type":"matchRepository"}}]}}}\n' \
            "$ns" "$key" > "$policy"
    fi
    tsv="${MIOS_PIN_SBOM_DIR:-$(dirname "${BASH_SOURCE[0]}")/../usr/share/mios/artifacts/sbom}/bound-images.tsv"
    if [[ -f "$tsv" ]]; then
        { awk -F'\t' -v r="$repo" 'index($1, r ":") != 1 && $1 != r' "$tsv"
          printf '%s\t%s\tbase\t1.0\n' "$ref" "$digest"; } > "${tsv}.new" && mv "${tsv}.new" "$tsv"
    fi
    echo "BASE_IMAGE=${ref}"
}
if [[ "${1:-}" == "--pin-base" ]]; then
    mios_pin_base "${2:-$(_resolve_mios_toml)}"
    exit $?
fi

TOML_PATH="$(_resolve_mios_toml || true)"
if [[ -z "$TOML_PATH" ]]; then
    exit 0
fi

AUTH=$(awk '/^[[:space:]]*build_catalog_authoritative[[:space:]]*=/ {
    if ($0 ~ /=[[:space:]]*true/) print "true"
}' "$TOML_PATH" 2>/dev/null)

if [[ "$AUTH" == "true" ]]; then
    export MIOS_BUILD_CTX="${MIOS_BUILD_CTX:-$(dirname "$TOML_PATH")}"
    export TOML_PATH="$TOML_PATH"
    mios_log "Build_catalog_authoritative=true; materialize build-ctx into ${MIOS_BUILD_CTX}"
    _mat_bin="/usr/libexec/mios/materialize-build-ctx.py"
    if [[ ! -x "$_mat_bin" && -f "${SCRIPT_DIR}/../usr/libexec/mios/materialize-build-ctx.py" ]]; then
        _mat_bin="${SCRIPT_DIR}/../usr/libexec/mios/materialize-build-ctx.py"
    fi
    if python3 "$_mat_bin"; then
        mios_ok "Materialized to ${MIOS_BUILD_CTX}"
    else
        mios_warn "Materialization failed; falling back to TOML"
    fi
fi
