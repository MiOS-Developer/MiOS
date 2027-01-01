#!/usr/bin/env bash
# AI-hint: bash Provides idempotent shared helper functions, logging utilities, and environment resolution logic (masking, paths, globals) for MiOS build scripts a...
# AI-doc: usr/share/doc/mios/manual/lib.md

source "$(dirname "${BASH_SOURCE[0]}")/masking.sh"
source "$(dirname "${BASH_SOURCE[0]}")/paths.sh"

_mios_locate_userenv() {
    local self_dir
    self_dir="$(dirname "${BASH_SOURCE[0]}")"
    local candidates=(
        "${self_dir}/../../tools/lib/userenv.sh"
        "/tools/lib/userenv.sh"
        "/ctx/tools/lib/userenv.sh"
        "/usr/share/mios/tools/lib/userenv.sh"
    )
    for c in "${candidates[@]}"; do
        if [[ -f "$c" ]]; then
            printf '%s' "$c"
            return 0
        fi
    done
    return 1
}
_mios_userenv_path="$(_mios_locate_userenv 2>/dev/null || true)"
if [[ -n "$_mios_userenv_path" ]]; then
    # shellcheck source=/dev/null  # located at runtime: repo, /ctx or the image
    source "$_mios_userenv_path"
fi
unset _mios_userenv_path
unset -f _mios_locate_userenv

source "$(dirname "${BASH_SOURCE[0]}")/globals.sh"

_common_dir="$(dirname "${BASH_SOURCE[0]}")"
if [[ -f "${_common_dir}/../../usr/lib/mios/log.sh" ]]; then
    source "${_common_dir}/../../usr/lib/mios/log.sh"
elif [[ -f "/usr/lib/mios/log.sh" ]]; then
    source "/usr/lib/mios/log.sh"
fi

# mios_native_phase <phase> -- strangler-fig toggle (ADR-0032). Succeeds when the phase should run
# its native miosd port: MIOS_NATIVE_<PHASE> wins, then MIOS_NATIVE, then 0 (the legacy bash body).
# <phase> is an id such as 98-drift-checks or postcheck; non-alphanumerics map to "_".
mios_native_phase() {
    local _id _var _val
    _id=$(printf '%s' "${1:?phase}" | tr 'a-z' 'A-Z' | tr -c 'A-Z0-9\n' '_')
    _var="MIOS_NATIVE_${_id}"
    _val="${!_var:-${MIOS_NATIVE:-0}}"
    case "$_val" in 1|true|yes|on) return 0 ;; *) return 1 ;; esac
}

log_ts() { date '+%Y-%m-%d %H:%M:%S'; }
log()  { printf '[%s] ==> %s\n' "$(log_ts)" "$*"; }
warn() { printf '[%s] WARN: %s\n' "$(log_ts)" "$*" >&2; }
die()  { printf '[%s] ERROR: %s\n' "$(log_ts)" "$*" >&2; exit 1; }
diag() { printf '[%s] DIAG: %s\n' "$(log_ts)" "$*"; }

# Opt-in native logging: MIOS_PHASE_RT names a `miosd` binary whose `phase-rt`
# verbs emit byte-identical lines; unset keeps the bash definitions above.
if [[ -n "${MIOS_PHASE_RT:-}" && -x "${MIOS_PHASE_RT}" ]]; then
    log()  { "$MIOS_PHASE_RT" phase-rt log "$@"; }
    warn() { "$MIOS_PHASE_RT" phase-rt warn "$@"; }
    die()  { "$MIOS_PHASE_RT" phase-rt die "$@"; exit 1; }
    diag() { "$MIOS_PHASE_RT" phase-rt diag "$@"; }
fi

# Native configuration projections share one resolver and fail on older tools.
mios_project_config() {
    local root="$1" mode="$2" candidate binary=""
    shift 2
    for candidate in \
        "$root/tools/native/target/release/mios-unit-gen" \
        "$root/tools/native/target/debug/mios-unit-gen" \
        "$root/tools/native/target/release/mios-unit-gen.exe" \
        "$root/tools/native/target/debug/mios-unit-gen.exe" \
        /usr/libexec/mios/mios-unit-gen /opt/mios/bin/mios-unit-gen; do
        [[ -n "$candidate" && -x "$candidate" ]] && { binary="$candidate"; break; }
    done
    if [[ -z "$binary" ]]; then
        echo "[projection] mios-unit-gen is required; build it in MiOS-DEV" >&2
        return 1
    fi
    if ! "$binary" --list-projections | tr -d '\r' | grep -Fxq "$mode"; then
        echo "[projection] mios-unit-gen does not advertise $mode; rebuild it from this checkout" >&2
        return 1
    fi
    "$binary" "$mode" --root "$root" "$@"
}

