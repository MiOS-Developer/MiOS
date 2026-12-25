#!/usr/bin/env bash
# AI-hint: bash Proves role-apply's five-tier role ladder against fixtures, running the REAL functions extracted from the shipped script.
# AI-doc: usr/share/doc/mios/manual/tests.md
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${ROOT}/usr/libexec/mios/role-apply"
LIB="${ROOT}/usr/lib/mios/blade.sh"
PASS=0

log() { printf '[role-apply-precedence] %s\n' "$*"; }
die() { printf '[role-apply-precedence] ERROR: %s\n' "$*" >&2; exit 1; }
ok()  { PASS=$((PASS + 1)); log "ok: $*"; }

[[ -r "$SCRIPT" ]] || die "role-apply missing: $SCRIPT"
[[ -r "$LIB" ]]    || die "blade.sh missing: $LIB"
grep -q 'blade\.sh' "$SCRIPT" || die "role-apply no longer sources the shared resolver"

FIXTURE="$(mktemp -d)"
trap 'rm -rf "$FIXTURE"' EXIT

# The REAL library, driven against a fixture tree. role-apply itself would try
# to set the hostname and talk to systemd; the resolver it sources does not.
# Read by the sourced resolver, not by this file.
export ROLE_CONF="${FIXTURE}/role.conf"
export CMDLINE_FILE="${FIXTURE}/cmdline"
export BLADE_D="${FIXTURE}/blade.d"
# shellcheck source=/dev/null
source "$LIB"
: > "$ROLE_CONF"
: > "$CMDLINE_FILE"

# Values the SSOT query would export. hybrid is the shipped [blade].type, so
# `mios.blade=hybrid` on the cmdline is the GENERATED karg, not a choice.
export SSOT_TYPE="hybrid"
export SSOT_FALLBACK="headless"
export SSOT_ARCHETYPES="compute controller desktop endpoint ha-node headless hybrid k3s-master"
export SSOT_CAPS_LEGAL="controller gpu-serving service-plane"
export SSOT_ALIASES="ha=ha-node k3s=k3s-master"

# Normal hardware for the ladder tests; the real _hw_demotion is exercised on
# its own below, and re-stubbed to fire for the tier-precedence cases.
_hw_demotion() { :; }

set_cmdline() { printf '%s\n' "$1" > "$CMDLINE_FILE"; }
set_conf()    { printf '%s\n' "$1" > "$ROLE_CONF"; }
role()        { _resolve_role | cut -f1; }
source_of()   { _resolve_role | cut -f2; }

# --- tier 3: the vendor default ---------------------------------------------
set_cmdline "root=UUID=x ro"; : > "$ROLE_CONF"
[[ "$(role)" == "hybrid" ]] || die "bare cmdline must resolve [blade].type, got '$(role)'"
[[ "$(source_of)" == "[blade].type" ]] || die "wrong source: $(source_of)"
ok "no karg, no role.conf -> [blade].type"

set_cmdline "root=UUID=x ro mios.blade=hybrid"
[[ "$(role)" == "hybrid" ]] || die "the generated karg must still resolve hybrid"
ok "the generated karg agrees with the vendor tier"

# --- tier 2: /etc/mios/role.conf beats the GENERATED karg (the regression) ---
set_cmdline "root=UUID=x ro mios.blade=hybrid"
set_conf 'ROLE="desktop"'
[[ "$(role)" == "desktop" ]] \
    || die "role.conf must outrank the generated karg (this is what killed \`mios blade set\`), got '$(role)'"
[[ "$(source_of)" == "$ROLE_CONF" ]] || die "wrong source: $(source_of)"
ok "role.conf outranks the generated karg -- \`mios blade set\` works again"

# --- tier 1: an EXPLICIT karg outranks role.conf ----------------------------
set_cmdline "root=UUID=x ro mios.blade=hybrid mios.blade=compute"
[[ "$(role)" == "compute" ]] || die "an explicit karg must win over role.conf, got '$(role)'"
[[ "$(source_of)" == "cmdline" ]] || die "wrong source: $(source_of)"
ok "an explicit karg outranks role.conf (and last token wins)"

set_cmdline "root=UUID=x ro mios.role=controller"
[[ "$(role)" == "controller" ]] || die "mios.role= must be honoured too, got '$(role)'"
ok "mios.role= is accepted as an alias for mios.blade="

# --- tier 4: the hardware demotion corrects tier 3, never tiers 1-2 ---------
_hw_demotion() { printf 'no-drm'; }
set_cmdline "root=UUID=x ro mios.blade=hybrid"; : > "$ROLE_CONF"
[[ "$(role)" == "headless" ]] || die "graphics-less hardware must demote the vendor guess, got '$(role)'"
[[ "$(source_of)" == "hardware:no-drm" ]] || die "wrong source: $(source_of)"
ok "hardware demotes the vendor tier (reachable again)"

set_conf 'ROLE="desktop"'
[[ "$(role)" == "desktop" ]] || die "hardware must NOT overrule an admin's role.conf, got '$(role)'"
set_cmdline "root=UUID=x ro mios.blade=desktop"; : > "$ROLE_CONF"
[[ "$(role)" == "desktop" ]] || die "hardware must NOT overrule an explicit karg, got '$(role)'"
ok "hardware never overrules an explicit choice"
_hw_demotion() { :; }

# The real predicate, on its own: WSL demotes.
awk '/^_hw_demotion\(\) \{/,/^\}/' "$LIB" | sed 's/^_hw_demotion()/_hw_demotion_real()/' \
    > "${FIXTURE}/hw.sh"
# shellcheck disable=SC1091
. "${FIXTURE}/hw.sh"
[[ "$(export VIRT=wsl IS_BLACKWELL=false; _hw_demotion_real)" == "wsl" ]] \
    || die "the real _hw_demotion must report the wsl reason"
