<!-- AI-hint: Operator guide for the MiOS (Hyprland) desktop on a WSL guest (MiOS-DEV): why the stock WSL kernel cannot run Hyprland, the vkms virtual KMS device MiOS builds for it ([wsl2].kms, [wsl2.kernel]: mode "modules" for the running Microsoft kernel, mode "kernel" for a whole MiOS WSL kernel from the latest tag), the build/install/load/remove verbs, the units that load it and start the headless desktop, how the remote-session rows and the Windows vnc forward follow it, and how to revert. -->
<!-- AI-related: usr/share/mios/mios.toml [wsl2] [wsl2.kernel] [firewall.windows], tools/native/mios-gen/src/wsl_kernel.rs, tools/native/mios-service-core/src/wsl_kms.rs, tools/native/mios-service-core/src/remote_avail.rs, usr/lib/systemd/system/mios-wsl-kms.service, usr/lib/systemd/user/mios-wsl-desktop.service, build-mios.ps1 (Set-MiosWslKernel, Get-MiosLanExposurePlan), usr/share/doc/mios/remote-desktop.md -->

# The MiOS desktop on MiOS-DEV (vkms)

MiOS-DEV is a WSL guest. Microsoft's WSL kernel has DRM with one device, `vgem`:
a render node with no KMS connectors. Hyprland needs either a KMS device for
its DRM backend or a parent compositor offering linux-dmabuf v4, and MiOS-DEV
has neither (WSLg offers no linux-dmabuf, a headless mutter offers v3,
aquamarine's headless backend has no allocator without a DRM device).

vkms is the kernel's virtual KMS driver. With it, Hyprland's own DRM backend
drives a `Virtual-1` connector exactly as it drives a Blade's GPU. Mesa renders
in software (kms_swrast/llvmpipe on vkms dumb buffers), the VNC transport adds
its `HEADLESS-*` output beside it, and the session is the MiOS session a Blade
runs: Hyprland, the MiOS extensions, Quickshell, GTK/Qt apps.

## Modes (`[wsl2.kernel].mode`)

| Mode | What is built | Installed by | WSL restart |
|---|---|---|---|
| `modules` (default) | vkms + drm_kms_helper as modules for the **running** Microsoft kernel: its own tag (`<tag_prefix><version of uname -r>`), its own `/proc/config.gz` plus `modules_config`, its own toolchain (`builder_image`) | `sudo mios-gen wsl-kernel install`, loaded by `mios-wsl-kms.service` | no |
| `kernel` | a whole WSL kernel from the **latest** `<tag_prefix>*` tag (of `series`), `kernel_base_config` + `kernel_config` with vkms built in, a bzImage and a modules VHD | `sudo mios-gen wsl-kernel install --mode kernel`, then the Windows host (`build-mios.ps1` Phase 4, `Set-MiosWslKernel`) | yes: every distro, at the next WSL start (the operator's OK) |

A module build must link against exactly the running kernel. The build refuses:

- a source tag the repository does not have for the running release;
- a builder compiler other than the running kernel's `CONFIG_CC_VERSION_TEXT`;
- any fragment or Kconfig result that changes a built-in option (only unset →
  `m`, and options the base never had, are allowed);
- a release other than the running one;
- a vermagic or modversion CRC mismatch against the running kernel's own stock
  modules (the CRCs every stock module was linked against are compared with the
  ones this build's vmlinux exports).

A WSL kernel update changes the release. `mios-gen wsl-kernel status` and the
MiOS rows of the session selector then name the rebuild.

## Steps

In MiOS-DEV, as the operator (heavy: the kernel tree, under the build lock):

```sh
mios-gen wsl-kernel plan              # the tag, fragment, builder image and paths; nothing fetched
mios-gen wsl-kernel build --wait      # fetch the tag, build in a no-network builder container, stage
sudo mios-gen wsl-kernel install      # copy the stage root-owned to [wsl2.kernel].store_dir (sha256-checked)
sudo systemctl start mios-wsl-kms.service      # insmod, write the udev alias, settle
systemctl --user start mios-wsl-desktop.service   # the MiOS desktop, headless on the vkms card
mios-gen wsl-kernel status            # card, connectors, alias, staged releases, the missing step if any
```

`build` exits 75 while another heavy build holds `[wsl2.kernel].build_lock`;
`--wait` retries every `lock_retry_seconds`.

Both units are preset-enabled and conditioned on WSL (`ConditionVirtualization=wsl`):

- `mios-wsl-kms.service` (system) runs before user sessions. `wsl-kernel
  loadable` skips it while nothing is installed for the running kernel or
  `[wsl2].kms = "none"`. `wsl-kernel load` checks every module against the
  manifest, insmods the built ones (modprobes stock ones) with
  `[wsl2.kernel.module_params]`, records the kernel's refusal in `load.json`
  when insmod fails, and writes `udev_rule`. That rule names the vkms card with
  the device the default hardware profile opens,
  `[desktop.hyprland.hardware_profiles.igpu].device` (`/dev/dri/igpu`).
- `mios-wsl-desktop.service` (the operator's user unit) runs
  `mios-gen hyprland-session` with `LIBSEAT_BACKEND=noop`. A WSL guest has no
  console seat, and the operator's video group opens the card. WSLg's
  `WAYLAND_DISPLAY`/`DISPLAY` are dropped so aquamarine takes the DRM backend.
  `wsl-kernel ready` skips the unit, naming the missing step, until the card and
  its alias exist and the user is `[remote.vnc].operator_uid`. Hyprland's
  startup hook starts `mios-desktop.target`, which brings `mios-vnc.service`.

## Remote sessions and the Windows forward

The availability report (`mios-gen remote-desktop transports`, the session
selector, the Guacamole render) treats the vkms card as the KMS device it is.
Without the card, the MiOS row's reason names the missing step probed on the
guest (no build for this kernel, built for another kernel, installed but not
loaded, refused by the kernel), then how MiOS-DEV serves the session
meanwhile.

`[firewall.windows]` exposes `vnc` tailnet-only. `requires_wsl2 = ["vnc:kms"]`
holds that forward on the Windows host while `[wsl2].kms` is `"none"`; the
guest's report applies the same rule. On a WSL guest wayvnc captures into
shared memory (no `-g`), because no render node there can back a GPU dmabuf.

## Revert

```sh
systemctl --user stop mios-wsl-desktop.service
sudo mios-gen wsl-kernel remove       # rmmod (built modules only), delete this release's installed build and the udev rule
```

Set `[wsl2].kms = "none"` to keep the device off. In mode `kernel`, the next
`build-mios.ps1` Phase 4 with any other mode, or `Set-MiosWslKernel -Revert`,
restores the `.wslconfig` `kernel=`/`kernelModules=` values recorded in
`%LOCALAPPDATA%\<windows_dir>\wslconfig-kernel.json`. It takes effect at the
next WSL start.

## Keys

| Key | Meaning |
|---|---|
| `[wsl2].kms` | `vkms` or `none` |
| `[wsl2.kernel].mode` | `modules` or `kernel` |
| `repo`, `tag_prefix`, `series` | the source and how its tag is chosen |
| `modules_config`, `kernel_config`, `kernel_base_config`, `kernel_localversion` | the Kconfig of each mode |
| `load`, `[wsl2.kernel.module_params]` | the modules loaded (with their dependency closure) and their parameters |
| `builder_image`, `builder_packages`, `builder_install`, `builder_clean` | the builder container's toolchain |
| `work_dir`, `store_dir`, `build_lock`, `lock_retry_seconds`, `jobs` | where it builds and installs, and the build lock |
| `udev_rule`, `load_unit`, `desktop_unit` | the rule that names the card (with `[desktop.hyprland.hardware_profiles.igpu].device`) and who loads and uses it |
| `windows_dir` | mode `kernel`: the kernel's place under `%LOCALAPPDATA%` |
