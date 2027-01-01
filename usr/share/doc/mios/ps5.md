<!-- AI-hint: Operator guide for MiOS-PS5: building the PS5 variant over the local MiOS image, writing the USB stick the stock ps5-linux-loader boots (stage-1 kexec into bootc's BLS entry), partitioning and installing the M.2 SSD, and joining a Windows Mobile Hotspot and the tailnet. -->
<!-- AI-related: Containerfile.ps5, usr/libexec/mios/ps5/mios-ps5, usr/share/mios/mios.toml, Justfile, usr/libexec/mios/mios-tailscale-sync -->

# MiOS-PS5

MiOS on a PlayStation 5 (original model, NXP IW620 Wi-Fi;
the operator's console runs firmware 11.40) started by [ps5-linux-loader](https://github.com/ps5-linux/ps5-linux-loader).
All tunables live in `mios.toml` `[ps5]`; every one can be overridden for a single
call with `MIOS_PS5_<KEY>` (for example `MIOS_PS5_VRAM=0x20000000`).

The kernel, the stage-1 idea, the M.2 layout and the warm-reboot units come
from [psboot-dev/images](https://github.com/psboot-dev/images) (Apache-2.0,
PR #18) and [ps5-linux-tools](https://github.com/ps5-linux/ps5-linux-tools).

## How it boots

The stock loader reads a FAT32 partition on a USB stick and starts
`bzImage` + `initrd.img` with `cmdline.txt` and `vram.txt`. Every boot it also
dumps the Wi-Fi firmware to `<FAT>/lib/nxp/pcieuartiw620_combo_v1.bin`, which
`ps5-stage-firmware.service` copies to `/etc/firmware`.

On IW620 hardware (PCI 1b4b:2b56), MiOS requests the optional loader partition
in the same boot transaction and waits for the existing bounded device timeout.
A valid previously staged file permits boot without the stick; an uncovered
mount directory is never a firmware source. If no prior stage exists, the
admission helper stages the console-owned payload only from the expected
mounted FAT device, using an atomic no-overwrite copy and normal file labeling.
Missing, empty or conflicting bytes and an incorrect firmware search path fail
visibly. Other WLAN hardware skips NXP-specific staging.

Admission does not unload or reload modules and does not prove WLAN or
access-point readiness. The upstream boot service retains its own recovery
behavior. A stick inserted after the bounded boot attempt is mounted normally
but never auto-triggers module recovery. If admission failed, plan a controlled
maintenance boot with the loader present; do not restart the upstream service
casually on a live desktop.

- `bzImage` is the image's own PS5 kernel (NVMe built in).
- `initrd.img` is **stage-1** (`/usr/lib/ps5-boot/stage1.img`, busybox + kexec).
  It finds `ps5boot.root=LABEL=mios-ps5-m2`, falls back to
  `ps5boot.fallback=LABEL=mios-ps5-rescue` (the stick's own root) when the SSD
  root is missing or has no boot entry, picks the newest BLS entry and kexecs
  it. `ps5boot.entry=2` boots the rollback deployment; `ps5boot.shell` opens a
  shell.
- The `ostree=` argument comes from the BLS entry, so `bootc upgrade` and
  `bootc rollback` never touch the FAT. The stick stays in: the stock loader
  cannot boot without it.
- A reboot from Linux kexecs into stage-1 again (`mios-ps5-warm-reboot.service`),
  because a firmware reboot leaves the PS5 at "no signal".

## Build

```sh
just ps5            # runs `just build`, then Containerfile.ps5 -> localhost/mios-ps5:latest
```

Containerfile.ps5 builds stage-1 in an Alpine stage, swaps in the kernel RPMs
from `[ps5].kernel_image`, decompresses the `cyan_skillfish2` GPU firmware,
replaces the base's PC kernel arguments with `[ps5].kargs`, adds the
`/boot/efi` mount, regenerates the initramfs and ends with `bootc container lint`.

The kernel provider must set `CONFIG_NETFILTER_XT_MATCH_NFACCT` and
`CONFIG_NETFILTER_NETLINK_ACCT` to `m` or `y` and package both implementations.
K3s kube-proxy uses the nfacct xtables match; the 7.3.3 provider that omitted
it could not restore KUBE-FORWARD rules. MiOS rejects an incompatible provider
rather than dropping accounting rules or changing the firewall. Rebuild the
provider's bootc kernel config with `CONFIG_NETFILTER_XT_MATCH_NFACCT=m`,
verify its resulting config and packaged modules, and select the verified
kernel image through `[ps5].kernel_image` before a PS5 release build.
The new kernel is activated only through a normal verified bootc deployment
and reboot; do not copy an ABI-unverified module into an already running kernel.

## The USB stick

On any Linux machine with podman (as root):

```sh
mios-ps5 make-stick /dev/sdX [--autoloader /path/to/ps5_autoloader]
```

- p1: ext4 `mios-ps5-rescue`, holding a bootc install of the image. This is the
  system you boot first. `--rescue REF` installs another image, and
  `--rescue none` leaves p1 empty.
- p2: FAT32 `PS5BOOT` (partition name `ps5boot`, 1..512 MiB). It holds
  `bzImage`, `initrd.img`, `vram.txt` (`0x40000000`), `cmdline.txt` and
  optionally `ps5_autoloader/`.

The FAT is not labelled `boot`: CoreOS-derived bases mount `LABEL=boot` on `/boot`.

Send the loader ELF (or let the autoloader do it) with the stick in. The PS5
goes to rest mode; when the orange LED stops blinking, press power.

## M.2 SSD

1. In PS5 OS: Settings > Storage > M.2 SSD Storage, format the SSD.
2. Boot the stick and run `sudo mios-ps5 m2-init`. It refuses a drive PS5 OS
   never formatted. It writes a GPT at LBA 65536 (PS5 OS keeps the first 32 MiB
   and the last 34224 sectors) with partition 1 named `mios-ps5-m2`.
3. Boot PS5 OS once and check it does **not** ask to format the SSD. If it does
   ask, do not format.
4. Boot the stick again and run `sudo mios-ps5 m2-install [IMGREF]`. IMGREF is
   one of `registry:REF`, `oci-archive:PATH` or `containers-storage:REF`.
   - The default is the archive `mios-ps5 stage-image /dev/sdX` put on the
     stick (`[ps5].oci_archive`). If there is none, it is the image this system
     follows.
   - Use `--target-imgref REF` (or `[ps5].target_imgref`) to name what
     `bootc upgrade` should follow.
   - It formats the partition, runs `bootc install to-filesystem
     --root-mount-spec=LABEL=mios-ps5-m2 --bootloader=none` and carries the
     hotspot connection over.
   - It copies the installed image's kernel and stage-1 onto the FAT.
5. Reboot. Stage-1 starts the SSD. If the SSD root is missing, it starts the
   stick's rescue root instead.

### Installing from another machine (no network on the PS5 yet)

With a stick that has no rescue root (`make-stick --rescue none`), install
the SSD from the build host instead:

1. Fit the SSD in the PS5 and format it in PS5 OS (step 1 above). Power off
   fully and take the SSD out.
2. Put it in a USB NVMe enclosure on the build host. With
   `MIOS_PS5_M2_DISK=/dev/sdX`, run `sudo mios-ps5 m2-init`, then
   `sudo mios-ps5 m2-install containers-storage:localhost/mios-ps5:latest
   --target-imgref <registry ref>` with the stick plugged in too. No stock
   kernel looks for a GPT at LBA 65537, so m2-install reads m2-init's table
   and installs through a loop device at partition 1's offset.
3. Put the SSD back in the PS5 and boot PS5 OS once (step 3 above), then send
   the loader with the stick in.

### Transfer and progress

`send <[user@]host> [--image REF] [--remote-tmp DIR]` checks free space on
a trusted destination, transfers the local image over SSH and compares the
loaded image ID. The destination needs non-interactive sudo for Podman and
a temporary directory with 2.5 times the image size available. The writer
still requires the signed registry digest, source revision and bound images.

`watch <log> [dev]` follows a writer log. With a kernel block device name it
also displays write counters from sysfs. Progress cannot establish read-back
or successful boot.

### Combined writer on the build host

The checkout's `flash` command is for a USB stick and a PS5-prepared SSD
in a USB enclosure together. Complete the PS5 OS recognition check above
and prepare rollback before requesting separate authorization for the two
physical targets. Review the full model names, stable device identifiers
and capacities at the prompt. A refusal or EOF stops both writers.

Supply `--stick`, `--stick-model`, `--disk`, `--disk-model`, `--image` and
`--revision`. Models must each identify one disk. The build host needs the
exact Linux amd64 image in root's Podman store, its bound images, the
approved MiOS public key, cosign and the checkout's PS5 image verifier.
Use the signed registry manifest digest and the complete reviewed Git
revision. The signed SLSA v1 statement must identify both. The digest
also pins the installed update target. No unsigned derivative is allowed.
The stick carries the loader without a rescue deployment. Optional Wi-Fi
and tailnet files are read locally and remain the operator's responsibility.

The two writes are sequential. A failure after the first write can leave
only the stick prepared. Record independent read-back of both devices,
console boot on current firmware, and desktop, controller, audio and GPU
health separately. A successful writer exit alone establishes none of these.

## Hotspot and tailnet

The PS5 joins a Windows Mobile Hotspot (WPA2) over Wi-Fi, then the tailnet.
Secrets are never in the image; they are read from files.

```sh
mios-ps5 wifi "<ssid>" ./psk.txt [--root /mnt/target]
mios-ps5 tailnet ./authkey.txt [--root /mnt/target]
```

- `wifi` writes
  `/etc/NetworkManager/system-connections/mios-ps5-hotspot.nmconnection` (0600).
- `tailnet` uses MiOS's own enrollment. It stores the key at
  `/etc/mios/ps5-tailnet.key` (0600) and adds a host fragment
  `/etc/mios/mios.d/50-mios-ps5-tailnet.toml` that sets
  `[tailscale].auth_key_file` and `hostname = "mios-ps5"`.
  `mios-tailscale-sync.service` then runs `tailscale up --auth-key=file:...`.
  After the node is up, `mios-ps5 tailnet-cleanup` shreds the key, removes the
  fragment and runs `tailscale set --ssh` (`[ps5].tailscale_ssh`).
- `--root` can point at a mounted stick or SSD root. The files then land in the
  deployment's `/etc`.

## What carries over from the old Fedora PS5 install

The image is MiOS plus only what is PS5-specific. The kernel's `ps5-platform`
RPM already brings the IW620 Wi-Fi/Bluetooth units, firmware staging and
`moal` loading. `mios-ps5 image-build` adds the rest:

| Piece | Where |
|---|---|
| Fan and CPU boost at boot (`ps5_control`, built from ps5-linux-tools `f1fa98a`) | `mios-ps5-control.service`, `[ps5].fan` / `.boost` |
| Clock from an HTTPS `Date` header while the clock is behind | `mios-ps5-clock-sync.service`, `[ps5].clock_floor` / `.clock_url` |
| `RADV_DEBUG=nohiz` | `environment.d` and `profile.d` |
| NetworkManager on `wpa_supplicant` (not iwd), `moal` regulatory options | `NetworkManager/conf.d`, `modprobe.d` |
| Steam in gamescope sized to DP-1, rendering at most 1080p | `mios-ps5 gaming-session`, wayland session "MiOS-PS5 Gaming" |

Left behind on purpose: the USB-SSD tuning and udev clamp (the root is on
the M.2 now), PS5 Pro GPU firmware staging, and the old Hyprland launcher
(MiOS's own desktop session is used). User homes, games and containers stay
on the old drive's backup and are not copied into the image.

## Network install over the hotspot

The image never has to leave the build host. On the build host (root):

```sh
mios-ps5 root-image /srv/ps5/mios-ps5-root.img.zst --wifi "$SSID" psk.txt --tailnet authkey.txt
mios-ps5 serve /srv/ps5            # http://<hotspot address>:8785/
```

`root-image` runs `bootc install to-filesystem` into a scratch ext4 image, stages the Wi-Fi and
one-shot tailnet enrollment in it, shrinks it and compresses it with zstd. Write the stick with the
kernel and stage-1 of the same image (`--boot-dir` takes a copied `bzImage` + `initrd.img`):

```sh
mios-ps5 -y make-stick /dev/sdX --rescue none --boot-dir boot/ \
    --netinst http://192.168.137.1:8785/mios-ps5-root.img.zst \
    --wifi "$SSID" psk.txt --firmware pcieuartiw620_combo_v1.bin
```

On the PS5 (SSD back in the M.2 slot, formatted by the PS5 OS, `m2-init` done), stage-1 finds no
root, sees that m2-init's partition holds no filesystem, loads the Wi-Fi driver with the firmware
from `<FAT>/lib/`, joins the hotspot from `<FAT>/mios-netinst.conf`, streams the image onto the
partition, grows it to `[ps5].root_size` (the rest of the disk stays for backends), wipes the
passphrase file from the stick and boots the new root. A partition that already holds a filesystem
is never written.