[[ -z "$(export VIRT=wsl IS_BLACKWELL=false SSOT_FALLBACK=""; _hw_demotion_real)" ]] \
    || die "with no [blade].fallback the sniff must refuse to guess an archetype"
ok "the hardware sniff reports a reason and refuses to guess without [blade].fallback"

# --- a WSL guest handed a CUDA GPU keeps gpu-serving ------------------------
# A fixture hardware tree: /dev/null stands in for the dxg node (a real
# character device), registered as misc at its own major:minor, and an ELF
# libcuda in the driver store. The real predicate runs against it.
HW="${FIXTURE}/hw"
mkdir -p "${HW}/dev" "${HW}/proc" "${HW}/sys/class/misc/dxg" "${HW}/usr/lib/wsl/lib"
ln -s /dev/null "${HW}/dev/dxg"
read -r _maj _min < <(stat -L -c '%t %T' /dev/null)
NULL_DEV="$((16#$_maj)):$((16#$_min))"
printf 'Character devices:\n%3d misc\n\nBlock devices:\n  8 sd\n' "$((16#$_maj))" > "${HW}/proc/devices"
printf '%s\n' "$NULL_DEV" > "${HW}/sys/class/misc/dxg/dev"
printf '\177ELF\002\001\001' > "${HW}/usr/lib/wsl/lib/libcuda.so.1"
hw_reset() {
    rm -f "${HW}/dev/dxg" "${HW}/usr/lib/wsl/lib/libcuda.so.1"
    ln -s /dev/null "${HW}/dev/dxg"
    printf '%s\n' "$NULL_DEV" > "${HW}/sys/class/misc/dxg/dev"
    printf '\177ELF\002\001\001' > "${HW}/usr/lib/wsl/lib/libcuda.so.1"
}
export HW_ROOT="$HW"
export SSOT_WSL_GPU_FALLBACK="compute"
export SSOT_WSL_GPU_NODE="/dev/dxg"
# [llamacpp.heavy_wsl]'s split: the driver store root, and libcuda below it.
export SSOT_WSL_GPU_LIB_DIR="/usr/lib/wsl"
export SSOT_WSL_GPU_LIBCUDA="lib/libcuda.so.1"
export VIRT=wsl IS_BLACKWELL=false
# The REAL library again: the ladder tests above stubbed _hw_demotion.
# shellcheck source=/dev/null
source "$LIB"
set_cmdline "root=UUID=x ro mios.blade=hybrid"; : > "$ROLE_CONF"

_wsl_gpu_handed || die "a verified dxg node plus an ELF libcuda must prove a GPU"
[[ "$(_hw_demotion)" == "wsl-gpu" ]] || die "the sniff must report wsl-gpu, got '$(_hw_demotion)'"
[[ "$(role)" == "compute" ]] || die "a GPU-handed WSL guest must demote to [blade].wsl_gpu_fallback, got '$(role)'"
[[ "$(source_of)" == "hardware:wsl-gpu" ]] || die "wrong source: $(source_of)"
ok "a WSL guest handed a GPU demotes to [blade].wsl_gpu_fallback and keeps gpu-serving"

[[ "$(export VIRT=none; role)" == "compute" ]] \
    || die "a dxg node outside systemd's wsl verdict (a GPU-PV guest) must be sniffed too"
ok "the dxg node is sniffed even where systemd-detect-virt does not say wsl"

[[ "$(export SSOT_WSL_GPU_FALLBACK=""; role)" == "headless" ]] \
    || die "with no [blade].wsl_gpu_fallback every WSL guest must demote to [blade].fallback"
[[ "$(export SSOT_WSL_GPU_NODE=""; role)" == "headless" ]] \
    || die "with no [llamacpp.heavy_wsl] node there is no proof, so the guest must demote to [blade].fallback"
ok "no GPU exemption, or no [llamacpp.heavy_wsl], demotes to [blade].fallback as before"

rm -f "${HW}/usr/lib/wsl/lib/libcuda.so.1"
[[ "$(role)" == "headless" && "$(source_of)" == "hardware:wsl" ]] \
    || die "a dxg node without the CUDA driver store (no GPU, or not a CUDA one) must still demote"
hw_reset
printf 'not an ELF' > "${HW}/usr/lib/wsl/lib/libcuda.so.1"
[[ "$(role)" == "headless" ]] || die "a libcuda that is not an ELF object must not prove a GPU"
hw_reset
rm -f "${HW}/usr/lib/wsl/lib/libcuda.so.1"
printf '\177ELF' > "${FIXTURE}/outside.so"
ln -s "${FIXTURE}/outside.so" "${HW}/usr/lib/wsl/lib/libcuda.so.1"
[[ "$(role)" == "headless" ]] || die "a libcuda that resolves outside lib_dir must not prove a GPU"
hw_reset
ok "the no-GPU WSL guest still demotes: no driver store, a forged or escaping libcuda"

rm -f "${HW}/dev/dxg"; : > "${HW}/dev/dxg"
[[ "$(role)" == "headless" ]] || die "a regular file at the dxg path must not prove a GPU"
hw_reset
printf '10:258\n' > "${HW}/sys/class/misc/dxg/dev"
[[ "$(role)" == "headless" ]] || die "a node that does not match its misc registration must not prove a GPU"
hw_reset
[[ "$(export SSOT_WSL_GPU_LIBCUDA="../outside.so"; role)" == "headless" ]] \
    || die "a libcuda key that climbs out of lib_dir must be refused"
ok "a forged node -- a regular file, or a misc mismatch -- proves nothing"

