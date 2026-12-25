#!/usr/bin/env bash
# AI-hint: bash layered mios.toml dotfile. AI-related: /etc/mios/install.env, /etc/mios/mios.toml, /usr/share/mios/mios.toml, /usr/lib/mios/userenv.sh, ...
# AI-doc: usr/share/doc/mios/manual/mios.md
set -euo pipefail

_CALLER_ROOT="${MIOS_ROOT:-}"
_CALLER_TOML="${MIOS_TOML:-}"
_read_security_array() {
    local _sec="$1" _toml="${_CALLER_ROOT}/usr/share/mios/mios.toml"
    [[ -r "$_toml" ]] || _toml="${MIOS_TOML_VENDOR:-/usr/share/mios/mios.toml}"
    [[ -r "$_toml" ]] || _toml="$(dirname "${BASH_SOURCE[0]}")/../../usr/share/mios/mios.toml"
    [[ -r "$_toml" ]] || return 0
    awk -v sec="$_sec" '/^\[/ { _in = (index($0, "[security." sec "]") == 1); next }
        _in { while (match($0, /"MIOS_[A-Z0-9_]*"/)) {
            print substr($0, RSTART + 1, RLENGTH - 2)
            $0 = substr($0, RSTART + RLENGTH)
        } }' "$_toml"
}

DRY_RUN=0
SHOW_SOURCE=0
VERIFY_FILE=""
_want_verify=0
for arg in "$@"; do
    if [[ "$_want_verify" -eq 1 ]]; then VERIFY_FILE="$arg"; _want_verify=0; continue; fi
    case "$arg" in
        --verify)      _want_verify=1 ;;
        --dry-run)     DRY_RUN=1 ;;
        --show-source) SHOW_SOURCE=1 ;;
        --secret-keys) _read_security_array "secret_keys"; exit 0 ;;
        -h|--help)
            sed -n '2,/^set -euo/p' "$0" | sed -n '/^# /p' | sed 's/^# //'
            exit 0
            ;;
        *) printf 'mios-sync-env: unknown arg %q (try --help)\n' "$arg" >&2; exit 2 ;;
    esac
done

if [[ "$_want_verify" -eq 1 || ( -n "$VERIFY_FILE" && ! -r "$VERIFY_FILE" ) ]]; then
    echo "mios-sync-env: --verify needs a readable install.env path" >&2; exit 2
fi

OUT=/etc/mios/install.env

RESOLVER="${_CALLER_ROOT}/usr/lib/mios/userenv.sh"
if [[ ! -r "$RESOLVER" ]]; then
    echo "Mios-sync-env: resolver $RESOLVER not found" >&2
    exit 1
fi
# shellcheck disable=SC1090  # resolver path is a variable by design (vendor/host/user cascade)
. "$RESOLVER"

USE_RUST_INSTALL_ENV=1
case "${MIOS_MIGRATION_USE_RUST_RESOLVER_INSTALL_ENV:-true}" in
    false|0) USE_RUST_INSTALL_ENV=0 ;;
esac
NATIVE_RESOLVER="${MIOS_RESOLVER_BIN:-}"
if [[ -z "$NATIVE_RESOLVER" ]]; then
    command -v mios-resolver >/dev/null 2>&1 && NATIVE_RESOLVER="$(command -v mios-resolver)"
fi
if [[ -z "$NATIVE_RESOLVER" && -x "${_CALLER_ROOT}/usr/libexec/mios/mios-resolver" ]]; then
    NATIVE_RESOLVER="${_CALLER_ROOT}/usr/libexec/mios/mios-resolver"
fi
if [[ "$USE_RUST_INSTALL_ENV" -eq 1 && ( -z "$NATIVE_RESOLVER" || ! -x "$NATIVE_RESOLVER" ) ]]; then
    echo "Mios-sync-env: Rust install.env resolver is enabled but mios-resolver is unavailable" >&2
    exit 1
fi

_ENV_UNSAFE='[[:space:]"'"'"'$`#]'
_NATIVE_BARE_VALUE='[][[:alnum:]_./,:+=%@~-]*'

