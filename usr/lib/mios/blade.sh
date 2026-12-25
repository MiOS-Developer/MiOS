#!/usr/bin/bash
# AI-hint: Shared blade-resolution library. ONE implementation of the archetype ladder, the capability set and the alias table, sourced by usr/libexec/mios/role-appl...
# AI-doc: usr/share/doc/mios/manual/mios.md

: "${ROLE_CONF:=${MIOS_ETC_DIR:-/etc/mios}/role.conf}"
: "${BLADE_D:=${MIOS_ETC_DIR:-/etc/mios}/blade.d}"
: "${CMDLINE_FILE:=/proc/cmdline}"
# Prefix for the hardware the sniff reads (/dev, /sys, /proc, the WSL driver
# store). Empty on a host; a fixture tree in the tests.
: "${HW_ROOT:=}"
: "${SSOT_BLADE_VRAM_BUDGET_MB:=}"
: "${SSOT_BLADE_VRAM_EXPLICIT:=0}"
: "${SSOT_APU_MAX_VRAM_MIB:=4096}"
: "${SSOT_CUDA_NODES:=/dev/nvidiactl}"

# Last `key=value` token on the kernel command line wins: bootc concatenates
# kargs.d in file order.
_cmdline_tok() {
    local key="$1" tok out=""
    [[ -r "$CMDLINE_FILE" ]] || return 0
    for tok in $(< "$CMDLINE_FILE"); do
        case "$tok" in
            "${key}="*) out="${tok#"${key}"=}" ;;
        esac
    done
    printf '%s' "$out"
}

# Read one KEY from a bare KEY=value file WITHOUT sourcing it: `.` would run
# it as root and clobber the names it sets.
_conf_get() {
    local file="$1" key="$2" val=""
    [[ -r "$file" ]] || return 0
    val="$(sed -n "s/^[[:space:]]*${key}[[:space:]]*=[[:space:]]*//p" "$file" | tail -1)"
    val="${val%\"}"; val="${val#\"}"
    val="${val%\'}"; val="${val#\'}"
    printf '%s' "$val"
}