set_conf 'ROLE="desktop"'
[[ "$(role)" == "desktop" ]] || die "a GPU-handed guest must still honour role.conf, got '$(role)'"
: > "$ROLE_CONF"
ok "the GPU exemption corrects the vendor tier only"

# --- a hardware demotion moves the boot target, never the features -----------
export SSOT_ARCH_HYBRID="gpu-serving controller service-plane"
export SSOT_ARCH_HEADLESS="service-plane" SSOT_ARCH_COMPUTE="gpu-serving service-plane"
for s in hardware:no-drm hardware:wsl hardware:wsl-gpu; do
    [[ "$(_role_caps headless "$s")" == "$SSOT_ARCH_HYBRID" ]] \
        || die "a machine demoted by ${s} must keep every capability [blade].type grants, got '$(_role_caps headless "$s")'"
done
[[ "$(_role_caps headless "$ROLE_CONF")" == "service-plane" && "$(_role_caps compute cmdline)" == "gpu-serving service-plane" ]] \
    || die "a role a person chose grants its own capabilities"
grep -qF 'CAPS="$(_role_caps "$ROLE" "$ROLE_SOURCE")"' "$SCRIPT" || die "role-apply no longer asks _role_caps"
[[ "$(export VIRT=none IS_BLACKWELL=true HW_ROOT="${FIXTURE}"; _hw_demotion)" != *blackwell* ]] \
    || die "an RTX 50 card must not take the desktop away"
unset SSOT_ARCH_HYBRID SSOT_ARCH_HEADLESS SSOT_ARCH_COMPUTE
ok "a WSL guest or a machine without a display keeps the features of [blade].type"

# --- role-apply starts a target only on a change, and never under --no-start
[[ "$(_target_action mios-headless.target mios-compute.target 1)" == "start" ]] \
    || die "a changed role must start its target"
[[ "$(_target_action mios-headless.target mios-compute.target 0)" == "defer" ]] \
    || die "--no-start must defer a changed role to the next boot"
[[ "$(_target_action mios-compute.target mios-compute.target 1)" == "none" ]] \
    || die "an unchanged role must start nothing"
[[ "$(_target_action mios-compute.target "" 1)" == "none" ]] \
    || die "no target must start nothing"
grep -q -- '--no-start) START_ON_CHANGE=0' "$SCRIPT" \
    || die "role-apply no longer maps --no-start onto the deferred start"
ok "role-apply starts a changed target unless --no-start"

# --- the headless-Blade toggle moves only the boot default ------------------
# `miosd boot-target` (tested in mios-service-core) answers the role's own target unless the
# toggle is on; role.active, and so the role and its markers, keep the role's.
grep -qF 'miosd boot-target --role-target "$TARGET"' "$SCRIPT" \
    || die "role-apply no longer asks the headless toggle for the boot default"
grep -qF 'set-default --no-block "$BOOT_TARGET"' "$SCRIPT" \
    || die "role-apply must hold the boot default the toggle answers"
grep -qxF 'TARGET=$TARGET' "$SCRIPT" \
    || die "role.active must keep the role's own target"
ok "the headless toggle holds only the boot default; the role target is unchanged"

unset HW_ROOT SSOT_WSL_GPU_FALLBACK SSOT_WSL_GPU_NODE SSOT_WSL_GPU_LIB_DIR SSOT_WSL_GPU_LIBCUDA VIRT IS_BLACKWELL
_hw_demotion() { :; }

# --- the Law-12 floor is the cmdline, not a baked-in archetype name ---------
set_cmdline "root=UUID=x ro mios.blade=hybrid"; : > "$ROLE_CONF"
[[ "$(export SSOT_TYPE="" SSOT_FALLBACK=""; role)" == "hybrid" ]] \
    || die "with an unreadable SSOT the generated karg must still supply the role"
[[ "$(export SSOT_TYPE="" SSOT_FALLBACK=""; source_of)" == "cmdline" ]] \
    || die "wrong source for the cmdline floor"
set_cmdline "root=UUID=x ro"
[[ -z "$(export SSOT_TYPE="" SSOT_FALLBACK=""; role)" ]] \
    || die "with neither an SSOT nor a karg the resolver must return nothing, not a guess"
ok "the Law-12 floor is the generated karg; nothing is invented"

# --- FEATURES are unioned, not replaced -------------------------------------
set_cmdline "root=UUID=x ro mios.blade=hybrid mios.features=gpu-serving"
set_conf 'ROLE="desktop"
FEATURES="controller"'
FEATS="$(_resolve_features)"
[[ "$FEATS" == "gpu-serving,controller" ]] \
    || die "features must union cmdline + role.conf, got '$FEATS'"
ok "features union across tiers -- \`mios blade add-capability\` survives a reboot"

# --- role.conf is PARSED, never sourced -------------------------------------
set_conf 'ROLE="desktop"
FEATURES="$(touch '"${FIXTURE}"'/pwned)"'
_conf_get "$ROLE_CONF" FEATURES >/dev/null
[[ ! -e "${FIXTURE}/pwned" ]] || die "_conf_get executed the file -- it must parse, not source"
[[ "$(_conf_get "$ROLE_CONF" ROLE)" == "desktop" ]] || die "_conf_get lost ROLE"
ok "role.conf is parsed, not executed"

# --- aliases are data, not a case-statement glob ----------------------------
[[ "$(_canon_role k3s)" == "k3s-master" ]] || die "alias k3s -> k3s-master failed"
[[ "$(_canon_role ha)"  == "ha-node"    ]] || die "alias ha -> ha-node failed"
[[ "$(_canon_role k3sx)" == "k3sx"      ]] || die "k3sx must NOT glob onto k3s-master"
ok "role aliases resolve exactly, no globbing"