# One bare-value rule for all three parsers (systemd EnvironmentFile=, bash
# source, podman --env-file). `~` is bare only where bash source cannot
# tilde-expand it: never first in the value and never right after `:` or `=`.
_is_bare() {
    local _v="$1"
    [[ "$_v" =~ ^${_NATIVE_BARE_VALUE}$ ]] || return 1
    [[ "$_v" == "~"* || "$_v" == *":~"* || "$_v" == *"=~"* ]] && return 1
    return 0
}

# Law 10 declares install.env bare KEY=value. Keys that legitimately cannot be bare
# are declared in SSOT [security.non_bare_env]; anything else is fatal (task_997).
_NON_BARE_OK=",$(_read_security_array "non_bare_env" | tr '\n' ',')"
emit() {
    local _k="$1" _v="$2"
    if [[ "$_v" =~ $_ENV_UNSAFE ]]; then
        if [[ "$_NON_BARE_OK" == *",${_k},"* ]]; then
            printf 'mios-sync-env: skip %s (declared in [security.non_bare_env])\n' "$_k" >&2
            return 0
        fi
        printf 'mios-sync-env: ERROR %s is unsafe for a bare env file and is NOT declared in [security.non_bare_env] -- declare it with a reason, or make the value bare\n' "$_k" >&2
        return 1
    fi
    printf '%s=%s\n' "$_k" "$_v"
}

