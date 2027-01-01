<!-- AI-hint: Index of tools/windows -- the driver-export script for Windows media, and a pointer to build-mios.ps1, which builds MiOS from a Windows host inside the MiOS-DEV machine.
     AI-related: tools/windows/Export-MiOSDrivers.ps1, build-mios.ps1, Containerfile, usr/share/mios/mios.toml -->
# MiOS — Windows Tools

## Building MiOS from Windows

Run [`build-mios.ps1`](../../build-mios.ps1) at the repo root. It prepares the
`MiOS-DEV` machine and builds the image inside it; Windows itself only prepares
and hands over. `build-mios.ps1 -BuildOnly` skips the setup steps. Every setting
comes from `mios.toml` (vendor file: `usr/share/mios/mios.toml`).

The image is the same one a Linux host builds: the
[`Containerfile`](../../Containerfile) runs the steps in
[`automation/`](../../automation/) and ends with `bootc container lint`.

## `Export-MiOSDrivers.ps1`

[`Export-MiOSDrivers.ps1`](Export-MiOSDrivers.ps1) collects the network and
storage drivers of `mios.toml` `[windows.driver_pack]` from a Windows host and
adds them offline to a Windows image.

```powershell
# Print the commands without running them
.\tools\windows\Export-MiOSDrivers.ps1 -PlanOnly

# Stage the drivers, then add them to every index of an image
.\tools\windows\Export-MiOSDrivers.ps1 -Destination .\drivers -Wim .\install.wim
```
