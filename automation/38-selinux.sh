#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Executes build-time SELinux policy fixes by applying specific booleans, fcontexts, and compiling custom policy modules to resolve known Fedora Rawhide and systemd 260 denials.
set -euo pipefail

# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "Applying SELinux build-time fixes"

# The policy lists live in mios.toml [selinux]; `miosd render-selinux` renders them (task_1643).
_miosd=""
_r38="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
for _c in "${MIOS_MIOSD_BIN:-}" /usr/libexec/mios/miosd \
          "${_r38}/src/mios-rs/target/release/miosd" "${_r38}/src/mios-rs/target/debug/miosd"; do
    if [[ -n "$_c" && -x "$_c" ]]; then _miosd="$_c"; break; fi
done
[[ -n "$_miosd" ]] || { mios_err "Native miosd is required to render SELinux policy (task_1643)"; exit 1; }
_selinux_toml=()
[[ -z "${MIOS_SELINUX_TOML:-}" ]] || _selinux_toml=(--toml "$MIOS_SELINUX_TOML")

if command -v restorecon &>/dev/null; then
    mapfile -t _roots < <("$_miosd" render-selinux "${_selinux_toml[@]}" --emit roots)
    mios_log "Running restorecon on ${_roots[*]}"
    restorecon -R "${_roots[@]}" 2>/dev/null || true
fi

if command -v semanage &>/dev/null; then
    mios_log "Applying SELinux booleans and fcontexts"
    # One transaction per entry: semanage import is all-or-nothing, so one entry the loaded
    # policy cannot take (ceph_var_lib_t without the ceph module) used to drop every boolean
    # and fcontext here without a word.
    _sem_failed=0
    while IFS= read -r _sem; do
        [[ -n "$_sem" ]] || continue
        if ! _sem_out="$(printf '%s\n' "$_sem" | semanage import 2>&1)"; then
            mios_warn "semanage: '${_sem}' not applied: ${_sem_out##*$'\n'}"
            _sem_failed=$((_sem_failed + 1))
        fi
    done < <("$_miosd" render-selinux "${_selinux_toml[@]}" --emit stream)
    # Keep GNOME Remote Desktop's native gnome_remote_desktop_var_lib_t mapping.
    restorecon -v /boot/bootupd-state.json 2>/dev/null || true
    restorecon -R /usr/share/accountsservice 2>/dev/null || true
    restorecon -R /var/lib/gnome-remote-desktop 2>/dev/null || true
    # The agents venv entry points are programs: bin_t gives their services the normal
    # domain transition instead of leaving them in init_t.
    restorecon -R /usr/lib/mios/agents/.venv/bin 2>/dev/null || true
    # mios-models-firstboot labels the mutable model store once. Without a policy mapping any later
    # relabel returns it to var_lib_t, which the confined inference lanes cannot read.
    restorecon /var/lib/mios/llamacpp/models /var/lib/mios/llamacpp/models/*.gguf 2>/dev/null || true
    # Looking Glass framebuffer (mios.toml [vm.looking_glass] shm_path / shm_selinux_type): QEMU (svirt_t)
    # gets EACCES on the tmpfiles-created file while it carries the /dev/shm default tmpfs_t.
    restorecon /dev/shm/looking-glass 2>/dev/null || true
    mios_ok "Booleans and fcontexts applied (${_sem_failed} entries the loaded policy does not take)"

    # A custom SSOT RDP port also needs the daemon's existing SELinux port type.
    # This helper adds only an unclaimed exact port; it never retags another service.
    _rdp_selinux_lib="$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/selinux-rdp.sh"
    [[ -r "$_rdp_selinux_lib" ]] || _rdp_selinux_lib=/usr/lib/mios/selinux-rdp.sh
    _rdp_get="$(dirname "${BASH_SOURCE[0]}")/../usr/libexec/mios/mios-toml-get"
    [[ -x "$_rdp_get" ]] || _rdp_get=/usr/libexec/mios/mios-toml-get
    if [[ -r "$_rdp_selinux_lib" ]]; then
        # shellcheck disable=SC1090
        source "$_rdp_selinux_lib"
        if ! mios_selinux_rdp_port "$_rdp_get"; then
            mios_warn "GNOME RDP SELinux port was not applied; preserve the existing owner and inspect the reported conflict"
        fi
    else
        mios_warn "GNOME RDP SELinux port helper is missing"
    fi
fi

if command -v checkmodule &>/dev/null && command -v semodule_package &>/dev/null; then
    mios_log "Building custom SELinux policy modules"

    SELINUX_OK=0
    SELINUX_FAIL=0

    _te_dir="$(mktemp -d)"
    "$_miosd" render-selinux "${_selinux_toml[@]}" --emit modules --out "$_te_dir"

    mkdir -p /usr/share/selinux/packages/mios

    for _te in "$_te_dir"/mios_*.te; do
        [[ -e "$_te" ]] || continue
        name="$(basename "$_te" .te)"; name="${name#mios_}"
        err_out=""
        if err_out="$(checkmodule -M -m -o "$_te_dir/mios_${name}.mod" "$_te" 2>&1)" && \
           semodule_package -o "$_te_dir/mios_${name}.pp" -m "$_te_dir/mios_${name}.mod" 2>/dev/null; then
            install -m 0644 "$_te_dir/mios_${name}.pp" "/usr/share/selinux/packages/mios/mios_${name}.pp"
            mios_ok "Mios_${name}: staged"
            SELINUX_OK=$((SELINUX_OK + 1))
        else
            if grep -qx "$name" "$_te_dir/required.txt"; then
                mios_err "Required SELinux policy mios_${name} failed: $err_out"; exit 1
            fi
            mios_skip "mios_${name}: skipped ($err_out)"
            SELINUX_FAIL=$((SELINUX_FAIL + 1))
        fi
    done
    rm -rf "$_te_dir"

    mios_log "${SELINUX_OK} policies staged in /usr/share/selinux/packages/mios/, ${SELINUX_FAIL} skipped"
fi

mkdir -p /usr/share/selinux/packages/mios
cat > /usr/share/selinux/packages/mios/booleans.conf <<'EOBOOL'
container_use_devices=on
EOBOOL
mios_ok "Booleans.conf staged for runtime selinux-init"

# An image loads the staged modules when it boots; on a running host they take effect now.
if [[ "${MIOS_LIVE_APPLY:-0}" == 1 ]] && command -v selinuxenabled >/dev/null && selinuxenabled; then
    bash /usr/libexec/mios/selinux-init
fi

mios_ok "SELinux configured"