# One SSOT call, emitting shell assignments for `eval`. Empty on any failure,
# so an unreadable SSOT still boots.
_ssot_query() {
    python3 - <<'PY' 2>/dev/null || true
import os
import shlex
import socket
import sys

sys.path.insert(0, os.environ.get("MIOS_USR_DIR", "/usr/lib/mios"))
import mios_toml  # noqa: E402

merged = mios_toml.load_merged()
blade = (merged.get("blade") or {})
arche = blade.get("archetypes") or {}
alias = blade.get("role_aliases") or {}
# The CUDA heavy engine's WSL transport: the same keys its admission proves.
wsl = ((merged.get("llamacpp") or {}).get("heavy_wsl") or {})
# Hardware-proven capabilities, and the encoder vendors the gpu-encoder proof reads.
hw_caps = blade.get("hardware_caps") or {}
encoder = ((merged.get("streaming") or {}).get("encoder") or {})
blades = (merged.get("blades") or {})
dispatch = (merged.get("dispatch") or {})
tier_policy = ((merged.get("llamacpp") or {}).get("tier_policy") or {})
heavy_auto = ((merged.get("llamacpp") or {}).get("heavy_auto") or {})

def flat(value):
    return [value] if isinstance(value, str) else list(value or [])

host = socket.gethostname()
candidates = []
for c in (
    os.environ.get("MIOS_BLADE_NAME"),
    os.environ.get("MIOS_IDENTITY_HOSTNAME"),
    host,
    host.split(".", 1)[0] if host else "",
    (merged.get("identity") or {}).get("hostname"),
):
    c = str(c or "").strip()
    if c and c not in candidates:
        candidates.append(c)

def parse_vram_budget(raw):
    if isinstance(raw, bool):
        return "invalid:%s" % raw
    try:
        return str(int(raw))
    except (TypeError, ValueError):
        return "invalid:%s" % raw

vram_budget = ""
vram_explicit = "0"
for cand in candidates:
    cfg = blades.get(cand)
    if isinstance(cfg, dict) and "vram_budget_mb" in cfg and cfg["vram_budget_mb"] is not None:
        vram_budget = parse_vram_budget(cfg["vram_budget_mb"])
        vram_explicit = "1"
        break
if not vram_budget and "vram_budget_mb" in dispatch and dispatch["vram_budget_mb"] is not None:
    vram_budget = parse_vram_budget(dispatch["vram_budget_mb"])

raw_apu = tier_policy.get("apu_max_vram_mib")
try:
    apu_max_vram_mib = str(4096 if raw_apu is None or isinstance(raw_apu, bool) else int(raw_apu))
except (TypeError, ValueError):
    apu_max_vram_mib = "4096"
cuda_nodes = " ".join(str(p).strip() for p in flat(heavy_auto.get("cuda_nodes") or ["/dev/nvidiactl"]) if str(p).strip())

legal = sorted({c for caps in arche.values() for c in flat(caps) if c})
print("SSOT_HW_CAPS=%s" % shlex.quote(" ".join(
    "%s=%s" % (k, v) for k, v in sorted(hw_caps.items()) if isinstance(v, str) and v)))
print("SSOT_ENCODER_VENDORS=%s" % shlex.quote(" ".join(
    str(v).strip().lower() for v in flat(encoder.get("vendors")) if str(v).strip())))
print("SSOT_BLADE_VRAM_BUDGET_MB=%s" % shlex.quote(vram_budget))
print("SSOT_BLADE_VRAM_EXPLICIT=%s" % shlex.quote(vram_explicit))
print("SSOT_APU_MAX_VRAM_MIB=%s" % shlex.quote(apu_max_vram_mib))
print("SSOT_CUDA_NODES=%s" % shlex.quote(cuda_nodes))
print("SSOT_TYPE=%s" % shlex.quote(str(blade.get("type") or "")))
# [blade].node_kind, and the kinds that may host a shape a hosted node may not.
kinds = set(blade.get("node_kinds") or {})
hosts = [set(flat(s.get("hosts"))) for s in (blade.get("shapes") or {}).values() if isinstance(s, dict)]
print("SSOT_NODE_KIND=%s" % shlex.quote(str(blade.get("node_kind") or "")))
print("SSOT_BARE_METAL_MARKER=%s" % shlex.quote(str(blade.get("bare_metal_marker") or "")))
print("SSOT_BARE_KINDS=%s" % shlex.quote(" ".join(sorted(
    kinds & {k for h in hosts if not kinds <= h for k in h}))))
print("SSOT_FALLBACK=%s" % shlex.quote(str(blade.get("fallback") or "")))
print("SSOT_WSL_GPU_FALLBACK=%s" % shlex.quote(str(blade.get("wsl_gpu_fallback") or "")))
print("SSOT_WSL_GPU_NODE=%s" % shlex.quote(str(wsl.get("device_node") or "")))
print("SSOT_WSL_GPU_LIB_DIR=%s" % shlex.quote(str(wsl.get("lib_dir") or "")))
print("SSOT_WSL_GPU_LIBCUDA=%s" % shlex.quote(str(wsl.get("libcuda") or "")))
print("SSOT_ARCHETYPES=%s" % shlex.quote(" ".join(sorted(arche))))
print("SSOT_CAPS_LEGAL=%s" % shlex.quote(" ".join(legal)))
optin = sorted({str(c).strip() for c in flat(blade.get("opt_in_caps")) if str(c).strip()})
print("SSOT_CAPS_OPTIN=%s" % shlex.quote(" ".join(optin)))
print("SSOT_ALIASES=%s" % shlex.quote(
    " ".join("%s=%s" % (k, v) for k, v in sorted(alias.items()))))
for name, caps in sorted(arche.items()):
    var = "".join(ch if ch.isalnum() else "_" for ch in name).upper()
    print("SSOT_ARCH_%s=%s" % (var, shlex.quote(" ".join(flat(caps)))))
PY
}

