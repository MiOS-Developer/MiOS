#!/bin/bash
# MIOS_APPLY_CLASS=universal
# AI-hint: Executes build-time SELinux policy fixes by applying specific booleans, fcontexts, and compiling custom policy modules to resolve known Fedora Rawhide and systemd 260 denials.
set -euo pipefail

# shellcheck disable=SC1090  # log.sh resolves at runtime: build ctx or installed
for _mlog in "$(dirname "${BASH_SOURCE[0]}")/../usr/lib/mios/log.sh" /usr/lib/mios/log.sh; do [ -r "$_mlog" ] && . "$_mlog" && break; done

mios_log "Applying SELinux build-time fixes"

if command -v restorecon &>/dev/null; then
    mios_log "Running restorecon on /boot /etc /usr /var"
    restorecon -R /boot /etc /usr /var 2>/dev/null || true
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
    done <<'EOSEM'
boolean -m --on container_manage_cgroup
boolean -m --on container_use_cephfs
boolean -m --on daemons_dump_core
boolean -m --on domain_can_mmap_files
boolean -m --on virt_sandbox_use_all_caps
boolean -m --on virt_use_nfs
boolean -m --on virt_use_samba
boolean -m --on nis_enabled
fcontext -a -t boot_t '/boot/bootupd-state.json'
fcontext -a -t accountsd_var_lib_t '/usr/share/accountsservice/interfaces(/.*)?'
fcontext -a -t ceph_var_lib_t '/var/lib/ceph(/.*)?'
fcontext -a -t ceph_log_t '/var/log/ceph(/.*)?'
fcontext -a -t svirt_tmpfs_t '/dev/shm/looking-glass'
fcontext -a -t bin_t '/usr/lib/mios/agents/\.venv/bin(/.*)?'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models/[^/]+\.gguf'
port -a -t websm_port_t -p tcp 8090
EOSEM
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

    unset MIOS_POLICIES 2>/dev/null || true
    declare -A MIOS_POLICIES=()

    # The sandbox may connect only to explicitly labelled broker endpoints.
    MIOS_POLICIES[coderun_broker]='
module mios_coderun_broker 1.0;
require {
    type container_t;
    type unconfined_t;
    attribute file_type;
    class unix_stream_socket { create bind listen accept read write getattr getopt setopt shutdown ioctl connectto };
}
# Only the explicitly labelled broker endpoint is reachable from a sandbox.
# Its inode remains container_file_t with the instance private MCS label.
type mios_coderun_broker_socket_t;
typeattribute mios_coderun_broker_socket_t file_type;
allow unconfined_t mios_coderun_broker_socket_t:unix_stream_socket { create bind listen accept read write getattr getopt setopt shutdown ioctl };
allow container_t mios_coderun_broker_socket_t:unix_stream_socket connectto;
'

    MIOS_POLICIES[bootupd]='
module mios_bootupd 1.0;
require { type boot_t; type bootupd_t; class file { read getattr open }; }
allow bootupd_t boot_t:file { read getattr open };'

    MIOS_POLICIES[accountsd]='
module mios_accountsd 1.0;
require { type accountsd_t; class lnk_file { read getattr }; }
allow accountsd_t self:lnk_file { read getattr };'

    MIOS_POLICIES[resolved]='
module mios_resolved 1.0;
require { type systemd_resolved_t; type init_var_run_t; class sock_file write; }
allow systemd_resolved_t init_var_run_t:sock_file write;'

    MIOS_POLICIES[fapolicyd]='
module mios_fapolicyd 1.0;
require { type fapolicyd_t; type xdm_var_run_t; class sock_file write; }
allow fapolicyd_t xdm_var_run_t:sock_file write;'

    MIOS_POLICIES[chcon]='
module mios_chcon 1.0;
require { type chcon_t; class capability mac_admin; }
allow chcon_t self:capability mac_admin;'

    MIOS_POLICIES[accountsd_homed]='
module mios_accountsd_homed 1.0;
require { type accountsd_t; type systemd_homed_t; class dbus send_msg; }
allow accountsd_t systemd_homed_t:dbus send_msg;
allow systemd_homed_t accountsd_t:dbus send_msg;'

    MIOS_POLICIES[accountsd_watch]='
module mios_accountsd_watch 1.0;
require { type accountsd_t; type usr_t; class dir { watch watch_reads }; }
allow accountsd_t usr_t:dir { watch watch_reads };'

    MIOS_POLICIES[fapolicyd_gdm]='
module mios_fapolicyd_gdm 1.1;
require { type fapolicyd_t; type xdm_t; class unix_stream_socket connectto; class fd use; class fifo_file write; }
allow fapolicyd_t xdm_t:unix_stream_socket connectto;
allow fapolicyd_t xdm_t:fd use;
allow fapolicyd_t xdm_t:fifo_file write;'

    MIOS_POLICIES[fapolicyd_grd]='
