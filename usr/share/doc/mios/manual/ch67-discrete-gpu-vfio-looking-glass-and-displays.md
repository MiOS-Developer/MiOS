<!-- AI-hint: Chapter 67: Discrete GPU VFIO Passthrough, Looking Glass & Guest Audio. -->
# <a name="67_discrete_gpu_vfio_looking_glass_and_displays"></a>Chapter 67: Discrete GPU VFIO Passthrough, Looking Glass & Guest Audio

> Part IV: Virtualization & Hardware Isolation of the [MiOS manual](../manual.md).
> Path Reference: `/usr/share/doc/mios/manual.md#67_discrete_gpu_vfio_looking_glass_and_displays`

#### Overview

MiOS supports workstations that share one machine between AI inference and dedicated Windows/Linux guest virtual machines (`WS-VFIO` / ADR-0016).

#### <a name="67_dynamic_vfio_switching"></a>67.1 Whole-Device Passthrough

* **IOMMU Isolation**: `mios iommu` shows the IOMMU groups, `mios iommu-groups` lists them raw, and `mios vfio-check` reports the passthrough state.
* **Driver Binding**: `mios vfio` configures the devices that `vfio-pci` takes at boot, and `mios vfio-toggle` selects them interactively.
* **Switching at Runtime**: `mios-policy-arbiter.service` moves the GPU between the AI lane and the gaming guest without a reboot. See [Dynamic GPU Arbiter](gpu-arbiter.md).

#### <a name="67_looking_glass_b6"></a>67.2 Looking Glass Framebuffer

* **Shared Memory Transport**: `usr/libexec/mios/vfio/setup-looking-glass.py` adds an `ivshmem-plain` device backed by `/dev/shm/looking-glass` to each domain of `mios.toml` `[vm.looking_glass].domains`. The guest writes its frames there and the client on the host shows them.
* **Input**: Mouse, keyboard and clipboard travel over the domain's SPICE channel, which listens on `[vm.looking_glass].spice_listen` and `spice_port`.

#### <a name="67_pipewire_jack_audio"></a>67.3 Guest Audio

With `[vm.looking_glass].spice_audio` on, the guest's emulated sound card plays through the same SPICE channel, and the Looking Glass client plays it on the host.
