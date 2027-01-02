#!/usr/bin/env bash
# AI-hint: Puts the MiOS splash in the initramfs of a graphical bootc image, and refuses the build when a part of it is missing.
# AI-related: automation/lib/packages.sh, usr/share/plymouth/themes/mios
# Only graphic bootc targets opt in. Preserve serial, rescue and WSL defaults.
set -euo pipefail
case ${1:-console} in
  console) exit 0 ;;
  desktop) ;;
  *) echo "Expected desktop or console splash mode" >&2; exit 2 ;;
esac
[[ -f /run/.containerenv || -f /.dockerenv ]] || { echo 'Image build only' >&2; exit 1; }
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=/dev/null
source "$script_dir/common.sh"
# shellcheck source=/dev/null
source "$script_dir/packages.sh"
shopt -s nullglob
kernels=(/usr/lib/modules/*/vmlinuz)
(( ${#kernels[@]} == 1 )) || { echo 'Expected one bootc kernel' >&2; exit 1; }
dir=${kernels[0]%/*}
theme=/usr/share/plymouth/themes/mios
for asset in background entry bullet lock capslock progress-{00..32}; do
    test -s "$theme/$asset.png"
done
_dnf_retry_exec "${DNF_BIN:-dnf5}" -y install "${DNF_SETOPT[@]}" plymouth-theme-spinner plymouth-plugin-label
install -m644 /usr/share/plymouth/themes/spinner/{keyboard,keymap-render}.png "$theme/"
plymouth-set-default-theme mios
test "$(plymouth-set-default-theme)" = mios
# Change only the image projection, leaving console source defaults untouched.
sed -i 's/plymouth\.enable=0/rhgb quiet/g' /usr/lib/kernel/cmdline
for kfile in /usr/lib/kernel/cmdline /usr/lib/bootc/kargs.d/00-mios.toml /usr/lib/bootc/kargs.d/10-mios.toml; do
    [[ -f "$kfile" ]] || continue
    sed -i 's/systemd\.show-status=true/systemd.show-status=auto/g' "$kfile"
done
console_kargs=/usr/lib/bootc/kargs.d/10-mios-console.toml
sed -i 's/"plymouth\.enable=0"/"rhgb", "quiet"/g' "$console_kargs"
grep -Fxq 'match-architectures = ["x86_64"]' "$console_kargs"
grep -Fxq 'kargs = ["rhgb", "quiet"]' "$console_kargs"
mods="plymouth ostree"
if [[ -d /usr/lib/dracut/modules.d/51bootc ]]; then mods+=" bootc"; fi
DRACUT_NO_XATTR=1 dracut --no-hostonly --reproducible --force --add "$mods" --kver "${dir##*/}" "$dir/initramfs.img"
list=$(mktemp)
trap 'rm -f "$list"' EXIT
lsinitrd "$dir/initramfs.img" >"$list"
for item in two-step.so mios.plymouth text.plymouth details.plymouth keyboard.png keymap-render.png progress-{00..32}.png; do
    grep -Fq "/$item" "$list" || { echo "Missing Plymouth asset $item" >&2; exit 1; }
done
grep -Eq '/renderers/(drm|frame-buffer)\.so' "$list"
grep -Eq '/label(-freetype|-pango)?\.so' "$list"
