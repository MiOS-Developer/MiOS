# AI-hint: Export and stage Windows network/storage INF driver packs, then slipstream them offline with DISM /Add-Driver /Recurse.
# AI-related: usr/share/mios/mios.toml ([windows.driver_pack]), src/mios-rs/mios-tests/src/windows_and_installer/disks_and_media.rs
<#
.SYNOPSIS
    Export-MiOSDrivers.ps1 - stage curated INF driver packs and slipstream them into Windows media offline.
.DESCRIPTION
    Settings come from [windows.driver_pack] in mios.toml (-Config). Stages every INF whose Class is in
    `classes` and whose hardware ids carry a PCI vendor id in `vendor_ids` (Intel, Realtek, MediaTek) under
    -Destination, writes a DriverPaths unattend fragment, and with -Wim mounts each index of the image,
    runs `dism /Add-Driver /Driver:<dest> /Recurse`, and commits. -PlanOnly prints the commands without running them.
    No network access is needed or used.
#>
[CmdletBinding()]
param(
    [string]$Config = (Join-Path $PSScriptRoot '..\..\usr\share\mios\mios.toml'),
    [string]$Source,
    [string]$Destination,
    [string]$Wim,
    [string]$MountDir = (Join-Path ([IO.Path]::GetTempPath()) 'mios-wim-mount'),
    [string]$Dism = 'dism',
    [switch]$PlanOnly
)
$ErrorActionPreference = 'Stop'

function Read-PackConfig {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { throw "config not found: $Path" }
    $cfg = @{ dest = 'M:\drivers'; classes = @(); indices = @(1); recurse = $true; force_unsigned = $false
              unattend_fragment = 'driver-paths.unattend.xml'; vendor_ids = [ordered]@{} }
    $section = ''
    foreach ($line in Get-Content -LiteralPath $Path) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') { $section = $Matches[1]; continue }
        if ($section -notin 'windows.driver_pack', 'windows.driver_pack.vendor_ids') { continue }
        if ($line -notmatch '^\s*([A-Za-z_]+)\s*=\s*(.+?)\s*(#.*)?$') { continue }
        $k = $Matches[1]; $v = $Matches[2]
        if ($section -eq 'windows.driver_pack.vendor_ids') { $cfg.vendor_ids[$k] = $v.Trim('"').ToUpper(); continue }
        if ($v.StartsWith('[')) { $cfg[$k] = @([regex]::Matches($v, '"([^"]*)"|(\d+)') | ForEach-Object { if ($_.Groups[1].Success) { $_.Groups[1].Value } else { [int]$_.Groups[2].Value } }) }
        elseif ($v -in 'true', 'false') { $cfg[$k] = ($v -eq 'true') }
        else { $cfg[$k] = $v.Trim('"').Replace('\\', '\') }
    }
    if ($cfg.vendor_ids.Count -eq 0 -or $cfg.classes.Count -eq 0) { throw "[windows.driver_pack] needs classes and vendor_ids in $Path" }
    $cfg
}

function Get-InfFacts {
    param([string]$InfPath)
    $text = Get-Content -LiteralPath $InfPath -Raw
    $class = if ($text -match '(?im)^\s*Class\s*=\s*"?([A-Za-z0-9_]+)') { $Matches[1] } else { '' }
    $vens = @([regex]::Matches($text, '(?i)(?:PCI|USB)\\VEN_([0-9A-F]{4})') | ForEach-Object { $_.Groups[1].Value.ToUpper() } | Select-Object -Unique)
    [pscustomobject]@{ Path = $InfPath; Class = $class; Vendors = $vens }
}

function Select-PackDrivers {
    param([string]$Root, $Cfg)
    $allowed = @($Cfg.vendor_ids.Values)
    foreach ($inf in Get-ChildItem -LiteralPath $Root -Filter *.inf -Recurse -File) {
        $f = Get-InfFacts $inf.FullName
        if ($f.Class -notin $Cfg.classes) { continue }
        if (-not ($f.Vendors | Where-Object { $_ -in $allowed })) { continue }
        $f
    }
}

function Export-PackDrivers {
    param([string]$Root, [string]$Dest, $Cfg)
    New-Item -Path $Dest -ItemType Directory -Force | Out-Null
    $staged = @()
    foreach ($f in Select-PackDrivers -Root $Root -Cfg $Cfg) {
        $dir = Split-Path -Parent $f.Path
        $target = Join-Path $Dest (Split-Path -Leaf $dir)
        if (-not (Test-Path -LiteralPath $target)) { Copy-Item -LiteralPath $dir -Destination $target -Recurse }
        $staged += $target
    }
    $staged | Select-Object -Unique
}

function New-DriverPathsFragment {
    param([string]$Dest, [string]$OutFile)
    $xml = @"
<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend">
  <settings pass="offlineServicing">
    <component name="Microsoft-Windows-PnpCustomizationsNonWinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <DriverPaths>
        <PathAndCredentials wcm:action="add" wcm:keyValue="1" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
          <Path>$Dest</Path>
        </PathAndCredentials>
      </DriverPaths>
    </component>
  </settings>
</unattend>
"@
    Set-Content -LiteralPath $OutFile -Value $xml -Encoding UTF8
}

function Get-DismPlan {
    param([string]$WimPath, [string]$Mount, [string]$Dest, $Cfg)
    foreach ($i in $Cfg.indices) {
        ,@('/Mount-Image', "/ImageFile:$WimPath", "/Index:$i", "/MountDir:$Mount")
        $add = @("/Image:$Mount", '/Add-Driver', "/Driver:$Dest")
        if ($Cfg.recurse) { $add += '/Recurse' }
        if ($Cfg.force_unsigned) { $add += '/ForceUnsigned' }
        ,$add
        ,@('/Unmount-Image', "/MountDir:$Mount", '/Commit')
    }
}

$cfg = Read-PackConfig -Path $Config
if (-not $Destination) { $Destination = $cfg.dest }
if ($Source) {
    $staged = @(Export-PackDrivers -Root $Source -Dest $Destination -Cfg $cfg)
    New-DriverPathsFragment -Dest $Destination -OutFile (Join-Path $Destination $cfg.unattend_fragment)
    Write-Host "[Export-MiOSDrivers] staged $($staged.Count) driver package(s) at $Destination"
} else {
    New-Item -Path $Destination -ItemType Directory -Force | Out-Null
    Write-Host "[Export-MiOSDrivers] no -Source given; driver repository at $Destination"
}
if ($Wim) {
    foreach ($args_ in (Get-DismPlan -WimPath $Wim -Mount $MountDir -Dest $Destination -Cfg $cfg)) {
        Write-Host "[Export-MiOSDrivers] $Dism $($args_ -join ' ')"
        if ($PlanOnly) { continue }
        & $Dism @args_
        if ($LASTEXITCODE -ne 0) { throw "dism failed ($LASTEXITCODE): $($args_ -join ' ')" }
    }
}
