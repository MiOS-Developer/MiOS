# AI-hint: Runs Set-MiOSWallpaper.ps1 under PowerShell on Linux with the registry and the Windows folders replaced by stand-ins, and prints every registry write. Fixture of the Rust row "the wallpaper script".
# AI-related: src/mios-rs/mios-tests/src/windows_and_installer/powershell.rs, usr/share/mios/windows/Set-MiOSWallpaper.ps1
param([string]$Tree, [string]$Mode, [string]$Set)   # $Set: words that change the stand-in machine
$ErrorActionPreference = 'Stop'
$env:USERPROFILE = "$Tree/home"
$env:LOCALAPPDATA = 'C:\Users\person\AppData\Local'
$global:FakeTree = "$Tree/"
$global:FakeLog = [Collections.Generic.List[string]]::new()
$global:FakeUsers = 'HKEY_USERS\.DEFAULT', 'HKEY_USERS\S-1-5-21-1-1000'
$global:FakeBroken = if ($Set -match 'broken-hive') { "Registry::$($FakeUsers[0])\*" } else { '' }
$global:FakeKeys = @{ 'Registry::HKEY_USERS' = @{} }
if ($Set -match 'switched-off') {
    $FakeKeys['HKLM:\SOFTWARE\MiOS'] = @{}
    $FakeKeys['HKLM:\SOFTWARE\MiOS\Wallpaper'] = @{ Enabled = 0 }
}
$global:FakeFiles = @()
if ($Set -match 'webview') {
    $edge = 'Microsoft\EdgeWebView\Application'
    $global:FakeFiles = "C:\Program Files (x86)\$edge\1.0\msedgewebview2.exe", "C:\Program Files (x86)\$edge\1.0\setup.exe",
        "C:\Program Files (x86)\$edge\1.1\msedgewebview2.exe", "C:\Program Files\$edge\1.0\msedgewebview2.exe",
        "$env:LOCALAPPDATA\$edge\2.0\msedgewebview2.exe"
}

function Test-Path {
    [CmdletBinding()] param([Parameter(Position = 0)][string]$Path, [string]$LiteralPath)
    $at = "$Path$LiteralPath"
    if ($global:FakeBroken -and $at -like $global:FakeBroken) { throw "the hive $at cannot be read" }
    if ($at.StartsWith($global:FakeTree)) { return [IO.File]::Exists($at) }
    return $global:FakeKeys.ContainsKey($at) -or [bool]@($global:FakeFiles | Where-Object { $_.StartsWith("$at\") })
}
function New-Item {
    [CmdletBinding()] param([string]$Path, [switch]$Force)
    if (-not $global:FakeKeys.ContainsKey($Path)) { $global:FakeKeys[$Path] = @{} }
}
function Write-Value([string]$Path, [string]$Name, $Value, [string]$Type) {
    $lost = if ($global:FakeKeys.ContainsKey($Path)) { '' } else { ' in a missing key' }
    $global:FakeLog.Add(("WRITE$lost", $Path, $Name, $Type, $Value) -join '|')
}
function Set-ItemProperty {
    [CmdletBinding()] param([string]$Path, [string]$Name, $Value, [string]$Type, [switch]$Force)
    Write-Value $Path $Name $Value $Type
}
function New-ItemProperty {
    [CmdletBinding()] param([string]$Path, [string]$Name, $Value, [string]$PropertyType, [switch]$Force)
    Write-Value $Path $Name $Value $PropertyType
}
function Get-ItemProperty {
    [CmdletBinding()] param([string]$Path, [string]$Name)
    if ($global:FakeKeys[$Path].ContainsKey($Name)) { return [pscustomobject]@{ $Name = $global:FakeKeys[$Path][$Name] } }
}
function Get-ChildItem {
    [CmdletBinding()] param([Parameter(Position = 0)][string]$Path, [string]$Filter, [switch]$Recurse, [switch]$File)
    if ($Path -eq 'Registry::HKEY_USERS') { return $global:FakeUsers | ForEach-Object { [pscustomobject]@{ Name = $_ } } }
    # A link inside the folder can show the same file twice.
    $found = @($global:FakeFiles | Where-Object { $_.StartsWith("$Path\") -and ($_ -split '\\')[-1] -like $Filter })
    return $found + $found | ForEach-Object { [pscustomobject]@{ FullName = $_ } }
}

# The script looks for this file one folder too low, so it finds the settings only when its caller has loaded it.
. "$Tree/installation/mios-common.ps1"
& "$Tree/usr/share/mios/windows/Set-MiOSWallpaper.ps1" -Mode $Mode
$FakeLog