# --- capabilities are a closed set ------------------------------------------
_is_legal_cap "service-plane" || die "service-plane must be legal"
! _is_legal_cap "ai"          || die "'ai' (the retired [profile].features value) must be refused"
! _is_legal_cap "k3s"         || die "'k3s' must be refused as a capability"
ok "unknown capability names are refused"

(
    eval "$(MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" \
        MIOS_HOST_TOML="${FIXTURE}/none.toml" MIOS_HOST_TOML_D="${FIXTURE}/none.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
        MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" _ssot_query)"
    _is_legal_cap "seat-floor"            || die "the shipped opt-in capability must be legal"
    _is_legal_cap "service-plane"         || die "a shipped archetype capability must be legal"
    ! _is_legal_cap "no-such-capability"  || die "a capability the SSOT does not name must be refused"
)
ok "the shipped SSOT makes archetype and opt-in capabilities legal, and no other"

# --- [blade.hardware_caps]: a hosted guest never holds a hardware-facing role --
# A fixture sysfs holding one DRM render node of the given PCI vendor (or none).
export SSOT_HW_CAPS="stream-host=gpu-encoder"
export SSOT_ENCODER_VENDORS="0x1002 0x8086 0x10de"
ENC="${FIXTURE}/enc"
enc_node() {
    rm -rf "${ENC}/sys/class/drm"
    mkdir -p "${ENC}/sys/class/drm"
    [[ -n "$1" ]] || return 0
    mkdir -p "${ENC}/sys/class/drm/renderD128/device"
    printf '%s\n' "$1" > "${ENC}/sys/class/drm/renderD128/device/vendor"
}
kept() { (export VIRT="$1"; shift; _proven_caps "$@" 2>/dev/null); }
export HW_ROOT="$ENC"

enc_node 0x1002
[[ "$(kept none service-plane stream-host)" == "service-plane stream-host" ]] \
    || die "bare metal with an AMD render node (VCN: the B550 dGPU, the PS5 APU) must hold stream-host"
enc_node 0x10DE
[[ "$(kept none stream-host)" == "stream-host" ]] \
    || die "the vendor match must ignore the case sysfs reports it in"
ok "a Blade that owns an encoder holds stream-host"

enc_node 0x1002
for v in wsl kvm microsoft container None; do
    [[ "$(kept "$v" gpu-serving service-plane stream-host)" == "gpu-serving service-plane" ]] \
        || die "a hosted guest (${v}) must lose stream-host and keep every other capability"
done
why="$(export VIRT=wsl; _hw_withheld stream-host)"
[[ "$why" == *"hosted guest"* && "$why" == *wsl* ]] || die "the withheld reason must name the guest, got '$why'"
_proven_caps stream-host 2>&1 >/dev/null | grep -q 'withholding capability stream-host' \
    || die "a withheld capability must be reported on stderr"
ok "a hosted guest -- WSL, a VM, a container -- never holds stream-host, whatever node it was handed"

enc_node ""
[[ -z "$(kept none stream-host)" ]] || die "bare metal with no render node must not hold stream-host"
enc_node 0x1af4
[[ -z "$(kept none stream-host)" ]] || die "a render node of a non-encoder vendor (virtio-gpu) must not prove an encoder"
enc_node 0x1002
[[ -z "$(export SSOT_ENCODER_VENDORS=""; kept none stream-host)" ]] \
    || die "with no [streaming.encoder].vendors nothing can prove an encoder"
ok "no render node, a non-encoder vendor or no vendor list proves nothing"

[[ "$(kept wsl service-plane gpu-serving controller)" == "service-plane gpu-serving controller" ]] \
    || die "a capability [blade.hardware_caps] does not name must never be withheld"
[[ "$(export SSOT_HW_CAPS="stream-host=no-such-proof"; kept none stream-host)" == "" ]] \
    || die "an unknown proof must withhold, never pass"
ok "only the capabilities [blade.hardware_caps] names are withheld, and an unknown proof fails closed"

# --- [blade].node_kind: the marker hardware-role units wait for ---------------
export SSOT_BARE_KINDS="blade edge" SSOT_BARE_METAL_MARKER="/etc/mios/negprobe.d/marker"
_marker="${FIXTURE}/etc/negprobe.d/marker"
marked() { (export VIRT="$1" SSOT_NODE_KIND="$2" MIOS_ETC_DIR="${FIXTURE}/etc"; _node_kind_marker; [[ -e "$_marker" ]]); }
marked none blade || die "a bare-metal blade must get the bare-metal marker"
marked none edge || die "a bare-metal edge must get the bare-metal marker"
for v in kvm wsl microsoft container None ""; do
    ! marked "$v" blade || die "a hosted guest (${v:-unknown}) set to blade must lose the bare-metal marker"
done
! marked none node || die "the hosted kind must not get the marker, even on bare metal"
! marked none "" || die "an unset node kind must not get the marker"
! (export SSOT_BARE_KINDS=""; marked none "") || die "no kind and no bare-metal kinds must not match"
! (export SSOT_BARE_METAL_MARKER=""; marked none blade) || die "with no [blade].bare_metal_marker nothing may be written"
[[ ! -e "${BLADE_D}/marker" && ! -e "${BLADE_D}/bare-metal" ]] || die "the marker is not a capability and must stay out of blade.d"
grep -q '^if _node_kind_marker; then$' "$SCRIPT" || die "role-apply no longer writes the bare-metal marker"
_q_kind="$(MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" \
    MIOS_HOST_TOML="${FIXTURE}/none.toml" MIOS_HOST_TOML_D="${FIXTURE}/none.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
    MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" _ssot_query)"