module mios_fapolicyd_grd 1.0;
require { type fapolicyd_t; type gnome_remote_desktop_t; class unix_stream_socket connectto; class fd use; class fifo_file write; }
allow fapolicyd_t gnome_remote_desktop_t:unix_stream_socket connectto;
allow fapolicyd_t gnome_remote_desktop_t:fd use;
allow fapolicyd_t gnome_remote_desktop_t:fifo_file write;'

    MIOS_POLICIES[portabled]='
module mios_portabled 1.0;
require { type init_t; type systemd_portabled_t; class dbus send_msg; }
allow init_t systemd_portabled_t:dbus send_msg;
allow systemd_portabled_t init_t:dbus send_msg;'

    MIOS_POLICIES[kvmfr]='
module mios_kvmfr 1.0;
require { type svirt_t; type device_t; class chr_file { open read write map getattr }; }
allow svirt_t device_t:chr_file { open read write map getattr };'

    MIOS_POLICIES[coreos_bootmount]='
module mios_coreos_bootmount 1.0;
require { type coreos_boot_mount_generator_t; type systemd_generator_unit_file_t; class dir { write add_name remove_name }; class file { create write open rename unlink }; }
allow coreos_boot_mount_generator_t systemd_generator_unit_file_t:dir { write add_name remove_name };
allow coreos_boot_mount_generator_t systemd_generator_unit_file_t:file { create write open rename unlink };'

    MIOS_POLICIES[gdm_cache]='
module mios_gdm_cache 1.0;
require { type xdm_t; type cache_home_t; class dir { add_name write create setattr }; class file { create write open getattr setattr }; }
allow xdm_t cache_home_t:dir { add_name write create setattr };
allow xdm_t cache_home_t:file { create write open getattr setattr };'

    MIOS_POLICIES[homed_varhome]='
module mios_homed_varhome 1.0;
require { type systemd_homed_t; type home_root_t; class dir { read getattr open search }; }
allow systemd_homed_t home_root_t:dir { read getattr open search };'

    MIOS_POLICIES[bootupd_state]='
module mios_bootupd_state 1.1;
require { type bootupd_t; type boot_t; class file { read open getattr lock ioctl }; class dir { read open getattr search }; }
allow bootupd_t boot_t:file { read open getattr lock ioctl };
allow bootupd_t boot_t:dir { read open getattr search };'

    MIOS_POLICIES[resolved_hook]='
module mios_resolved_hook 1.0;
require { type systemd_resolved_t; type init_t; class unix_stream_socket connectto; class sock_file write; }
allow systemd_resolved_t init_t:unix_stream_socket connectto;
allow systemd_resolved_t init_t:sock_file write;'

    MIOS_POLICIES[accountsd_malcontent]='
module mios_accountsd_malcontent 1.0;
require { type accountsd_t; type usr_t; class lnk_file { read getattr }; class file { read open getattr ioctl }; class dir { read open getattr search }; }
allow accountsd_t usr_t:lnk_file { read getattr };
allow accountsd_t usr_t:file { read open getattr ioctl };
allow accountsd_t usr_t:dir { read open getattr search };'

    MIOS_POLICIES[chcon_macadmin]='
module mios_chcon_macadmin 1.0;
require { type chcon_t; class capability2 mac_admin; }
allow chcon_t self:capability2 mac_admin;'

    MIOS_POLICIES[gdm_session_cache]='
module mios_gdm_session_cache 1.0;
require { type xdm_t; type cache_home_t; class dir { add_name write create read open getattr search setattr }; class file { create write read open getattr setattr }; }
allow xdm_t cache_home_t:dir { add_name write create read open getattr search setattr };
allow xdm_t cache_home_t:file { create write read open getattr setattr };'

    MIOS_POLICIES[cockpit_proxy]='
module mios_cockpit_proxy 1.1;
require { type init_t; type systemd_socket_proxyd_t; type websm_port_t; class tcp_socket name_connect; class process2 nnp_transition; }
allow init_t systemd_socket_proxyd_t:process2 nnp_transition;
allow systemd_socket_proxyd_t websm_port_t:tcp_socket name_connect;'

    mkdir -p /usr/share/selinux/packages/mios

    for name in "${!MIOS_POLICIES[@]}"; do
        [[ -n "$name" && "$name" != "0" ]] || continue
        echo "${MIOS_POLICIES[$name]}" > "/tmp/mios_${name}.te"
        err_out=""
        if err_out="$(checkmodule -M -m -o "/tmp/mios_${name}.mod" "/tmp/mios_${name}.te" 2>&1)" && \
           semodule_package -o "/tmp/mios_${name}.pp" -m "/tmp/mios_${name}.mod" 2>/dev/null; then
            install -m 0644 "/tmp/mios_${name}.pp" "/usr/share/selinux/packages/mios/mios_${name}.pp"
            mios_ok "Mios_${name}: staged"
            SELINUX_OK=$((SELINUX_OK + 1))
        else
            [[ "$name" != cockpit_proxy && "$name" != coderun_broker ]] || { mios_err "Cockpit proxy policy failed: $err_out"; exit 1; }
            mios_skip "mios_${name}: skipped ($err_out)"
            SELINUX_FAIL=$((SELINUX_FAIL + 1))
        fi
        rm -f "/tmp/mios_${name}".{te,mod,pp}
    done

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
