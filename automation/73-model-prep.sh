#!/usr/bin/env bash
# MIOS_APPLY_CLASS=universal
# AI-hint: MiOS AI model-weight bake for BOTH local /v1 lanes -- llama.cpp GGUFs and the vLLM snapshot.
# AI-doc: usr/share/doc/mios/manual/automation.md

# AI-hint: Bakes GGUF weights into /usr/share/mios/llamacpp/models based on MIOS_LLAMACPP_BAKE_MODELS config to enable the offline mios-llm-light lane; agents use this to ens...
# AI-doc: usr/share/doc/mios/manual/automation.md
set -euo pipefail
# shellcheck source=usr/lib/mios/log.sh
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

source "$(dirname "$0")/lib/common.sh" 2>/dev/null || {
    mios_warn "Lib/common.sh unavailable"
    exit 0
}

# A live host already serves from its seed directories: usually links to the stores in /var/lib/mios.
# Keep them. A missing model is added to the store a link names, and nothing present is removed.
_live="${MIOS_LIVE_APPLY:-0}"
_keep_live_seed() { [[ "$_live" == 1 && ( -e "$SEED_DIR" || -L "$SEED_DIR" ) ]]; }
_follow_live_link() { [[ "$_live" != 1 || ! -L "$SEED_DIR" ]] || SEED_DIR="$(readlink -m -- "$SEED_DIR")"; }

SPEC="${MIOS_LLAMACPP_BAKE_MODELS:-}"
SEED_DIR="${MIOS_LLAMACPP_MODELS_DIR:?SSOT models directory unresolved}"
install -d -m 0755 "$(dirname "$SEED_DIR")"

if [[ -z "$SPEC" ]]; then
    mios_log "MIOS_LLAMACPP_BAKE_MODELS empty"
    _keep_live_seed && exit 0
    rm -rf "$SEED_DIR" 2>/dev/null || true
    ln -sf /var/lib/mios/llamacpp/models "$SEED_DIR"
    exit 0
fi

_follow_live_link
if [[ -L "$SEED_DIR" ]]; then
    rm -f "$SEED_DIR"
fi
[[ -d "$SEED_DIR" ]] || install -d -m 0755 "$SEED_DIR"
# The lane starts only with .ready, so a failed download must not take it from a working host.
[[ "$_live" == 1 ]] || rm -f "${SEED_DIR}/.ready"

baked=0
requested=0
IFS=',' read -ra _entries <<< "$SPEC"
for entry in "${_entries[@]}"; do
    entry="$(printf '%s' "$entry" | tr -d '[:space:]')"
    [[ -z "$entry" ]] && continue
    requested=$((requested + 1))
    dest="${entry%%=*}"
    rest="${entry#*=}"
    repo="${rest%%:*}"
    file="${rest#*:}"
    if [[ -z "$dest" || -z "$repo" || -z "$file" || "$dest" == "$entry" || "$repo" == "$rest" ]]; then
        mios_warn "Malformed entry '${entry}'"
        continue
    fi
    if [[ -s "${SEED_DIR}/${dest}" ]]; then
        mios_skip "${dest} already present"
        baked=$((baked + 1))
        continue
    fi
    # fetch-verify: resolve main to its commit once and fetch that revision, so two builds read the same bytes.
    _rev="$(curl -fsI --retry 3 "https://huggingface.co/${repo}/resolve/main/${file}" 2>/dev/null | tr -d '\r' | awk 'tolower($1)=="x-repo-commit:"{print $2; exit}')" || _rev=""
    [[ "$_rev" =~ ^[0-9a-f]{40}$ ]] || _rev=main
    _url="https://huggingface.co/${repo}/resolve/${_rev}/${file}"
    _vendored="/usr/share/mios/vendored/models/${dest}"
    if if [[ -f "$_vendored" ]]; then
            mios_log "Found offline vendored model ${dest}, using it"
            cp "$_vendored" "${SEED_DIR}/${dest}.part"
        else
            curl -fL -C - --retry 3 --max-time 1800 -o "${SEED_DIR}/${dest}.part" "$_url"
        fi && [[ -s "${SEED_DIR}/${dest}.part" ]]; then
        if [[ "$_live" == 1 ]]; then
            # The store belongs to the inference user and carries its own SELinux label.
            chown --reference="$SEED_DIR" -- "${SEED_DIR}/${dest}.part"
            chmod 0640 -- "${SEED_DIR}/${dest}.part"
        fi
        mv -f "${SEED_DIR}/${dest}.part" "${SEED_DIR}/${dest}"
        [[ "$_live" != 1 ]] || ! command -v restorecon >/dev/null || restorecon "${SEED_DIR}/${dest}"
        baked=$((baked + 1))
        mios_ok "Baked ${repo}:${file} -> ${dest}"

        sbom_dir="/usr/share/mios/artifacts/sbom"
        mkdir -p "$sbom_dir"
        sha=""
        if command -v sha256sum >/dev/null 2>&1; then
            sha="$(sha256sum "${SEED_DIR}/${dest}" | awk '{print $1}')"
        fi
        printf '%s\t%s\t%s\t%s\t%s\n' "$dest" "gguf" "$repo" "$file" "${sha:-unknown}" >> "${sbom_dir}/models.tsv"
        if command -v miosd >/dev/null 2>&1 && miosd fetch-verify --help >/dev/null 2>&1; then
            _want="$(printf '%s' "${MIOS_BUILD_MODEL_SHA256:-}" | tr ',' '\n' | awk -F= -v d="$dest" '$1==d{print $2}')"
            miosd fetch-verify file --name "$dest" --url "$_url" --rev "$_rev" --path "${SEED_DIR}/${dest}" --expect "$_want" --sbom "${sbom_dir}/fetch-refs.tsv" || exit 1
        else
            printf '%s\t%s\t%s\t%s\t%s\n' "$dest" http "$_url" "$_rev" "${sha:-unknown}" >> "${sbom_dir}/fetch-refs.tsv"
            # A recorded checksum (MIOS_BUILD_MODEL_SHA256="dest=sha,...") fails closed on mismatch.
            _want="$(printf '%s' "${MIOS_BUILD_MODEL_SHA256:-}" | tr ',' '\n' | awk -F= -v d="$dest" '$1==d{print $2}')"
            if [[ -n "$_want" && "$_want" != "$sha" ]]; then
                rm -f -- "${SEED_DIR}/${dest}"
                mios_err "fetch-verify: ${dest} sha256 ${sha} != recorded ${_want}"
                exit 1
            fi
        fi
    else
        rm -f "${SEED_DIR}/${dest}.part" 2>/dev/null || true
        mios_warn "Download failed for ${repo}:${file}"
    fi