# The native emitter walks the merged export map; the legacy writer below is
# an explicit bridge-key projection. Safe native-only MIOS_ keys are intentional
# and stay in install.env. Native rows use a data-only key/value grammar and are
# never sourced for validation; unsafe declared non-bare values are skipped,
# undeclared unsafe values fail, and [security.secret_keys] fail closed.
generate_rust_env() {
    local _line _key _value _required_key _secrets
    # Read once: the resolver emits thousands of keys, and each read parses all of mios.toml.
    _secrets=",$(_read_security_array "secret_keys" | tr '\n' ',')"
    local -a _required_keys=(
        MIOS_IDENTITY_USERNAME MIOS_IDENTITY_HOSTNAME
        MIOS_AI_ENDPOINT MIOS_AI_MODEL MIOS_AI_EMBED_MODEL
    )
    local -A _seen_keys=()
    local _raw
    if [[ -n "$_CALLER_ROOT" ]]; then
        # userenv.sh exported the installed MIOS_TOML, which would win over --root.
        _raw="$(MIOS_TOML="${_CALLER_TOML:-$_CALLER_ROOT/usr/share/mios/mios.toml}" \
            "$NATIVE_RESOLVER" --emit=install-env --root "$_CALLER_ROOT")" || return
    else
        _raw="$("$NATIVE_RESOLVER" --emit=install-env)" || return
    fi
    if [[ -z "$_raw" ]]; then
        printf 'Mios-sync-env: ERROR native resolver emitted no install.env assignments\n' >&2
        return 1
    fi
    while IFS= read -r _line; do
        [[ -z "$_line" || "$_line" == \#* ]] && continue
        if [[ "$_line" != *=* ]]; then
            printf 'Mios-sync-env: ERROR native resolver emitted a malformed install.env line\n' >&2
            return 1
        fi
        _key="${_line%%=*}"
        _value="${_line#*=}"
        if [[ ! "$_key" =~ ^MIOS_[A-Z0-9_]+$ ]]; then
            printf 'Mios-sync-env: ERROR native resolver emitted a key outside the MIOS_ bridge namespace\n' >&2
            return 1
        fi
        for _required_key in "${_required_keys[@]}"; do
            if [[ "$_key" == "$_required_key" ]] && { [[ -z "$_value" ]] || ! _is_bare "$_value"; }; then
                printf 'Mios-sync-env: ERROR required bridge key %s needs a nonempty bare value\n' "$_key" >&2
                return 1
            fi
        done
        if [[ "$_secrets" == *",${_key},"* ]]; then
            printf 'Mios-sync-env: ERROR native resolver emitted a secret key (%s); output withheld\n' "$_key" >&2
            return 1
        fi
        if ! _is_bare "$_value"; then
            if [[ "$_NON_BARE_OK" == *",${_key},"* ]]; then
                printf 'mios-sync-env: skip %s (declared in [security.non_bare_env])\n' "$_key" >&2
                continue
            fi
            printf 'Mios-sync-env: ERROR native resolver emitted a non-bare value for %s\n' "$_key" >&2
            return 1
        fi
        emit "$_key" "$_value" || return
        _seen_keys["$_key"]=1
    done <<< "$_raw"
    for _required_key in "${_required_keys[@]}"; do
        if [[ -z "${_seen_keys[$_required_key]:-}" ]]; then
            printf 'Mios-sync-env: ERROR native resolver omitted required bridge key %s\n' "$_required_key" >&2
            return 1
        fi
    done
}

generate_selected_env() {
    if [[ "$USE_RUST_INSTALL_ENV" -eq 1 ]]; then
        generate_rust_env
    else
        generate_env
    fi
}

generate_env() {
    local _ai_backend=""
    cat <<EOF
# secrets are NOT here -- see [security.secret_keys]
EOF
    for layer in \
        "${HOME}/.config/mios/mios.toml" \
        "/etc/mios/mios.toml" \
        "/usr/share/mios/mios.toml"
    do
        if [[ -r "$layer" ]]; then
            echo "#   * $layer"
        fi
    done
    echo ""

    emit MIOS_IDENTITY_USERNAME "${MIOS_IDENTITY_USERNAME:-mios}"
    emit MIOS_IDENTITY_HOSTNAME "${MIOS_IDENTITY_HOSTNAME:-mios}"
    [[ -n "${MIOS_USER_FULLNAME:-}" ]] && emit MIOS_USER_FULLNAME "${MIOS_USER_FULLNAME}"
    [[ -n "${MIOS_IDENTITY_GROUPS:-}" ]]   && emit MIOS_IDENTITY_GROUPS "${MIOS_IDENTITY_GROUPS}"
    # The operator password is never projected here ([security.secret_keys]): it lives in the
    # operator's user tier (mios.html) and reaches each surface through mios-credential apply.

    emit MIOS_AI_ENDPOINT "${MIOS_AI_ENDPOINT:-http://localhost:${MIOS_PORTS_AGENT_PIPE:-8700}/v1}"
    emit MIOS_AI_MODEL "${MIOS_AI_MODEL:-granite4.1:8b}"
    emit MIOS_AI_EMBED_MODEL "${MIOS_AI_EMBED_MODEL:-nomic-embed-text}"
    _ai_backend="${MIOS_AI_BACKEND:-${MIOS_HERMES_BACKEND_URL:-}}"
    _ai_backend="${_ai_backend%/v1}"
    [[ -n "$_ai_backend" ]] && emit MIOS_AI_BACKEND "${_ai_backend}"

    [[ -n "${MIOS_LLAMACPP_ENABLE:-}" ]]      && emit MIOS_LLAMACPP_ENABLE "${MIOS_LLAMACPP_ENABLE}"
    [[ -n "${MIOS_LLAMACPP_SLOT_DIR:-}" ]]    && emit MIOS_LLAMACPP_SLOT_DIR "${MIOS_LLAMACPP_SLOT_DIR}"
    [[ -n "${MIOS_LLAMACPP_MODELS_DIR:-}" ]]  && emit MIOS_LLAMACPP_MODELS_DIR "${MIOS_LLAMACPP_MODELS_DIR}"
    [[ -n "${MIOS_LLAMACPP_CONFIG:-}" ]]      && emit MIOS_LLAMACPP_CONFIG "${MIOS_LLAMACPP_CONFIG}"
    [[ -n "${MIOS_LLAMACPP_BAKE_MODELS:-}" ]] && emit MIOS_LLAMACPP_BAKE_MODELS "${MIOS_LLAMACPP_BAKE_MODELS}"
    [[ -n "${MIOS_SGLANG_BAKE_MODEL:-}" ]]    && emit MIOS_SGLANG_BAKE_MODEL "${MIOS_SGLANG_BAKE_MODEL}"

    [[ -n "${MIOS_CONVERGE_GATEWAY_MODE:-}" ]]                  && emit MIOS_CONVERGE_GATEWAY_MODE "${MIOS_CONVERGE_GATEWAY_MODE}"
    [[ -n "${MIOS_CONVERGE_GATEWAY_QUEUE_MAXSIZE:-}" ]]         && emit MIOS_CONVERGE_GATEWAY_QUEUE_MAXSIZE "${MIOS_CONVERGE_GATEWAY_QUEUE_MAXSIZE}"
    [[ -n "${MIOS_CONVERGE_GATEWAY_WORKER_CONCURRENCY:-}" ]]    && emit MIOS_CONVERGE_GATEWAY_WORKER_CONCURRENCY "${MIOS_CONVERGE_GATEWAY_WORKER_CONCURRENCY}"
    [[ -n "${MIOS_CONVERGE_INFERENCE_VLLM_LORA_ADAPTERS_DIR:-}" ]] && emit MIOS_CONVERGE_INFERENCE_VLLM_LORA_ADAPTERS_DIR "${MIOS_CONVERGE_INFERENCE_VLLM_LORA_ADAPTERS_DIR}"
    [[ -n "${MIOS_CONVERGE_INFERENCE_VLLM_ALLOW_RUNTIME_LORA:-}" ]] && emit MIOS_CONVERGE_INFERENCE_VLLM_ALLOW_RUNTIME_LORA "${MIOS_CONVERGE_INFERENCE_VLLM_ALLOW_RUNTIME_LORA}"
    [[ -n "${MIOS_CONVERGE_INFERENCE_LLAMA_CACHE_REUSE_TOKENS:-}" ]] && emit MIOS_CONVERGE_INFERENCE_LLAMA_CACHE_REUSE_TOKENS "${MIOS_CONVERGE_INFERENCE_LLAMA_CACHE_REUSE_TOKENS}"
    [[ -n "${MIOS_CONVERGE_INFERENCE_LLAMA_PARALLEL_SLOTS:-}" ]] && emit MIOS_CONVERGE_INFERENCE_LLAMA_PARALLEL_SLOTS "${MIOS_CONVERGE_INFERENCE_LLAMA_PARALLEL_SLOTS}"
    [[ -n "${MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE:-}" ]]      && emit MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE "${MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE}"
    [[ -n "${MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR:-}" ]]         && emit MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR "${MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR}"
    [[ -n "${MIOS_CONVERGE_MEMORY_COLD_EVICT_ENABLE:-}" ]]      && emit MIOS_CONVERGE_MEMORY_COLD_EVICT_ENABLE "${MIOS_CONVERGE_MEMORY_COLD_EVICT_ENABLE}"
    [[ -n "${MIOS_CONVERGE_MEMORY_COLD_STORAGE_DIR:-}" ]]       && emit MIOS_CONVERGE_MEMORY_COLD_STORAGE_DIR "${MIOS_CONVERGE_MEMORY_COLD_STORAGE_DIR}"
    [[ -n "${MIOS_CONVERGE_MEMORY_COLD_RETENTION_DAYS:-}" ]]    && emit MIOS_CONVERGE_MEMORY_COLD_RETENTION_DAYS "${MIOS_CONVERGE_MEMORY_COLD_RETENTION_DAYS}"
    [[ -n "${MIOS_CONVERGE_MEMORY_COLD_ZSTD_LEVEL:-}" ]]        && emit MIOS_CONVERGE_MEMORY_COLD_ZSTD_LEVEL "${MIOS_CONVERGE_MEMORY_COLD_ZSTD_LEVEL}"
    [[ -n "${MIOS_CONVERGE_IMAGE_DISTROLESS_ENABLE:-}" ]]       && emit MIOS_CONVERGE_IMAGE_DISTROLESS_ENABLE "${MIOS_CONVERGE_IMAGE_DISTROLESS_ENABLE}"
    [[ -n "${MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE:-}" ]]          && emit MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE "${MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE}"
    [[ -n "${MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE:-}" ]]         && emit MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE "${MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE}"

    [[ -n "${MIOS_VERITY_ANTIFAB_ENABLE:-}" ]] && emit MIOS_VERITY_ANTIFAB_ENABLE "${MIOS_VERITY_ANTIFAB_ENABLE}"
    [[ -n "${MIOS_VERITY_ANTIFAB_MIN_ENTITIES:-}" ]] && emit MIOS_VERITY_ANTIFAB_MIN_ENTITIES "${MIOS_VERITY_ANTIFAB_MIN_ENTITIES}"
    [[ -n "${MIOS_VERITY_ANTIFAB_GROUND_MIN:-}" ]] && emit MIOS_VERITY_ANTIFAB_GROUND_MIN "${MIOS_VERITY_ANTIFAB_GROUND_MIN}"

    for _fk in MIOS_FRONTIER_ORCH_ENGINE MIOS_FRONTIER_ORCH_MODEL MIOS_FRONTIER_ORCH_EFFORT \
               MIOS_FRONTIER_LANE_A_ENGINE MIOS_FRONTIER_LANE_A_MODEL MIOS_FRONTIER_LANE_A_EFFORT MIOS_FRONTIER_LANE_A_ROLE \
               MIOS_FRONTIER_LANE_B_ENGINE MIOS_FRONTIER_LANE_B_MODEL MIOS_FRONTIER_LANE_B_EFFORT MIOS_FRONTIER_LANE_B_ROLE \
               MIOS_FRONTIER_LANE_B_FALLBACK_ENGINE MIOS_FRONTIER_LANE_B_FALLBACK_MODEL MIOS_FRONTIER_LANE_B_FALLBACK_EFFORT MIOS_FRONTIER_LANE_B_PREFER_FALLBACK \
               MIOS_FRONTIER_CLAUDE_EFFORT_FLAG MIOS_A2O_AGY_EFFORT_FLAG MIOS_A2O_GEMINI_EFFORT_FLAG \
               MIOS_FRONTIER_STREAM_TO_REASONING MIOS_FRONTIER_STREAM_PATH; do
        _fv="${!_fk:-}"
        if [[ -n "$_fv" ]]; then emit ${_fk} "${_fv}"; fi
    done

    [[ -n "${MIOS_SGLANG_SERVED_NAME:-}" ]] && emit MIOS_SGLANG_SERVED_NAME "${MIOS_SGLANG_SERVED_NAME}"
    [[ -n "${MIOS_VLLM_SERVED_NAME:-}" ]]   && emit MIOS_VLLM_SERVED_NAME "${MIOS_VLLM_SERVED_NAME}"
    # ONE heavy lane: either engine ([ai].heavy_engine) serves it on llm_heavy.
    [[ -n "${MIOS_PORTS_LLM_HEAVY:-}" ]] && emit MIOS_AI_HEAVY_ENDPOINT "http://localhost:${MIOS_PORTS_LLM_HEAVY}/v1"

    # Host-tier loopback address and the [paths] keys units read (task_3805): the
    # native emitter walks the whole export map; this legacy writer must carry
    # the same keys or a host override reaches the shell but not unit environments.
    for _hk in MIOS_NETWORK_LOOPBACK MIOS_NETWORK_BIND_ALL \
               MIOS_AI_DIR MIOS_AI_SCRATCH_DIR MIOS_AI_MEMORY_DIR MIOS_SHARE_DIR \
               MIOS_SRV_AGENT_SHARE_DIR MIOS_RUN_OPERATOR_TOGGLES \
               MIOS_RUN_CREDENTIAL_INBOX_DIR MIOS_VAR_CREDENTIAL_APPLY_DIR; do
        _hv="${!_hk:-}"
        if [[ -n "$_hv" ]]; then emit "${_hk}" "${_hv}"; fi
    done

    # Every MIOS_PORT_* the resolver produced, enumerated rather than re-typed.
    # The hand-typed list here named 20 of 46; stage 35 writes all of them and
    # this script replaces that whole file at deploy, so 26 vanished -- one the
    # port hermes-dashboard.service reads bare (task_3365). The three legacy
    # *_PORT aliases carry no prefix, so they stay named.
    _port_names="$( { compgen -v MIOS_PORTS_ || true; compgen -v MIOS_PORT_ || true; } | sort -u )"
    for _pk in ${_port_names} MIOS_PORTS_FORGE_HTTP MIOS_PORTS_FORGE_SSH MIOS_PORTS_SEARXNG; do
        _pv="${!_pk:-}"
        # The canonical namespace also carries category documentation and
        # member lists. Only numeric port bindings belong in this projection.
        [[ "$_pk" == MIOS_PORTS_* && ! "$_pv" =~ ^[0-9]+$ ]] && continue
        if [[ -n "$_pv" ]]; then emit "${_pk}" "${_pv}"; fi
    done

    for _tk in MIOS_TTYD_BASH_SHELL MIOS_TTYD_POWERSHELL_SHELL MIOS_TTYD_AUTH_USER MIOS_TTYD_SSL_CERT MIOS_TTYD_SSL_KEY MIOS_TTYD_WRITABLE MIOS_TTYD_MAX_CLIENTS MIOS_TTYD_FONT_SIZE; do
        _tv="${!_tk:-}"
        if [[ -n "$_tv" ]]; then emit ${_tk} "${_tv}"; fi
    done

    [[ -n "${MIOS_IMAGE_NAME:-}" ]]   && emit MIOS_IMAGE_NAME "${MIOS_IMAGE_NAME}"
    [[ -n "${MIOS_IMAGE_REF:-}" ]]    && emit MIOS_IMAGE_REF "${MIOS_IMAGE_REF}"
    [[ -n "${MIOS_BRANCH:-}" ]]       && emit MIOS_BRANCH "${MIOS_BRANCH}"
    [[ -n "${MIOS_BASE_IMAGE:-}" ]]   && emit MIOS_BASE_IMAGE "${MIOS_BASE_IMAGE}"

    [[ -n "${MIOS_FORGE_ADMIN_USER:-}" ]]  && emit MIOS_FORGE_ADMIN_USER "${MIOS_FORGE_ADMIN_USER}"
    [[ -n "${MIOS_FORGE_ADMIN_EMAIL:-}" ]] && emit MIOS_FORGE_ADMIN_EMAIL "${MIOS_FORGE_ADMIN_EMAIL}"

    # MIOS_FORGE_ADMIN_PASSWORD and MIOS_GITHUB_TOKEN live only in
    return 0
}

# Quoting-safety invariant: every non-comment line is MIOS_KEY=<bare value>, so
# none of the three parsers can split, expand or unquote it. Names the key and
# line only; never prints a value.
_install_env_safe() {
    local _f="$1" _n=0 _bad=0 _l _k _v
    while IFS= read -r _l || [[ -n "$_l" ]]; do
        _n=$((_n + 1))
        [[ -z "$_l" || "$_l" == \#* ]] && continue
        _k="${_l%%=*}"; _v="${_l#*=}"
        if [[ "$_l" != *=* || ! "$_k" =~ ^MIOS_[A-Z0-9_]+$ ]] || ! _is_bare "$_v"; then
            printf 'install.env line %s (%s): value is not a bare parser-safe token\n' "$_n" "${_k:0:64}"
            _bad=1
        fi
    done < "$_f"
    return "$_bad"
}

# Parity: FILE must equal the resolver's install-env projection minus the
# documented evictions (secret keys; keys declared in [security.non_bare_env]
# whose value is not bare). Prints key names only.
verify_install_env() {
    local _f="$1" _rc=0 _l _k _v _s _evict
    local -A _want=() _have=()
    local _raw
    _install_env_safe "$_f" || _rc=1
    if [[ -n "$_CALLER_ROOT" ]]; then
        _raw="$("$NATIVE_RESOLVER" --emit=install-env --root "$_CALLER_ROOT")" || return 1
    else
        _raw="$("$NATIVE_RESOLVER" --emit=install-env)" || return 1
    fi
    local _secrets=",$(_read_security_array "secret_keys" | tr '\n' ',')"
    while IFS= read -r _l; do
        [[ -z "$_l" || "$_l" == \#* || "$_l" != *=* ]] && continue
        _k="${_l%%=*}"; _v="${_l#*=}"
        [[ "$_secrets" == *",${_k},"* ]] && continue
        if ! _is_bare "$_v" && [[ "$_NON_BARE_OK" == *",${_k},"* ]]; then continue; fi
        _want["$_k"]="$_v"
    done <<< "$_raw"
    while IFS= read -r _l || [[ -n "$_l" ]]; do
        [[ -z "$_l" || "$_l" == \#* || "$_l" != *=* ]] && continue
        _have["${_l%%=*}"]="${_l#*=}"
    done < "$_f"
    for _k in "${!_have[@]}"; do
        if [[ "$_secrets" == *",${_k},"* ]]; then printf 'install.env carries secret key %s\n' "$_k"; _rc=1
        elif [[ -z "${_want[$_k]+x}" ]]; then printf 'install.env key %s is not in the resolved namespace\n' "$_k"; _rc=1
        elif [[ "${_have[$_k]}" != "${_want[$_k]}" ]]; then printf 'install.env key %s differs from the resolved value\n' "$_k"; _rc=1
        fi
    done
    for _k in "${!_want[@]}"; do
        [[ -z "${_have[$_k]+x}" ]] && { printf 'resolved key %s is missing from install.env\n' "$_k"; _rc=1; }
    done
    return "$_rc"
}

if [[ -n "$VERIFY_FILE" ]]; then
    if verify_install_env "$VERIFY_FILE"; then
        echo "mios-sync-env: $VERIFY_FILE is a safe, lossless projection of the resolved namespace"
        exit 0
    fi
    exit 1
fi

if [[ "$SHOW_SOURCE" -eq 1 ]]; then
    echo "# ===== layered TOML source ====="
    for layer in \
        "${HOME}/.config/mios/mios.toml" \
        "/etc/mios/mios.toml" \
        "/usr/share/mios/mios.toml"
    do
        if [[ -r "$layer" ]]; then
            echo "#"
            MIOS_TOML='' MIOS_VENDOR_TOML='' MIOS_TOML_ROOT="$_CALLER_ROOT" python3 "$(dirname "${BASH_SOURCE[0]}")/../../lib/mios/mios_toml.py" --redact-toml="$layer" || echo "# <redacted: layer withheld>"
            echo ""
        fi
    done
    echo "# ===== generated install.env ====="
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
    generate_selected_env
    exit 0
fi

TMP="$(mktemp /etc/mios/install.env.XXXXXX)"
trap 'rm -f "$TMP"' EXIT
generate_selected_env > "$TMP"
if [[ "$USE_RUST_INSTALL_ENV" -eq 1 && ! -s "$TMP" ]]; then
    echo "Mios-sync-env: ERROR native resolver produced an empty install.env; existing file was not changed" >&2
    exit 1
fi
chown root:root "$TMP" 2>/dev/null || true
chmod 0640 "$TMP"

_st=0
if grep -qE '="' "$TMP"; then
    echo "Mios-sync-env: SELFTEST double-quoted value present:" >&2
    grep -nE '="' "$TMP" | sed -E 's/^([0-9]+):([A-Z0-9_]+)=.*/  line \1: \2/' >&2; _st=1
fi
_sk_re="^($(_read_security_array "secret_keys" | paste -sd'|' -))="
if [[ "$_sk_re" != "^()=" ]] && grep -qE "$_sk_re" "$TMP"; then
    # Name the key and line only -- printing the line would log the secret itself.
    echo "Mios-sync-env: SELFTEST secret present in install.env (not written):" >&2
    grep -nE "$_sk_re" "$TMP" | sed -E 's/^([0-9]+):([A-Z0-9_]+)=.*/  line \1: \2/' >&2
    exit 1
fi
if [[ "$USE_RUST_INSTALL_ENV" -eq 1 ]]; then
    if ! _install_env_safe "$TMP" >&2; then
        echo "Mios-sync-env: SELFTEST native output violates the data-only MIOS_ key/value contract" >&2; _st=1
    fi
elif ! bash -u -c ". '$TMP'" >/dev/null 2>&1; then
    echo "Mios-sync-env: SELFTEST $OUT does not source clean under 'set -u'" >&2; _st=1
fi
if [[ "$_st" -ne 0 ]]; then
    echo "Mios-sync-env: ERROR self-test failed; existing install.env was not changed" >&2
    exit 1
fi

mv -f "$TMP" "$OUT"
trap - EXIT

echo "Mios-sync-env: regenerated $OUT from layered mios.toml"