if ! declare -f mios_log >/dev/null; then
    mios_log()  { log "$@"; }
    mios_ok()   { log "OK $*"; }
    mios_step() { log "STEP $*"; }
    mios_skip() { log "SKIP $*"; }
    mios_warn() { warn "$@"; }
    mios_err()  { warn "ERR $*"; }
fi

if command -v dnf5 &>/dev/null; then
    export DNF_BIN="dnf5"
else
    export DNF_BIN="dnf"
fi

if [[ -z "${DNF_SETOPT+x}" || "$(declare -p DNF_SETOPT 2>/dev/null)" != "declare -a"* ]]; then
    declare -ga DNF_SETOPT=(
        --setopt=install_weak_deps=False
        --setopt=timeout=10          # cut per-mirror connection attempt at 10 s
        --setopt=minrate=1k          # drop any mirror delivering < 1 kB/s after timeout
        --setopt=max_parallel_downloads=10  # pull from 10 mirrors simultaneously
        --setopt=ip_resolve=4        # prefer IPv4; many Fedora IPv6 paths time out in WSL2
        --setopt=cachedir=/var/cache/dnf5
        --setopt=keepcache=1
        --setopt=clean_requirements_on_remove=1
    )
fi
if [[ -z "${DNF_OPTS+x}" || "$(declare -p DNF_OPTS 2>/dev/null)" != "declare -a"* ]]; then
    declare -ga DNF_OPTS=(--allowerasing)
fi
export DNF_SETOPT_STR="${DNF_SETOPT[*]}"
export DNF_OPTS_STR="${DNF_OPTS[*]}"

export MIOS_VERSION_MANIFEST="${MIOS_VERSION_MANIFEST:-/tmp/mios-build-versions.tsv}"

record_version() {
    local component="$1" version="$2" resolved_to="${3:-}" _miosd="${MIOS_MIOSD:-}"
    # Compiled path (task_1627): `miosd record-version` validates the row and writes TSV + JSON.
    [[ -n "$_miosd" && -x "$_miosd" ]] || _miosd="$(command -v miosd 2>/dev/null || true)"
    if [[ -n "$_miosd" ]] && "$_miosd" record-version --help >/dev/null 2>&1; then
        "$_miosd" record-version "$component" "$version" "$resolved_to" >/dev/null || die "record-version rejected row: ${component}"
        log "Version: ${component} = ${version}"
        return 0
    fi
    if [[ ! -f "$MIOS_VERSION_MANIFEST" ]]; then
        printf 'component\tversion\tresolved_to\trecorded_at\n' > "$MIOS_VERSION_MANIFEST"
    fi
    printf '%s\t%s\t%s\t%s\n' \
        "$component" "$version" "$resolved_to" "$(log_ts)" \
        >> "$MIOS_VERSION_MANIFEST"
    log "Version: ${component} = ${version}${resolved_to:+}"
}

# ── Host-tool record/replay seam (task_1639) ─────────────────────────────────
# A PATH-shadow directory of wrappers for the host tools a phase shells out to
# (podman, semanage, restorecon, nvidia-ctk, systemd-analyze, ...). Record mode
# runs the real tool and stores argv/stdin/stdout/stderr/rc under
# <fixtures>/<tool>/<key>.*; replay mode answers from those fixtures with zero
# host dependencies and exits 97 on any invocation that has no fixture, so a
# replay mismatch fails the run. Tool list and fixture root: [hostshim] in
# mios.toml (MIOS_HOSTSHIM_TOOLS / MIOS_HOSTSHIM_FIXTURES override).
#   mios_hostshim_install <shim-dir> record|replay [fixtures-dir]
#   export PATH="<shim-dir>:$PATH"; run the phase; read <fixtures>/MISSES
mios_hostshim_tools() {
    if [[ -n "${MIOS_HOSTSHIM_TOOLS:-}" ]]; then printf '%s\n' $MIOS_HOSTSHIM_TOOLS; return 0; fi
    local toml="${MIOS_TOML:-$(dirname "${BASH_SOURCE[0]}")/../../usr/share/mios/mios.toml}" line
    [[ -r "$toml" ]] || toml=/usr/share/mios/mios.toml
    line="$(sed -n '/^\[hostshim\]/,/^\[/{s/^tools[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p}' "$toml" 2>/dev/null | head -1)"
    printf '%s\n' ${line:-podman semanage restorecon nvidia-ctk systemd-analyze systemd-tmpfiles sshd}
}

