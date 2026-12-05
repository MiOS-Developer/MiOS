#!/usr/bin/bash
# AI-hint: dracut module for the live MiOS of the field drive's installer ISO: root=live:CDLABEL=<label> mounts the image's own layers from the ISO, read-only, under a RAM overlay. Only added on request (installation/field-image.sh installer).
# AI-related: installation/field-image.sh, usr/libexec/mios/mios-field-install, usr/share/mios/mios.toml [field.installer], tests/test-field-installer.py

check() {
    return 255   # never in an installed MiOS's own start files; field-image.sh asks for it by name
}

depends() {
    echo systemd
}

installkernel() {
    hostonly='' instmods squashfs loop isofs overlay
}

# shellcheck disable=SC2154  # moddir and systemdutildir come from dracut
install() {
    inst_multiple mount umount mkdir cp tr sed systemd-escape
    inst_hook cmdline 30 "$moddir/parse-mios-live.sh"
    inst_script "$moddir/mios-live-root.sh" /usr/sbin/mios-live-root
    inst_script "$moddir/mios-live-generator.sh" "$systemdutildir/system-generators/mios-live-generator"
}