grep -qx 'SSOT_NODE_KIND=node' <<<"$_q_kind" || die "the vendor node kind must be the hosted one, got: $(grep NODE_KIND <<<"$_q_kind")"
grep -qx "SSOT_BARE_METAL_MARKER=$(python3 -c 'import sys,tomllib;print(tomllib.load(open(sys.argv[1],"rb"))["blade"]["bare_metal_marker"])' "${ROOT}/usr/share/mios/mios.toml")" <<<"$_q_kind" \
    || die "the marker path must come from [blade].bare_metal_marker, got: $(grep BARE_METAL <<<"$_q_kind")"
grep -qx "SSOT_BARE_KINDS='blade edge'" <<<"$_q_kind" || die "bare-metal kinds must come from [blade.shapes], got: $(grep BARE_KINDS <<<"$_q_kind")"
ok "the bare-metal marker needs a bare-metal node kind AND bare metal; the vendor default is hosted"

# role-apply filters the archetype's capabilities AND FEATURES through it, and
# its bare-metal verdict is the single word systemd-detect-virt prints.
grep -qF 'CAPS="$(_proven_caps $CAPS)"' "$SCRIPT" || die "role-apply no longer withholds archetype capabilities"
grep -qF '[[ -n "$(_proven_caps "$f")" ]] || continue' "$SCRIPT" || die "role-apply no longer withholds FEATURES"
grep -qF 'VIRT=$(systemd-detect-virt 2>/dev/null) || true' "$SCRIPT" \
    || die "role-apply's VIRT must be systemd-detect-virt's own verdict (it exits non-zero on bare metal)"
ok "role-apply withholds unproven capabilities from the archetype and from FEATURES"
unset HW_ROOT SSOT_HW_CAPS SSOT_ENCODER_VENDORS

# --- the target is derived, not enumerated ----------------------------------
[[ "$(_target_for headless)" == "mios-headless.target" ]] || die "_target_for is wrong"
for a in $SSOT_ARCHETYPES; do
    t="$(_target_for "$a")"
    [[ -f "${ROOT}/usr/lib/systemd/system/${t}" ]] || die "archetype '$a' has no shipped ${t}"
done
ok "every archetype's derived target is a shipped unit"

# --- the real SSOT query reads the proof from #113's heavy WSL transport ------
# Vendor tier only: the query runs against this tree's mios.toml, never the host's layers.
_q="$(MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" \
      MIOS_HOST_TOML="${FIXTURE}/none.toml" MIOS_HOST_TOML_D="${FIXTURE}/none.d" \
      MIOS_USER_TOML="${FIXTURE}/none.toml" MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" \
      _ssot_query)"
_want="$(python3 - "${ROOT}/usr/share/mios/mios.toml" <<'PY'
import shlex, sys, tomllib
d = tomllib.load(open(sys.argv[1], "rb"))
w, b = d["llamacpp"]["heavy_wsl"], d["blade"]
for k, v in (("SSOT_WSL_GPU_FALLBACK", b["wsl_gpu_fallback"]), ("SSOT_WSL_GPU_NODE", w["device_node"]),
             ("SSOT_WSL_GPU_LIB_DIR", w["lib_dir"]), ("SSOT_WSL_GPU_LIBCUDA", w["libcuda"])):
    print("%s=%s" % (k, shlex.quote(str(v))))
hw = " ".join("%s=%s" % (k, v) for k, v in sorted(b["hardware_caps"].items()))
vendors = " ".join(v.lower() for v in d["streaming"]["encoder"]["vendors"])
print("SSOT_HW_CAPS=%s" % shlex.quote(hw))
print("SSOT_ENCODER_VENDORS=%s" % shlex.quote(vendors))
PY
)"
while IFS= read -r _line; do
    grep -qxF -- "$_line" <<<"$_q" || die "the SSOT query does not emit '${_line}' from [llamacpp.heavy_wsl]/[blade]/[streaming]"
done <<<"$_want"
grep -qxF "SSOT_HW_CAPS='gpu-serving=gpu-vram stream-host=gpu-encoder'" <<<"$_q" \
    || die "the shipped SSOT must gate gpu-serving on gpu-vram and stream-host on gpu-encoder"
grep -q '^SSOT_BLADE_VRAM_BUDGET_MB=' <<<"$_q" || die "the SSOT query must export SSOT_BLADE_VRAM_BUDGET_MB"
grep -q '^SSOT_APU_MAX_VRAM_MIB=' <<<"$_q" || die "the SSOT query must export SSOT_APU_MAX_VRAM_MIB"
grep -q '^SSOT_CUDA_NODES=' <<<"$_q" || die "the SSOT query must export SSOT_CUDA_NODES"
ok "the sniff's proof keys are [llamacpp.heavy_wsl]'s, [blade].wsl_gpu_fallback reaches it, and [blade.hardware_caps] + [streaming.encoder] reach both hardware proofs"

# --- Rocky 10 / minimal blade binary fallbacks & shellcheck compliance -------
grep -qF '/usr/libexec/mios/miosd boot-target --role-target "$TARGET"' "$SCRIPT" \
    || die "role-apply must fall back to /usr/libexec/mios/miosd for boot-target"
grep -qF '/usr/libexec/mios/mios-gen' "$SCRIPT" \
    || die "role-apply must fall back to /usr/libexec/mios/mios-gen for provisioners"
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck --severity=warning --format=gcc "$SCRIPT" >/dev/null \
        || die "role-apply failed shellcheck --severity=warning"
fi
ok "role-apply provides /usr/libexec/mios fallbacks and passes shellcheck --severity=warning"

