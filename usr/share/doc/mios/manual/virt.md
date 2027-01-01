<!-- AI-hint: Manual pages distilled from the source comments of virt, sanitized, each passage anchored to the comment it came from. -->

# virt

### Frees previously allocated hugepages upon VM...

Frees previously allocated hugepages upon VM shutdown/teardown.

<!-- mios-src:0efdf137cfc8 from usr/libexec/mios/virt/hugepages_mgr.py:212-214 -->

### MiOS Dynamic Runtime VFIO Device Unbind and Rebind Utility....

MiOS Dynamic Runtime VFIO Device Unbind and Rebind Utility.
Safely switches PCIe devices (GPUs, Audio companions) between host drivers (nvidia, amdgpu, i915, nouveau)
and vfio-pci without rebooting using sysfs driver_override, bind, and unbind interfaces.
Prevents unbinding primary host display rendering Wayland compositors unless explicitly forced.
Enforces whole-device passthrough across all slot siblings.

<!-- mios-src:3b5220bbaff8 from usr/libexec/mios/virt/vfio_bind.py:4-10 -->

### MiOS VirtIO-FS Shared Directory Mount Daemon and Libvirt...

MiOS VirtIO-FS Shared Directory Mount Daemon and Libvirt XML Generator.
Configures high-performance virtiofsd daemons mapping host persistent directories (/var/home/mios/Shared)
into guest VMs with POSIX ACLs, extended attributes, and optional DAX (Direct Access) memory windows.
Enforces modern VirtIO-FS protocol over legacy 9p filesystems, guaranteeing sub-millisecond IO and
flawless file locking across the host-guest boundary.

<!-- mios-src:38001b38d5bc from usr/libexec/mios/virt/virtiofs_mount.py:4-10 -->

### Verifies existence and permissions of the shared host...

Verifies existence and permissions of the shared host directory.
        Defaults to /var/home/mios/Shared (adheres to Invariant 1: /var persists by default).

<!-- mios-src:f14a902268c0 from usr/libexec/mios/virt/virtiofs_mount.py:53-56 -->