done

if [[ "$requested" -gt 0 && "$baked" -eq "$requested" ]]; then
    : > "${SEED_DIR}/.ready"   # the quadlet's ConditionPathExists gate -> lane eligible
    seed_size="$(du -sh "$SEED_DIR" 2>/dev/null | awk '{print $1}')"
    mios_ok "Baked ${baked} GGUF -> ${SEED_DIR} (${seed_size:-?}); .ready set"
else
    mios_err "Incomplete GGUF bake: ${baked}/${requested}; required model files missing, .ready withheld"
    exit 1
fi

# AI-hint: Bakes vLLM model weights into the image at /usr/share/mios/vllm/model if MIOS_SGLANG_BAKE_MODEL is set, enabling offline serving via the mios-llm-heavy Quadlet (vLLM or SGLang per [ai].heavy_engine) for air-gapped environments.
# AI-related: /usr/share/mios/vllm/model, mios-llm-heavy, mios-grounding, mios-llm-heavy.container

MODEL="${MIOS_SGLANG_BAKE_MODEL:-}"
# The GGUF fleet above also owns the llama.cpp heavy engines ("auto" among them).
# Only the vLLM and SGLang engines bake the alternative HF snapshot.
case "${MIOS_AI_HEAVY_ENGINE:-}" in
    vllm|sglang) ;;
    *) MODEL="" ;;
esac
SEED_DIR="/usr/share/mios/vllm/model"
install -d -m 0755 "$(dirname "$SEED_DIR")"

if [[ -z "$MODEL" ]]; then
    # Decision (ADR-0016 D7): the heavy-lane HF snapshot is OPT-IN. It is baked only when the
    # operator selects a vllm|sglang heavy engine AND names a model; otherwise the image ships
    # without it and the lane's first start fetches it (needs egress, or `cat provision`).
    mios_log "heavy-lane weights not baked (opt-in: engine='${MIOS_AI_HEAVY_ENGINE:-unset}' model='${MIOS_SGLANG_BAKE_MODEL:-}'); first start of the heavy lane needs egress or cat provision"
    if ! _keep_live_seed; then
        rm -rf "$SEED_DIR" 2>/dev/null || true
        ln -sf /var/lib/mios/vllm/model "$SEED_DIR"
    fi
else

_follow_live_link
if [[ -L "$SEED_DIR" ]]; then
    rm -f "$SEED_DIR"
fi
if [[ -d "$SEED_DIR" ]] && [[ -n "$(ls -A "$SEED_DIR" 2>/dev/null)" ]]; then
    mios_skip "seed already present at ${SEED_DIR}"
    exit 0
fi

install -d -m 0755 "$SEED_DIR"

if ! python3 - "$MODEL" "$SEED_DIR" <<'PY'
import sys, os
os.makedirs("/usr/local/lib", exist_ok=True)
try:
    from huggingface_hub import snapshot_download
except Exception:
    import subprocess
    os.makedirs("/tmp/hf_hub", exist_ok=True)
    subprocess.run([sys.executable, "-m", "pip", "install", "-q", "--target", "/tmp/hf_hub",
                    "huggingface_hub"], check=False)
    sys.path.insert(0, "/tmp/hf_hub")
    import importlib
    importlib.invalidate_caches()
    from huggingface_hub import snapshot_download
model, dest = sys.argv[1], sys.argv[2]
snapshot_download(repo_id=model, local_dir=dest,
                  ignore_patterns=["*.pth", "original/*", "*.gguf"])
print(f"baked {model} -> {dest}")
PY
then
    mios_warn "Download failed"
    exit 1
fi

sbom_dir="/usr/share/mios/artifacts/sbom"
mkdir -p "$sbom_dir"
sbom_file="${sbom_dir}/models.tsv"
if [[ -d "$SEED_DIR" ]]; then
    find "$SEED_DIR" -type f | while read -r filepath; do
        relpath="${filepath#$SEED_DIR/}"
        sha=""
        if command -v sha256sum >/dev/null 2>&1; then
            sha="$(sha256sum "$filepath" | awk '{print $1}')"
        fi
        printf '%s\t%s\t%s\t%s\t%s\n' "$relpath" "safetensors" "$MODEL" "$relpath" "${sha:-unknown}" >> "$sbom_file"
    done
fi

seed_size="$(du -sh "$SEED_DIR" 2>/dev/null | awk '{print $1}')"
mios_ok "Baked ${MODEL} -> ${SEED_DIR} (${seed_size:-?})"
fi
exit 0