# --- [blade.hardware_caps]: gpu-serving = gpu-vram proof --------------------
VRAM="${FIXTURE}/vram"
vram_reset() {
    rm -rf "$VRAM"
    mkdir -p "${VRAM}/dev" "${VRAM}/proc" "${VRAM}/sys/class/drm" "${VRAM}/sys/bus/pci/devices"
}
export HW_ROOT="$VRAM"
export SSOT_HW_CAPS="gpu-serving=gpu-vram stream-host=gpu-encoder"
export SSOT_ENCODER_VENDORS="0x1002 0x8086 0x10de"
export SSOT_APU_MAX_VRAM_MIB="4096"
export SSOT_CUDA_NODES="/dev/nvidiactl"
export SSOT_BLADE_VRAM_BUDGET_MB="11000"
export SSOT_BLADE_VRAM_EXPLICIT="0"

# 1. Bare-metal 512 MiB Cezanne iGPU (B550 shape): withholds gpu-serving, keeps stream-host & service-plane
vram_reset
mkdir -p "${VRAM}/sys/class/drm/renderD128/device"
printf '0x1002\n' > "${VRAM}/sys/class/drm/renderD128/device/vendor"
printf '536870912\n' > "${VRAM}/sys/class/drm/renderD128/device/mem_info_vram_total"
[[ "$(VIRT=none _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "service-plane stream-host" ]] \
    || die "bare-metal 512 MiB iGPU must withhold gpu-serving while keeping stream-host & service-plane"
ok "bare-metal 512 MiB iGPU withholds gpu-serving and keeps stream-host"

# 2. Bare-metal 8 GiB dGPU keeps gpu-serving, unless vram_budget_mb=0
printf '8589934592\n' > "${VRAM}/sys/class/drm/renderD128/device/mem_info_vram_total"
[[ "$(VIRT=none _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "gpu-serving service-plane stream-host" ]] \
    || die "bare-metal 8 GiB dGPU must keep gpu-serving"
[[ "$(VIRT=none SSOT_BLADE_VRAM_BUDGET_MB=0 _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "service-plane stream-host" ]] \
    || die "vram_budget_mb=0 must withhold gpu-serving even with an 8 GiB dGPU"
ok "bare-metal dGPU keeps gpu-serving unless SSOT vram_budget_mb=0"

# 3. PCI NVIDIA GPU bound to vfio-pci does not count for host gpu-serving; unbound/nvidia PCI does
vram_reset
mkdir -p "${VRAM}/sys/bus/pci/devices/0000:01:00.0" "${VRAM}/sys/bus/pci/drivers/vfio-pci" "${VRAM}/sys/bus/pci/drivers/nvidia"
printf '0x10de\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/vendor"
printf '0x030000\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/class"
ln -s "${VRAM}/sys/bus/pci/drivers/vfio-pci" "${VRAM}/sys/bus/pci/devices/0000:01:00.0/driver"
[[ "$(VIRT=none _proven_caps gpu-serving service-plane 2>/dev/null)" == "service-plane" ]] \
    || die "NVIDIA GPU bound to vfio-pci on host must withhold host gpu-serving"
rm -f "${VRAM}/sys/bus/pci/devices/0000:01:00.0/driver"
ln -s "${VRAM}/sys/bus/pci/drivers/nvidia" "${VRAM}/sys/bus/pci/devices/0000:01:00.0/driver"
[[ "$(VIRT=none _proven_caps gpu-serving service-plane 2>/dev/null)" == "gpu-serving service-plane" ]] \
    || die "NVIDIA GPU bound to nvidia driver must keep gpu-serving"
ok "vfio-pci-bound GPU is withheld from host gpu-serving while host-owned NVIDIA GPU keeps it"

# 3b. Companion NVIDIA HDA audio (0x040300) bound to snd_hda_intel does NOT bypass vfio-pci check
vram_reset
mkdir -p "${VRAM}/sys/bus/pci/devices/0000:01:00.0" "${VRAM}/sys/bus/pci/devices/0000:01:00.1" \
         "${VRAM}/sys/bus/pci/drivers/vfio-pci" "${VRAM}/sys/bus/pci/drivers/snd_hda_intel"
printf '0x10de\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/vendor"
printf '0x030000\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/class"
ln -s "${VRAM}/sys/bus/pci/drivers/vfio-pci" "${VRAM}/sys/bus/pci/devices/0000:01:00.0/driver"
printf '0x10de\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.1/vendor"
printf '0x040300\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.1/class"
ln -s "${VRAM}/sys/bus/pci/drivers/snd_hda_intel" "${VRAM}/sys/bus/pci/devices/0000:01:00.1/driver"
[[ "$(VIRT=none _proven_caps gpu-serving service-plane 2>/dev/null)" == "service-plane" ]] \
    || die "NVIDIA 0x030000 on vfio-pci with companion 0x040300 HDA audio must withhold gpu-serving"
ok "companion NVIDIA HDA audio (0x040300) does not bypass vfio-pci withholding"

# 4. KVM guest: VFIO-passed dGPU keeps gpu-serving (loses stream-host); virtio-gpu-only loses both
vram_reset
mkdir -p "${VRAM}/sys/bus/pci/devices/0000:01:00.0" "${VRAM}/sys/bus/pci/drivers/nvidia"
printf '0x10de\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/vendor"
printf '0x030000\n' > "${VRAM}/sys/bus/pci/devices/0000:01:00.0/class"
ln -s "${VRAM}/sys/bus/pci/drivers/nvidia" "${VRAM}/sys/bus/pci/devices/0000:01:00.0/driver"
[[ "$(VIRT=kvm _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "gpu-serving service-plane" ]] \
    || die "KVM guest with VFIO-passed NVIDIA dGPU must keep gpu-serving and lose stream-host"
vram_reset
mkdir -p "${VRAM}/sys/class/drm/renderD128/device"
printf '0x1af4\n' > "${VRAM}/sys/class/drm/renderD128/device/vendor"
[[ "$(VIRT=kvm _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "service-plane" ]] \
    || die "KVM guest with only virtio-gpu must lose both gpu-serving and stream-host"
ok "KVM guest keeps gpu-serving only with passed-through dGPU and loses stream-host"

# 5. WSL guest with _wsl_gpu_handed keeps gpu-serving unless vram_budget_mb=0
export HW_ROOT="$HW"
export SSOT_WSL_GPU_FALLBACK="compute"
export SSOT_WSL_GPU_NODE="/dev/dxg"
export SSOT_WSL_GPU_LIB_DIR="/usr/lib/wsl"
export SSOT_WSL_GPU_LIBCUDA="lib/libcuda.so.1"
hw_reset
[[ "$(VIRT=wsl _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "gpu-serving service-plane" ]] \
    || die "WSL guest handed a CUDA GPU must keep gpu-serving"
[[ "$(VIRT=wsl SSOT_BLADE_VRAM_BUDGET_MB=0 _proven_caps gpu-serving service-plane 2>/dev/null)" == "service-plane" ]] \
    || die "WSL guest with vram_budget_mb=0 must withhold gpu-serving"
ok "WSL CUDA-handed guest keeps gpu-serving unless vram_budget_mb=0"

# 6. Drop-in [blades.<node>].vram_budget_mb=0 via MIOS_HOST_TOML_D overrides [dispatch]
mkdir -p "${FIXTURE}/host.d"
cat > "${FIXTURE}/host.d/68-mesh.toml" <<'EOF'
[blades.b550-test]
vram_budget_mb = 0
EOF
_q_b550="$(MIOS_BLADE_NAME="b550-test" MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" \
    MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" MIOS_HOST_TOML="${FIXTURE}/none.toml" \
    MIOS_HOST_TOML_D="${FIXTURE}/host.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
    MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" _ssot_query)"
grep -qxF 'SSOT_BLADE_VRAM_BUDGET_MB=0' <<<"$_q_b550" \
    || die "host drop-in [blades.b550-test].vram_budget_mb=0 must export SSOT_BLADE_VRAM_BUDGET_MB=0, got: $_q_b550"
grep -qxF 'SSOT_BLADE_VRAM_EXPLICIT=1' <<<"$_q_b550" \
    || die "host drop-in must mark SSOT_BLADE_VRAM_EXPLICIT=1"
ok "host drop-in [blades.<node>].vram_budget_mb=0 overrides [dispatch].vram_budget_mb"

# 7. Malformed vram_budget_mb fails CLOSED in _hw_withheld and mios-blade add-capability
vram_reset
export HW_ROOT="$VRAM"
mkdir -p "${FIXTURE}/badvram" "${FIXTURE}/badvram/etc" "${FIXTURE}/badvram/host.d"
cat > "${FIXTURE}/badvram/host.d/68-bad.toml" <<'EOF'
[dispatch]
vram_budget_mb = "not-an-int"
EOF
_q_bad="$(MIOS_BLADE_NAME="unknown-node" MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" \
    MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" MIOS_HOST_TOML="${FIXTURE}/none.toml" \
    MIOS_HOST_TOML_D="${FIXTURE}/badvram/host.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
    MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" _ssot_query)"
grep -qxF "SSOT_BLADE_VRAM_BUDGET_MB=invalid:not-an-int" <<<"$_q_bad" \
    || die "malformed vram_budget_mb must emit invalid sentinel, got: $_q_bad"
_why_bad="$(VIRT=none SSOT_BLADE_VRAM_BUDGET_MB="invalid:not-an-int" _hw_withheld gpu-serving)"
[[ "$_why_bad" == *"SSOT vram_budget_mb is invalid"* && "$_why_bad" == *"invalid:not-an-int"* ]] \
    || die "_hw_withheld must reject invalid vram_budget_mb, got: '$_why_bad'"
if MIOS_BLADE_NAME="unknown-node" MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" \
    MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" MIOS_HOST_TOML="${FIXTURE}/none.toml" \
    MIOS_HOST_TOML_D="${FIXTURE}/badvram/host.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
    MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" \
    MIOS_ETC_DIR="${FIXTURE}/badvram/etc" HW_ROOT="$VRAM" \
    bash "${ROOT}/usr/libexec/mios/mios-blade" add-capability gpu-serving >/dev/null 2>&1; then
    die "mios-blade add-capability gpu-serving must fail closed on malformed vram_budget_mb"
fi
[[ ! -e "${FIXTURE}/badvram/etc/blade.d/gpu-serving" ]] \
    || die "mios-blade add-capability must not create blade.d/gpu-serving on malformed vram_budget_mb"
mkdir -p "${FIXTURE}/badvram/broken_usr"
cp "${ROOT}/usr/lib/mios/blade.sh" "${FIXTURE}/badvram/broken_usr/blade.sh"
if MIOS_USR_DIR="${FIXTURE}/badvram/broken_usr" MIOS_TOML="${ROOT}/usr/share/mios/mios.toml" \
    MIOS_ETC_DIR="${FIXTURE}/badvram/etc" HW_ROOT="$VRAM" \
    bash "${ROOT}/usr/libexec/mios/mios-blade" add-capability gpu-serving >/dev/null 2>&1; then
    die "mios-blade add-capability gpu-serving must fail closed when _ssot_query fails with MIOS_TOML present"
fi
[[ ! -e "${FIXTURE}/badvram/etc/blade.d/gpu-serving" ]] \
    || die "mios-blade add-capability must not create blade.d/gpu-serving when _ssot_query fails"
ok "malformed vram_budget_mb and failed _ssot_query fail closed in _hw_withheld and mios-blade add-capability"

# 8. Intel 0x8086 DRM render node lacking mem_info_vram_total withholds unless explicit vram_budget_mb > 0
vram_reset
mkdir -p "${VRAM}/sys/class/drm/renderD128/device" "${FIXTURE}/intel.d"
printf '0x8086\n' > "${VRAM}/sys/class/drm/renderD128/device/vendor"
[[ "$(VIRT=none SSOT_BLADE_VRAM_BUDGET_MB=11000 SSOT_BLADE_VRAM_EXPLICIT=0 _proven_caps gpu-serving service-plane stream-host 2>/dev/null)" == "service-plane stream-host" ]] \
    || die "Intel 0x8086 DRM render node without mem_info_vram_total must withhold gpu-serving when vram_budget_mb is unset"
cat > "${FIXTURE}/intel.d/68-intel.toml" <<'EOF'
[blades.intel-explicit]
vram_budget_mb = 4096
EOF
_q_intel="$(MIOS_BLADE_NAME="intel-explicit" MIOS_USR_DIR="${ROOT}/usr/lib/mios" MIOS_TOML_ROOT="$ROOT" \
    MIOS_VENDOR_TOML="${ROOT}/usr/share/mios/mios.toml" MIOS_HOST_TOML="${FIXTURE}/none.toml" \
    MIOS_HOST_TOML_D="${FIXTURE}/intel.d" MIOS_USER_TOML="${FIXTURE}/none.toml" \
    MIOS_USER_TOML_D="${FIXTURE}/none.d" XDG_CONFIG_HOME="${FIXTURE}/xdg" _ssot_query)"
(
    eval "$_q_intel"
    [[ "$(VIRT=none _proven_caps gpu-serving service-plane 2>/dev/null)" == "gpu-serving service-plane" ]] \
        || die "Intel 0x8086 DRM render node must grant gpu-serving when [blades.<node>].vram_budget_mb=4096 is explicit"
)
ok "Intel 0x8086 without mem_info_vram_total withholds by default and grants on explicit [blades.<node>].vram_budget_mb > 0"

unset HW_ROOT SSOT_HW_CAPS SSOT_ENCODER_VENDORS SSOT_APU_MAX_VRAM_MIB SSOT_CUDA_NODES \
      SSOT_BLADE_VRAM_BUDGET_MB SSOT_BLADE_VRAM_EXPLICIT SSOT_WSL_GPU_FALLBACK \
      SSOT_WSL_GPU_NODE SSOT_WSL_GPU_LIB_DIR SSOT_WSL_GPU_LIBCUDA

# --- WSL hostname tag ignores randomized MAC, bare metal incorporates MAC ----
eval "$(sed -n '/^_hostname_tag()/,/^}/p' "$SCRIPT")"
declare -F _hostname_tag >/dev/null || die "_hostname_tag helper missing from role-apply"
_virt_line=$(grep -n 'VIRT=$(systemd-detect-virt 2>/dev/null) || true' "$SCRIPT" | head -1 | cut -d: -f1)
_tag_line=$(grep -n '_hostname_tag "\$MACH_ID"' "$SCRIPT" | head -1 | cut -d: -f1)
[[ -n "$_virt_line" && -n "$_tag_line" && "$_virt_line" -lt "$_tag_line" ]] \
    || die "VIRT must be detected before _hostname_tag computes the hostname"

_mach="0123456789abcdef0123456789abcdef"
_wsl_expected="$(echo "$_mach" | md5sum | head -c 5)"
_wsl_tag_a="$(_hostname_tag "$_mach" "00:15:5d:31:46:30" "wsl")"
_wsl_tag_b="$(_hostname_tag "$_mach" "00:15:5d:2c:38:60" "wsl")"
[[ "$_wsl_tag_a" == "$_wsl_expected" && "$_wsl_tag_a" == "$_wsl_tag_b" ]] \
    || die "WSL hostname tag drifted across MACs: a='$_wsl_tag_a' b='$_wsl_tag_b' want='$_wsl_expected'"
ok "WSL hostname tag ignores randomized virtual MAC and stays stable"

_bm_tag_a="$(_hostname_tag "$_mach" "aa:bb:cc:dd:ee:01" "None")"
_bm_tag_b="$(_hostname_tag "$_mach" "aa:bb:cc:dd:ee:02" "None")"
_kvm_tag_a="$(_hostname_tag "$_mach" "aa:bb:cc:dd:ee:01" "kvm")"
[[ "$_bm_tag_a" != "$_bm_tag_b" && "$_bm_tag_a" == "$_kvm_tag_a" && "$_bm_tag_a" == "$(echo "${_mach}aa:bb:cc:dd:ee:01" | md5sum | head -c 5)" ]] \
    || die "non-WSL hostname tag failed to incorporate MAC: a='$_bm_tag_a' b='$_bm_tag_b' kvm='$_kvm_tag_a'"
ok "bare-metal and non-WSL guests incorporate MAC into the hostname tag"

# --- only the owner's login gets sudo and the device groups ------------------
eval "$(sed -n '/^_owner_groups()/,/^}/p' "$SCRIPT")"
usermod() { printf '%s\n' "$*"; }
[[ "$(_owner_groups owner 1000 | head -1)" == "-aG wheel owner" ]] || die "the owner's login must stay in wheel"
[[ -z "$(_owner_groups core 1001; _owner_groups cephadm 1005)" ]] || die "a boot made a service account an administrator"
[[ "$(grep -c 'usermod' "$SCRIPT")" == 1 ]] || die "role-apply changes groups outside _owner_groups"
unset -f usermod
ok "only the uid 1000 login is put in wheel and the device groups"

log "PASS: ${PASS}/44 assertions"