# Is this WSL guest verifiably handed a CUDA GPU? [llamacpp.heavy_wsl] names the
# proof, the same device_node / lib_dir / libcuda the CUDA heavy engine's WSL
# admission checks: the device node is a character device whose major:minor
# matches the kernel's misc registration (a regular file or a stray node does
# not), and lib_dir/libcuda resolves inside lib_dir to an ELF object -- WSL mounts
# that driver store only from a host that runs a CUDA driver. The CDI spec is not
# part of it: the heavy admission still requires one before the lane starts. A
# missing key or a failed proof is a no.
_wsl_gpu_handed() {
    local node="${SSOT_WSL_GPU_NODE:-}" dir="${SSOT_WSL_GPU_LIB_DIR:-}" lib="${SSOT_WSL_GPU_LIBCUDA:-}"
    [[ -n "$node" && -n "$dir" && -n "$lib" ]] || return 1
    [[ "$node" == /dev/* && "$dir" == /* && "$lib" != /* && "$lib" != *..* ]] || return 1
    local dev="${HW_ROOT}${node}" name="${node##*/}" major="" minor="" misc want
    [[ -c "$dev" ]] || return 1
    read -r major minor < <(stat -L -c '%t %T' "$dev" 2>/dev/null) || return 1
    [[ "$major" =~ ^[0-9a-f]+$ && "$minor" =~ ^[0-9a-f]+$ ]] || return 1
    major=$((16#$major))
    minor=$((16#$minor))
    misc="$(awk '/^Character devices:/ { c = 1; next } /^Block devices:/ { c = 0 }
                 c && $2 == "misc" { print $1; exit }' "${HW_ROOT}/proc/devices" 2>/dev/null)"
    want="$(cat "${HW_ROOT}/sys/class/misc/${name}/dev" 2>/dev/null)"
    [[ -n "$misc" && "$major" == "$misc" && "$want" == "${major}:${minor}" ]] || return 1
    local base so magic
    base="$(readlink -f "${HW_ROOT}${dir}" 2>/dev/null)" || return 1
    so="$(readlink -f "${base}/${lib}" 2>/dev/null)" || return 1
    [[ -n "$base" && "$so" == "$base"/* && -f "$so" && -r "$so" ]] || return 1
    magic="$(head -c 4 "$so" 2>/dev/null | od -An -tx1 | tr -d ' \n')"
    [[ "$magic" == "7f454c46" ]]
}

# A hardware demotion of the boot target, applied to tier 3 only. Emits a REASON;
# what each reason demotes TO is _demotion_target's, and with no [blade].fallback
# it demotes to nothing. It never takes a feature away: see _role_caps. Callers
# set VIRT.
_hw_demotion() {
    [[ -n "${SSOT_FALLBACK:-}" ]] || return 0
    if [[ "${VIRT:-}" == "wsl" || ( -n "${SSOT_WSL_GPU_NODE:-}" && -e "${HW_ROOT}${SSOT_WSL_GPU_NODE}" ) ]]; then
        if [[ -n "${SSOT_WSL_GPU_FALLBACK:-}" ]] && _wsl_gpu_handed; then
            printf 'wsl-gpu'
        else
            printf 'wsl'
        fi
    elif ! compgen -G "${HW_ROOT}/dev/dri/renderD*" >/dev/null && [[ ! -e "${HW_ROOT}/sys/class/drm/card0" ]]; then
        printf 'no-drm'
    fi
}

# What a demotion reason demotes to. A WSL guest handed a CUDA GPU keeps the GPU
# lanes ([blade].wsl_gpu_fallback); every other reason takes [blade].fallback.
_demotion_target() {
    case "$1" in
        wsl-gpu) printf '%s' "${SSOT_WSL_GPU_FALLBACK:-}" ;;
        *)       printf '%s' "${SSOT_FALLBACK:-}" ;;
    esac
}

# The ladder, emitted as "role<TAB>source". Tiers, highest first:
#   1. mios.blade= / mios.role= on the cmdline, DIFFERENT from [blade].type
#   2. ROLE= in /etc/mios/role.conf                            (host tier)
#   3. [blade].type -- equivalently the generated karg       (vendor tier)
#   4. hardware demotion to _demotion_target, tier 3 only
_resolve_role() {
    local karg conf
    karg="$(_cmdline_tok mios.blade)"
    [[ -n "$karg" ]] || karg="$(_cmdline_tok mios.role)"
    conf="$(_conf_get "$ROLE_CONF" ROLE)"

    if [[ -n "$karg" && "$karg" != "${SSOT_TYPE:-}" ]]; then
        printf '%s\t%s' "$karg" "cmdline"
        return 0
    fi
    if [[ -n "$conf" ]]; then
        printf '%s\t%s' "$conf" "$ROLE_CONF"
        return 0
    fi

    local vendor="${SSOT_TYPE:-}"
    if [[ -z "$vendor" ]]; then
        # No vendor tier and no karg: refuse to invent an archetype.
        printf '\t%s' "unresolved"
        return 0
    fi
    local demote
    demote="$(_hw_demotion)"
    if [[ -n "$demote" ]]; then
        printf '%s\t%s' "$(_demotion_target "$demote")" "hardware:${demote}"
        return 0
    fi
    printf '%s\t%s' "$vendor" "[blade].type"
}

# [blade.role_aliases] maps a legacy spelling onto an archetype. Exact match
# only -- a glob would accept `k3sx` and resolve it to zero capabilities.
_canon_role() {
    local role="$1" pair
    for pair in ${SSOT_ALIASES:-}; do
        if [[ "$role" == "${pair%%=*}" ]]; then
            printf '%s' "${pair#*=}"
            return 0
        fi
    done
    printf '%s' "$role"
}

_caps_for() {
    local var
    var="SSOT_ARCH_$(printf '%s' "$1" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"
    printf '%s' "${!var:-}"
}

# The capabilities of a resolved role, given where it came from. A role the
# hardware sniff chose ("hardware:<reason>") picks what the machine boots to; the
# machine still holds everything [blade].type grants, and _proven_caps withholds
# each capability its hardware cannot back. A role a person chose grants its own.
_role_caps() { # role source
    case "${2:-}" in
        hardware:*) _caps_for "${SSOT_TYPE:-}" ;;
        *)          _caps_for "$1" ;;
    esac
}

_is_legal_cap() {
    local cap="$1" known
    for known in ${SSOT_CAPS_LEGAL:-} ${SSOT_CAPS_OPTIN:-}; do
        [[ "$cap" == "$known" ]] && return 0
    done
    return 1
}

# The proof [blade.hardware_caps] names for a capability, or nothing.
_hw_proof_for() {
    local cap="$1" pair
    for pair in ${SSOT_HW_CAPS:-}; do
        if [[ "$cap" == "${pair%%=*}" ]]; then
            printf '%s' "${pair#*=}"
            return 0
        fi
    done
}

# Does this box own a hardware video encoder? Bare metal only (VIRT, from
# systemd-detect-virt, is "none"), with a DRM render node whose PCI vendor is one
# of [streaming.encoder].vendors. A hosted guest owns no encoder and no display,
# whatever device nodes it was handed.
_gpu_encoder_owned() {
    [[ "${VIRT:-}" == none && -n "${SSOT_ENCODER_VENDORS:-}" ]] || return 1
    local node vendor want
    for node in "${HW_ROOT}"/sys/class/drm/renderD[0-9]*; do
        [[ -r "${node}/device/vendor" ]] || continue
        vendor="$(tr '[:upper:]' '[:lower:]' < "${node}/device/vendor")"
        for want in $SSOT_ENCODER_VENDORS; do
            [[ "$vendor" == "$want" ]] && return 0
        done
    done
    return 1
}

# Does this box own a dedicated GPU or sufficient VRAM to serve heavy GPU lanes?
# Respects merged SSOT vram_budget_mb <= 0, verified WSL CUDA transport, CUDA
# control nodes, non-vfio-pci NVIDIA PCI GPUs, and non-virtual DRM render nodes
# with VRAM > [llamacpp.tier_policy].apu_max_vram_mib (or explicit
# [blades.<node>].vram_budget_mb > 0).
_gpu_vram_capable() {
    if [[ -n "${SSOT_BLADE_VRAM_BUDGET_MB:-}" ]]; then
        if [[ ! "${SSOT_BLADE_VRAM_BUDGET_MB}" =~ ^-?[0-9]+$ ]] || (( SSOT_BLADE_VRAM_BUDGET_MB <= 0 )); then
            return 1
        fi
    fi
    if [[ "${VIRT:-}" == "wsl" || ( -n "${SSOT_WSL_GPU_NODE:-}" && -e "${HW_ROOT}${SSOT_WSL_GPU_NODE}" ) ]]; then
        _wsl_gpu_handed
        return $?
    fi
    local p
    for p in ${SSOT_CUDA_NODES:-/dev/nvidiactl}; do
        [[ -c "${HW_ROOT}${p}" || -e "${HW_ROOT}${p}" ]] && return 0
    done
    local node vendor drv bytes vram_mib apu_max="${SSOT_APU_MAX_VRAM_MIB:-4096}"
    [[ "$apu_max" =~ ^[0-9]+$ ]] || apu_max=4096
    for node in "${HW_ROOT}"/sys/class/drm/renderD[0-9]*; do
        [[ -r "${node}/device/vendor" ]] || continue
        vendor="$(tr '[:upper:]' '[:lower:]' < "${node}/device/vendor")"
        case "$vendor" in
            0x10de|0x1002|0x8086) ;;
            *) continue ;;
        esac
        if [[ -L "${node}/device/driver" ]]; then
            drv="$(basename "$(readlink "${node}/device/driver" 2>/dev/null || true)")"
            [[ "$drv" != "vfio-pci" ]] || continue
        fi
        if [[ -r "${node}/device/mem_info_vram_total" ]]; then
            bytes="$(tr -d '[:space:]' < "${node}/device/mem_info_vram_total")"
            if [[ "$bytes" =~ ^[0-9]+$ ]]; then
                vram_mib=$(( bytes / 1048576 ))
                if (( vram_mib > apu_max )) || {
                    [[ "${SSOT_BLADE_VRAM_EXPLICIT:-0}" == "1" && "${SSOT_BLADE_VRAM_BUDGET_MB:-}" =~ ^-?[0-9]+$ ]] \
                    && (( SSOT_BLADE_VRAM_BUDGET_MB > 0 ))
                }; then
                    return 0
                fi
                continue
            fi
        fi
        if [[ "$vendor" == "0x10de" ]]; then
            return 0
        fi
        if [[ "${SSOT_BLADE_VRAM_EXPLICIT:-0}" == "1" && "${SSOT_BLADE_VRAM_BUDGET_MB:-}" =~ ^-?[0-9]+$ ]] \
           && (( SSOT_BLADE_VRAM_BUDGET_MB > 0 )); then
            return 0
        fi
    done
    local dev cls
    for dev in "${HW_ROOT}"/sys/bus/pci/devices/*; do
        [[ -r "${dev}/vendor" && -r "${dev}/class" ]] || continue
        vendor="$(tr '[:upper:]' '[:lower:]' < "${dev}/vendor" | tr -d '[:space:]')"
        [[ "$vendor" == "0x10de" ]] || continue
        cls="$(tr '[:upper:]' '[:lower:]' < "${dev}/class" | tr -d '[:space:]')"
        [[ "$cls" == 0x03* ]] || continue
        if [[ -L "${dev}/driver" ]]; then
            drv="$(basename "$(readlink "${dev}/driver" 2>/dev/null || true)")"
            [[ "$drv" != "vfio-pci" ]] || continue
        fi
        return 0
    done
    return 1
}

# [blade].bare_metal_marker: the file every [blade.hardware_roles] unit waits for. Written
# only where [blade].node_kind is a bare-metal kind AND the box is bare metal; removed
# otherwise. It is not a capability, so it stays out of BLADE_D. Callers set VIRT.
_node_kind_marker() {
    local marker="${SSOT_BARE_METAL_MARKER:-}"
    [[ "$marker" == /* ]] || return 1
    # MIOS_ETC_DIR relocates the tree, as it does for BLADE_D.
    [[ "$marker" != /etc/mios/* ]] || marker="${MIOS_ETC_DIR:-/etc/mios}${marker#/etc/mios}"
    rm -f "$marker" 2>/dev/null || true
    [[ "${VIRT:-}" == none && -n "${SSOT_NODE_KIND:-}" ]] || return 1
    [[ " ${SSOT_BARE_KINDS:-} " == *" ${SSOT_NODE_KIND} "* ]] || return 1
    mkdir -p "${marker%/*}" && : > "$marker"
}

# Why this box may not hold a capability, or nothing when it may. Only the
# capabilities [blade.hardware_caps] names are ever withheld. Callers set VIRT.
_hw_withheld() {
    local proof
    proof="$(_hw_proof_for "$1")"
    [[ -n "$proof" ]] || return 0
    case "$proof" in
        gpu-encoder)
            if [[ "${VIRT:-}" != none ]]; then
                printf 'a hosted guest (virtualization: %s) owns no GPU encoder' "${VIRT:-unknown}"
            elif ! _gpu_encoder_owned; then
                printf 'no DRM render node of an encoder vendor (%s)' "${SSOT_ENCODER_VENDORS:-none declared}"
            fi
            ;;
        gpu-vram)
            if [[ -n "${SSOT_BLADE_VRAM_BUDGET_MB:-}" && ! "${SSOT_BLADE_VRAM_BUDGET_MB}" =~ ^-?[0-9]+$ ]]; then
                printf "SSOT vram_budget_mb is invalid ('%s'; GPU serving disabled)" "${SSOT_BLADE_VRAM_BUDGET_MB}"
            elif [[ -n "${SSOT_BLADE_VRAM_BUDGET_MB:-}" ]] && (( SSOT_BLADE_VRAM_BUDGET_MB <= 0 )); then
                printf 'SSOT vram_budget_mb is %s (GPU serving disabled)' "${SSOT_BLADE_VRAM_BUDGET_MB}"
            elif [[ "${VIRT:-}" == "wsl" || ( -n "${SSOT_WSL_GPU_NODE:-}" && -e "${HW_ROOT}${SSOT_WSL_GPU_NODE}" ) ]]; then
                if ! _wsl_gpu_handed; then
                    printf 'WSL guest has no verified CUDA GPU transport'
                fi
            elif ! _gpu_vram_capable; then
                printf 'no dedicated GPU / sufficient VRAM detected (vram_budget_mb=%s)' "${SSOT_BLADE_VRAM_BUDGET_MB:-unset}"
            fi
            ;;
        *) printf 'unknown hardware proof %s' "$proof" ;;
    esac
}

# The capabilities among "$@" this box may hold, space-separated; each one it may
# not hold is reported on stderr with the reason.
_proven_caps() {
    local cap why kept=()
    for cap in "$@"; do
        [[ -n "$cap" ]] || continue
        why="$(_hw_withheld "$cap")"
        if [[ -n "$why" ]]; then
            printf '[mios-role] WARN: withholding capability %s: %s\n' "$cap" "$why" >&2
            continue
        fi
        kept+=("$cap")
    done
    printf '%s' "${kept[*]}"
}

# FEATURES are UNIONED across tiers, never replaced: blade.d is wiped on every
# role-apply run, so a skipped tier is a capability that vanishes.
_resolve_features() {
    printf '%s,%s' "$(_cmdline_tok mios.features)" "$(_conf_get "$ROLE_CONF" FEATURES)"
}

# The addresses a seat offloads to, as "<label><TAB><url>" lines. ${MIOS_PORT_*}
# placeholders are expanded from the environment the resolver populates -- the
# same values every consumer sees, never a second resolution of the TOML.
_ssot_offload_targets() {
    python3 - <<'TARGETS' 2>/dev/null || true
import os
import re
import sys

sys.path.insert(0, os.environ.get("MIOS_USR_DIR", "/usr/lib/mios"))
import mios_toml  # noqa: E402

d = mios_toml.load_merged()
seen = set()
_VAR = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}")

def expand(url):
    """Substitute from the environment; leave an unset name visible rather
    than silently emitting a broken URL."""
    return _VAR.sub(lambda m: os.environ.get(m.group(1), m.group(0)), url)

def emit(label, url):
    url = expand(str(url or "").strip())
    if url and url not in seen:
        seen.add(url)
        print("%s\t%s" % (label, url))

emit("ai", (d.get("ai") or {}).get("endpoint"))
emit("search", (d.get("search") or {}).get("endpoint"))
for name, cfg in sorted((d.get("nodes") or {}).items()):
    if isinstance(cfg, dict):
        emit("node:%s" % name, cfg.get("endpoint"))
TARGETS
}
# Is a URL host this machine? A seat's targets are elsewhere; a blade's are its
# own loopback.
_url_is_local() {
    case "$1" in
        *://localhost|*://localhost:*|*://localhost/*) return 0 ;;
        *://127.0.0.1|*://127.0.0.1:*|*://127.0.0.1/*) return 0 ;;
    esac
    return 1
}

# Auth posture per ADR-0016 D5. Emits: <verdict>\t<url>\t<detail>, where verdict
# is local|armed|exposed|unknown. Verdict table: TASKS.md task_271.
_ssot_security() {
    python3 - <<'SECPY' 2>/dev/null || true
import os
import sys

sys.path.insert(0, os.environ.get("MIOS_USR_DIR", "/usr/lib/mios"))
import mios_toml  # noqa: E402

sec = (mios_toml.load_merged().get("security") or {})

def flag(value):
    return str(value).strip().lower() in {"1", "true", "yes", "on"}

print("require=%d" % (1 if flag(sec.get("api_require_auth")) else 0))
print("bind=%s" % (str(sec.get("principal_bind_mode") or "off").strip().lower()))
SECPY
}

_auth_posture() {
    local ep
    ep="$(_ssot_offload_targets | awk -F'\t' '$1 == "ai" { print $2; exit }')"
    if [[ -z "$ep" ]]; then
        printf 'unknown\t\tno [ai].endpoint resolved'
        return 0
    fi
    if _url_is_local "$ep"; then
        printf 'local\t%s\tloopback front door -- single-tenant, no key needed' "$ep"
        return 0
    fi

    local sec require bind
    sec="$(_ssot_security)"
    require="$(printf '%s\n' "$sec" | sed -n 's/^require=//p')"
    bind="$(printf '%s\n' "$sec" | sed -n 's/^bind=//p')"
    [[ -n "$require" ]] || require=0
    [[ -n "$bind" ]] || bind=off

    local gaps=""
    [[ "$require" == "1" ]] || gaps="[security].api_require_auth is off"
    # Only enforce binds the owner to the authenticated key. The bind-mode owner,
    # mios_pipe.context.grounding._parse_principal_bind_mode, reads "audit" (the
    # vendor value) as verify, which only logs a mismatch, and rejects any other
    # value, failing closed to enforce. A rejected value is still a gap: only a
    # valid enforce arms a seat, never a misspelling.
    local bind_gap=""
    case "$bind" in
        enforce) ;;
        off|verify) bind_gap="[security].principal_bind_mode is ${bind}, not enforce" ;;
        audit) bind_gap="[security].principal_bind_mode is audit (an alias of verify), not enforce" ;;
        *) bind_gap="[security].principal_bind_mode '${bind}' is not a bind mode (off, verify, audit or enforce): the consumer rejects it and fails closed to enforce; set enforce" ;;
    esac
    if [[ -n "$bind_gap" ]]; then
        [[ -z "$gaps" ]] || gaps="${gaps}; "
        gaps="${gaps}${bind_gap}"
    fi
    if [[ -z "$gaps" ]]; then
        printf 'armed\t%s\tauth required, principal bound (%s)' "$ep" "$bind"
    else
        printf 'exposed\t%s\t%s' "$ep" "$gaps"
    fi
}

_target_for() {
    printf 'mios-%s.target' "$1"
}

# What role-apply does with the resolved target: start it (the role changed),
# defer it to the next boot (changed, but role-apply --no-start), or none.
_target_action() {
    local prev="$1" target="$2" start="$3"
    if [[ -z "$target" || "$prev" == "$target" ]]; then
        printf 'none'
    elif [[ "$start" == 1 ]]; then
        printf 'start'
    else
        printf 'defer'
    fi
}

_ssot_placement() {
    python3 - <<'PY'
import os, sys
sys.path.insert(0, os.environ.get("MIOS_USR_DIR", "/usr/lib/mios"))
import mios_toml

blade = (mios_toml.load_merged().get("blade") or {})
placement = blade.get("placement") or {}
collapse = blade.get("collapse") or {}

legal_tiers = {"local", "localhost", "cluster"}

raw_fo = placement.get("failover_order")
if raw_fo is not None and len(raw_fo) == 0:
    sys.stderr.write("ERROR: empty failover_order\n")
    sys.exit(1)

fo = raw_fo if raw_fo is not None else ["local", "localhost", "cluster"]
if isinstance(fo, str):
    fo = [fo]

if not fo:
    sys.stderr.write("ERROR: empty failover_order\n")
    sys.exit(1)

for t in fo:
    if t not in legal_tiers:
        sys.stderr.write(f"ERROR: unknown failover tier: {t}\n")
        sys.exit(1)

print("failover_order=%s" % " ".join(fo))
print("dwell_s=%s" % str(collapse.get("dwell_s") or 30))
print("recover_dwell_s=%s" % str(collapse.get("recover_dwell_s") or 120))
print("fail_checks=%s" % str(collapse.get("fail_checks") or 3))
PY
}

_resolve_placement_failover() {
    local target="$1" status="${2:-failed}"
    local p_info
    if ! p_info="$(_ssot_placement 2>&1)"; then
        printf '%s\n' "$p_info" >&2
        return 1
    fi
    local order rec_dwell fail_c
    order="$(printf '%s\n' "$p_info" | sed -n 's/^failover_order=//p')"
    rec_dwell="$(printf '%s\n' "$p_info" | sed -n 's/^recover_dwell_s=//p')"
    fail_c="$(printf '%s\n' "$p_info" | sed -n 's/^fail_checks=//p')"

    local -a order_arr
    read -ra order_arr <<< "$order"

    local state_dir="${FAILOVER_STATE_DIR:-/run/mios/failover}"
    mkdir -p "$state_dir" 2>/dev/null || true
    local state_file="${state_dir}/${target}.state"
    local now="${NOW_OVERRIDE:-${CURRENT_TIME:-$(date +%s)}}"

    local current_tier="${order_arr[0]}"
    local fail_count=0
    local last_ts=0
    local last_transition_ts=0
    local flaps=0

    if [[ -r "$state_file" ]]; then
        local st_tier st_fc st_lts st_tr_ts st_flaps
        st_tier="$(sed -n 's/^current_tier=//p' "$state_file")"
        [[ -n "$st_tier" ]] || st_tier="$(sed -n 's/^last_tier=//p' "$state_file")"
        st_fc="$(sed -n 's/^fail_count=//p' "$state_file")"
        st_lts="$(sed -n 's/^last_ts=//p' "$state_file")"
        st_tr_ts="$(sed -n 's/^last_transition_ts=//p' "$state_file")"
        st_flaps="$(sed -n 's/^flaps=//p' "$state_file")"

        [[ -n "$st_tier" ]] && current_tier="$st_tier"
        [[ -n "$st_fc" ]] && fail_count="$st_fc"
        [[ -n "$st_lts" ]] && last_ts="$st_lts"
        [[ -n "$st_tr_ts" ]] && last_transition_ts="$st_tr_ts"
        [[ -n "$st_flaps" ]] && flaps="$st_flaps"
    fi

    local cur_idx=0
    local found=0
    local i
    for i in "${!order_arr[@]}"; do
        if [[ "${order_arr[$i]}" == "$current_tier" ]]; then
            cur_idx=$i
            found=1
            break
        fi
    done
    if (( ! found )); then
        cur_idx=0
        current_tier="${order_arr[0]}"
        fail_count=0
    fi

    local max_fails="${fail_c:-3}"
    local recover_window="${rec_dwell:-120}"

    if [[ "$status" == "ok" || "$status" == "healthy" ]]; then
        fail_count=0
        cat > "$state_file" <<EOF
current_tier=$current_tier
last_tier=$current_tier
fail_count=$fail_count
last_ts=$now
last_transition_ts=$last_transition_ts
flaps=$flaps
EOF
        printf '%s\tok\t0\n' "$current_tier"
        return 0
    fi

    # status == "failed"
    fail_count=$(( fail_count + 1 ))

    if (( fail_count >= max_fails )); then
        local next_idx=$(( cur_idx + 1 ))
        if (( next_idx < ${#order_arr[@]} )); then
            if (( last_transition_ts > 0 )); then
                local elapsed=$(( now - last_transition_ts ))
                if (( elapsed < recover_window )); then
                    flaps=$(( flaps + 1 ))
                    cat > "$state_file" <<EOF
current_tier=$current_tier
last_tier=$current_tier
fail_count=$fail_count
last_ts=$now
last_transition_ts=$last_transition_ts
flaps=$flaps
EOF
                    printf '%s\tflapping_suppressed\t%s\n' "$current_tier" "$flaps"
                    return 0
                fi
            fi

            current_tier="${order_arr[$next_idx]}"
            fail_count=0
            last_transition_ts=$now
            flaps=$(( flaps + 1 ))

            cat > "$state_file" <<EOF
current_tier=$current_tier
last_tier=$current_tier
fail_count=$fail_count
last_ts=$now
last_transition_ts=$last_transition_ts
flaps=$flaps
EOF
            printf '%s\ttransitioned\t%s\n' "$current_tier" "$flaps"
            return 0
        fi
    fi

    cat > "$state_file" <<EOF
current_tier=$current_tier
last_tier=$current_tier
fail_count=$fail_count
last_ts=$now
last_transition_ts=$last_transition_ts
flaps=$flaps
EOF
    if [[ ! -r "$state_file" || $last_ts -eq 0 ]]; then
        printf '%s\tassigned\t1\n' "$current_tier"
    else
        printf '%s\tfailed_checks\t%s\n' "$current_tier" "$fail_count"
    fi
}

