#Requires -Version 7.0
#Requires -RunAsAdministrator
# AI-hint: Idempotently creates the MiOS Gen 2 Hyper-V VM from the root VHDX on M: and attaches its separate Ceph OSD VHDX.
# AI-related: Justfile vhdx-m, usr/libexec/mios/ceph-bootstrap.sh, usr/share/mios/mios.toml [storage.cephfs]

[CmdletBinding()]
param(
    [string]$VmName = 'MiOS',
    [string]$VhdPath = 'M:\MiOS-images\mios-0.3.0.vhdx',
    [string]$OsdVhdPath = 'M:\MiOS-images\mios-ceph-osd.vhdx',
    [UInt64]$OsdSizeBytes = 120GB,
    [string]$SwitchName = 'Default Switch',
    [switch]$NoStart
)

$ErrorActionPreference = 'Stop'
$images = 'M:\MiOS-images'
if (-not (Test-Path -LiteralPath 'M:\' -PathType Container)) {
    throw 'M: is not mounted; refusing to create VM disks elsewhere.'
}
if (-not (Test-Path -LiteralPath $VhdPath -PathType Leaf)) {
    throw "Root VHDX not found at $VhdPath. Build it with `just vhdx-m` first."
}
if (-not (Test-Path -LiteralPath $images -PathType Container)) {
    New-Item -ItemType Directory -Path $images | Out-Null
}
if (-not (Test-Path -LiteralPath $OsdVhdPath -PathType Leaf)) {
    New-VHD -Path $OsdVhdPath -SizeBytes $OsdSizeBytes -Dynamic | Out-Null
}
$osd = Get-VHD -Path $OsdVhdPath
if ($osd.VhdType -ne 'Dynamic' -or $osd.Size -lt $OsdSizeBytes) {
    throw "OSD VHDX must be dynamic and at least $OsdSizeBytes bytes; refusing to attach $OsdVhdPath."
}
$rootDisk = (Resolve-Path -LiteralPath $VhdPath).Path
$osdDisk = (Resolve-Path -LiteralPath $OsdVhdPath).Path
$vm = Get-VM -Name $VmName -ErrorAction SilentlyContinue
if ($vm) {
    if ($vm.Generation -ne 2) { throw "Existing VM '$VmName' is not Generation 2; refusing to replace it." }
    $drives = @(Get-VMHardDiskDrive -VMName $VmName)
    $attached = @($drives | ForEach-Object { $_.Path })
    if ($rootDisk -notin $attached) {
        throw "Existing VM '$VmName' is attached to another root VHDX; refusing to change disks."
    }
    if ($osdDisk -notin $attached) {
        if ($drives | Where-Object { $_.ControllerType -eq 'SCSI' -and $_.ControllerNumber -eq 0 -and $_.ControllerLocation -eq 1 }) {
            throw "SCSI 0:1 is already occupied by another disk on '$VmName'; refusing to replace it."
        }
        Add-VMHardDiskDrive -VMName $VmName -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 1 -Path $osdDisk
    }
} else {
    $vm = New-VM -Name $VmName -Generation 2 -MemoryStartupBytes 8GB -VHDPath $rootDisk -SwitchName $SwitchName
    Set-VMProcessor -VMName $VmName -Count 4
    Set-VMMemory -VMName $VmName -DynamicMemoryEnabled $false
    Add-VMHardDiskDrive -VMName $VmName -ControllerType SCSI -ControllerNumber 0 -ControllerLocation 1 -Path $osdDisk
}
Set-VMFirmware -VMName $VmName -SecureBootTemplate MicrosoftUEFICertificateAuthority
if (-not $NoStart -and $vm.State -ne 'Running') {
    Start-VM -Name $VmName | Out-Null
}
if (-not $NoStart) {
    $deadline = (Get-Date).AddMinutes(3)
    $guestIp = $null
    do {
        $guestIp = Get-VMNetworkAdapter -VMName $VmName | ForEach-Object { $_.IPAddresses } |
            Where-Object { $_ -match '^\d{1,3}(?:\.\d{1,3}){3}$' -and $_ -notmatch '^169\.254\.' } |
            Select-Object -First 1
        if (-not $guestIp) { Start-Sleep -Seconds 2 }
    } while (-not $guestIp -and (Get-Date) -lt $deadline)
    if (-not $guestIp) { throw "VM booted but Hyper-V did not report an IPv4 address; port 8640 was not forwarded." }
    & netsh interface portproxy delete v4tov4 listenaddress=127.0.0.1 listenport=8640 2>$null | Out-Null
    & netsh interface portproxy add v4tov4 listenaddress=127.0.0.1 listenport=8640 connectaddress=$guestIp connectport=8640 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not create the localhost:8640 port proxy.' }
}
Write-Host "[+] Hyper-V Gen 2 VM '$VmName' uses root $rootDisk and Ceph OSD disk $osdDisk." -ForegroundColor Green
if ($NoStart) { Write-Host "     Start with: Start-VM -Name '$VmName'" }