mios_hostshim_install() {
    local dir="$1" mode="${2:-replay}" fixtures="${3:-${MIOS_HOSTSHIM_FIXTURES:-}}" t
    case "$mode" in record|replay) ;; *) warn "hostshim: bad mode '$mode'"; return 2 ;; esac
    [[ -n "$fixtures" ]] || { warn "hostshim: no fixtures directory"; return 2; }
    mkdir -p "$dir" "$fixtures" || return 1
    while IFS= read -r t; do
        [[ -n "$t" ]] || continue
        cat > "$dir/$t" <<'SHIM'
#!/bin/bash
# mios-hostshim wrapper; tool name = basename of $0
tool="$(basename "$0")"; self_dir="$(cd "$(dirname "$0")" && pwd)"
mode="${MIOS_HOSTSHIM_MODE:?MIOS_HOSTSHIM_MODE unset}"; fx="${MIOS_HOSTSHIM_FIXTURES:?MIOS_HOSTSHIM_FIXTURES unset}"
tmp="$(mktemp)"; trap 'rm -f "$tmp"' EXIT
if [ -t 0 ]; then : > "$tmp"; else cat > "$tmp"; fi
key="$( { printf '%s\0' "$tool" "$@"; cat "$tmp"; } | sha256sum | cut -c1-32)"
base="$fx/$tool/$key"
if [ "$mode" = record ]; then
    mkdir -p "$fx/$tool"
    real=""; IFS=: read -ra dirs <<<"$PATH"
    for d in "${dirs[@]}"; do [ "$d" = "$self_dir" ] && continue; [ -x "$d/$tool" ] && { real="$d/$tool"; break; }; done
    [ -n "$real" ] || { echo "hostshim: real $tool not found" >&2; exit 127; }
    "$real" "$@" < "$tmp" > "$base.stdout" 2> "$base.stderr"; rc=$?
    printf '%s\n' "$rc" > "$base.rc"; { printf '%s\n' "$tool" "$@"; } > "$base.argv"
else
    if [ ! -f "$base.rc" ]; then
        printf '%s %s\n' "$tool" "$*" >> "$fx/MISSES"
        echo "hostshim: no recorded fixture for: $tool $*" >&2; exit 97
    fi
    rc="$(cat "$base.rc")"
fi
cat "$base.stdout"; cat "$base.stderr" >&2; exit "$rc"
SHIM
        chmod 0755 "$dir/$t"
    done < <(mios_hostshim_tools)
    export MIOS_HOSTSHIM_MODE="$mode" MIOS_HOSTSHIM_FIXTURES="$fixtures"
}

# Strangler-fig control plane (ADR-0032, task_1641): per-phase MIOS_NATIVE toggle.
# Resolves ${MIOS_NATIVE_<PHASE>:-${MIOS_NATIVE:-0}} so each ported build phase
# can switch cleanly between native Rust execution (1) and legacy bash (0).
mios_native_phase_var() {
    local phase="${1:-}"
    [[ -n "$phase" ]] || return 1
    local norm
    norm="$(printf '%s' "$phase" | tr '[:lower:]-.' '[:upper:]__' | tr -cd 'A-Z0-9_')"
    [[ -n "$norm" ]] || return 1
    printf 'MIOS_NATIVE_%s' "$norm"
}

mios_native_enabled() {
    local phase="${1:-}" var val
    var="$(mios_native_phase_var "$phase")" || return 1
    if [[ -n "${!var+x}" && -n "${!var}" ]]; then
        val="${!var}"
    else
        val="${MIOS_NATIVE:-0}"
    fi
    case "$val" in
        1|true|TRUE|yes|YES) return 0 ;;
        *) return 1 ;;
    esac
}

mios_native_exec() {
    local phase="${1:-}" bin="${2:-}"
    shift 2 || return 2
    mios_native_enabled "$phase" || return 1
    if [[ -z "$bin" || ! -x "$bin" ]]; then
        warn "[strangler] MIOS_NATIVE enabled for '${phase}' but native binary '${bin}' is not executable"
        return 127
    fi
    "$bin" "$@"
}
