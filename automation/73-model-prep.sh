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

# resolve main to its commit once, so every file of a model comes from one revision.
_hf_rev() {
    local rev
    rev="$(curl -fsI --retry 3 "https://huggingface.co/$1/resolve/main/$2" 2>/dev/null | tr -d '\r' | awk 'tolower($1)=="x-repo-commit:"{print $2; exit}')" || rev=""
    [[ "$rev" =~ ^[0-9a-f]{40}$ ]] || rev=main
    printf '%s\n' "$rev"
}

# The image redistributes the weights it bakes. A licence SPDX has no id for (a LicenseRef- name in
# [llamacpp.gguf."<file>"].licence) must travel with them, so ship the LICENSE of the same revision.
_bake_licence() {
    local dest="$1" repo="$2" rev="$3" out="/usr/share/licenses/${1%.gguf}/LICENSE"
    local vendored="/usr/share/mios/vendored/models/${dest}.LICENSE"
    [[ ! -s "$out" ]] || return 0
    install -d -m 0755 "${out%/*}" || return 1
    if [[ -s "$vendored" ]]; then
        cp -- "$vendored" "${out}.part" || return 1
    else
        curl -fsSL --retry 3 --max-time 120 -o "${out}.part" "https://huggingface.co/${repo}/resolve/${rev}/LICENSE" \
            || { rm -f -- "${out}.part"; return 1; }
    fi
    [[ -s "${out}.part" ]] || { rm -f -- "${out}.part"; return 1; }
    chmod 0644 -- "${out}.part" && mv -f -- "${out}.part" "$out" || return 1
    mios_ok "Licence of ${dest} -> ${out}"
}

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
    _rev=""
    _licence_key="MIOS_LLAMACPP_GGUF_$(printf '%s' "$dest" | tr 'a-z' 'A-Z' | tr -c 'A-Z0-9' '_')_LICENCE"
    _licence="${!_licence_key:-}"
    if [[ -z "$_licence" ]]; then
        mios_warn "${dest} has no licence in [llamacpp.gguf]; no licence text is shipped for it"
    elif [[ "$_licence" == LicenseRef-* ]]; then
        _rev="$(_hf_rev "$repo" "$file")"
        if ! _bake_licence "$dest" "$repo" "$_rev"; then
            # A live host serves its own copy; only the image hands the weights on.
            if [[ "$_live" == 1 ]]; then
                mios_warn "No LICENSE for ${dest} (${_licence}) from ${repo}"
            else
                mios_err "${dest} is under ${_licence} and ${repo} gave no LICENSE; refusing to bake it without one (supply /usr/share/mios/vendored/models/${dest}.LICENSE)"
                exit 1
            fi
        fi
    fi
    if [[ -s "${SEED_DIR}/${dest}" ]]; then
        mios_skip "${dest} already present"
        baked=$((baked + 1))
        continue
    fi
    # fetch-verify: fetch the resolved revision, so the recorded commit names these bytes.
    [[ -n "$_rev" ]] || _rev="$(_hf_rev "$repo" "$file")"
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

# HF_TOKEN reaches curl through a file, never the process list.
_hf_get() { curl -fL --globoff --retry 3 --max-time 1800 -H @<(printf %s "${HF_TOKEN:+Authorization: Bearer $HF_TOKEN}") "$@"; }
# Every file of one commit of a hub repository, without the weight formats this lane does not load.
_hf_snapshot() {
    local repo="$1" dest="$2" hub="${HF_ENDPOINT:-https://huggingface.co}" get="${MIOS_TOML_GET:-/usr/bin/mios-toml-get}"
    local api rev files path sha url
    api="$(_hf_get "$hub/api/models/$repo/revision/main?blobs=true")" &&
        rev="$("$get" --from - --value sha <<<"$api")" &&
        files="$("$get" --from - --rows siblings rfilename 'lfs.sha256?' <<<"$api")" && [[ -n "$files" ]] || return 1
    while IFS=$'\t' read -r path sha; do
        case "$path" in
            *.pth | original/* | *.gguf) continue ;;
            /* | ../* | */../*) return 1 ;;
        esac
        url="$(sed 's/%/%25/g; s/ /%20/g; s/?/%3F/g; s/#/%23/g' <<<"$path")"
        mkdir -p -- "$(dirname -- "$dest/$path")" && _hf_get -o "$dest/$path" "$hub/$repo/resolve/$rev/$url" || return 1
        [[ -z "$sha" ]] || sha256sum --check --quiet <<<"$sha  $dest/$path" || return 1
    done <<<"$files"
    echo "baked $repo -> $dest"
}
if ! _hf_snapshot "$MODEL" "$SEED_DIR"; then
    # What is left here would pass for a finished seed on the next run.
    find "$SEED_DIR" -mindepth 1 -delete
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
