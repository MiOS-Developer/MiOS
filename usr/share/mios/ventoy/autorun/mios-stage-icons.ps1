# AI-hint: Stages MiOS Field artwork onto the mounted Field volumes you select.
# AI-related: usr/share/mios/ventoy/autorun/, usr/share/mios/mios.toml
# MiOS Field artwork. Supply only the mounted Field volumes you intend to style.
[CmdletBinding(SupportsShouldProcess)]
param(
    [ValidatePattern('^([A-Za-z]:?|_)$')][string]$CatDrive,
    [ValidatePattern('^([A-Za-z]:?|_)$')][string]$RepoDrive,
    [ValidatePattern('^([A-Za-z]:?|_)$')][string]$DataDrive,
    [string]$PlatformDirectory
)
$ErrorActionPreference = 'Stop'
$art = Join-Path $PSScriptRoot 'glass'
if (-not (Test-Path -LiteralPath "$art\Theme\PATheme.ini" -PathType Leaf)) { throw 'Missing MiOS Glass assets' }
function Install-MiOSFieldTheme([string]$Directory) {
    $folder = Get-Item -LiteralPath $Directory
    if (!$folder.PSIsContainer -or $folder.LinkType -or !(Test-Path -LiteralPath (Join-Path $folder.FullName 'PortableAppsPlatform.exe') -PathType Leaf)) {
        throw 'Select the PortableApps.com platform folder'
    }
    $oem = Join-Path $folder.FullName 'OEM'
    $target = Join-Path $oem 'Theme'
    if ((Test-Path -LiteralPath $oem) -and (Get-Item -LiteralPath $oem -Force).LinkType) { throw 'Linked OEM folder' }
    if (Test-Path -LiteralPath $target) {
        $old = Get-Item -LiteralPath $target -Force
        if ($old.LinkType -or !$old.PSIsContainer) { throw 'Unexpected theme target' }
    }
    if (!$PSCmdlet.ShouldProcess($target, 'Install MiOS Glass and retain previous OEM theme')) { return }
    [void][IO.Directory]::CreateDirectory($oem)
    $token = [Guid]::NewGuid().ToString('N')
    $stage = Join-Path $oem "MiOS-stage-$token"
    Copy-Item -LiteralPath "$art\Theme" -Destination $stage -Recurse
    foreach ($file in Get-ChildItem -LiteralPath "$art\Theme" -Recurse -File) {
        $rel = $file.FullName.Substring((Get-Item -LiteralPath "$art\Theme").FullName.Length+1)
        if ((Get-FileHash -LiteralPath $file.FullName).Hash -ne (Get-FileHash -LiteralPath (Join-Path $stage $rel)).Hash) { throw "Mismatch in $rel" }
    }
    $prior = Join-Path $oem "Previous-$token"
    if (Test-Path -LiteralPath $target) { [IO.Directory]::Move($target,$prior) }
    try { [IO.Directory]::Move($stage,$target) }
    catch { if (Test-Path -LiteralPath $prior) { [IO.Directory]::Move($prior,$target) }; throw }
    Write-Output "Installed $target"
}
if ($PlatformDirectory) { Install-MiOSFieldTheme $PlatformDirectory }
foreach ($disk in @(@($CatDrive,'Field'),@($RepoDrive,'Repo'),@($DataDrive,'Data'))) {
    if (!$disk[0] -or $disk[0] -eq '_') { continue }
    $letter = $disk[0].TrimEnd(':')
    $name = $disk[1]
    $root = $letter + ':\'
    $vol = Get-Volume -DriveLetter $letter
    if ($vol.FileSystemLabel -ne "MiOS-$name" -or $env:SystemDrive -eq ($letter+':')) { throw "Unexpected target $root" }
    if (!$PSCmdlet.ShouldProcess($root, "Stage MiOS-$name drive icon")) { continue }
    $dir = Join-Path $root 'autorun'
    if ((Test-Path -LiteralPath $dir) -and (Get-Item -LiteralPath $dir -Force).LinkType) { throw 'Linked autorun directory' }
    [void][IO.Directory]::CreateDirectory($dir)
    $icon = Join-Path $dir 'mios.ico'
    if ((Test-Path -LiteralPath $icon) -and (Get-Item -LiteralPath $icon -Force).LinkType) { throw 'Linked icon' }
    Copy-Item -LiteralPath (Join-Path $art ($name.ToLowerInvariant()+'.ico')) -Destination $icon -Force
    $inf = Join-Path $root 'autorun.inf'
    if (!(Test-Path -LiteralPath $inf)) { [IO.File]::WriteAllLines($inf,@('[autorun]','icon=autorun\mios.ico',"label=MiOS-$name"),[Text.Encoding]::ASCII) }
    elseif (!(Select-String -LiteralPath $inf -SimpleMatch 'icon=autorun\mios.ico' -Quiet)) { Write-Warning "Existing $inf preserved. Verify its icon setting." }
    $platform = Join-Path $root 'PortableApps\PortableApps.com'
    if (!$PlatformDirectory -and $name -eq 'Field' -and (Test-Path -LiteralPath "$platform\PortableAppsPlatform.exe")) { Install-MiOSFieldTheme $platform }
}
