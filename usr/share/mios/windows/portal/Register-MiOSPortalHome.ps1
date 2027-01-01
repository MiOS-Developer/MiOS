# AI-hint: MiOS Portal as the Xbox mode home app: from portal-home.json (render_spec.py portal_home_config: [windows.xbox.portal_home] + the mios-portal-winpack launch line) lays out the MiOS.PortalHome loose package in home_dir (the launcher mios-portal-home.cs compiled with the inbox .NET Framework csc, its mios-portal-home.json, logo PNGs drawn with System.Drawing from the Portal's window icon or a solid tile_color square, AppxManifest.xml: full trust Windows.FullTrustApplication, the windows.gamingApp app extension, runFullTrust + unvirtualizedResources + the Microsoft.appCategory.gamingHome_8wekyb3d8bbwe custom capability, desktop6 file/registry write virtualization disabled; CustomCapability.SCCD: AllowAny under the development catalog FFFF, which Add-AppxPackage requires even in Developer Mode) and registers it for the CURRENT user (Add-AppxPackage -Register). Idempotent; -LayoutOnly (SYSTEM, the image's SetupComplete stage), -RegisterOnly (the desktop user, MiOS-Xbox.Provision.ps1 -Stage Hydrate), -Unregister, -RenderManifestTo (writes only the manifest). Refuses (exit 3) while Developer Mode is off unless -EnableDeveloperMode is given in an elevated process. Windows PowerShell 5.1.
# AI-related: usr/share/mios/windows/portal/mios-portal-home.cs, usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/answer.py, usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1, usr/share/mios/mios.toml ([windows.xbox.portal_home]), src/mios-rs/mios-tests/src/xbox/portal-home.ps1
#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$ConfigPath,   # portal-home.json ([windows.xbox.portal_home].config_path in the image)
    [switch]$LayoutOnly,            # write home_dir only (needs write access there: SYSTEM / an administrator)
    [switch]$RegisterOnly,          # register an existing layout for the current user only
    [switch]$Unregister,            # remove the current user's registration (with -LayoutOnly: also the layout)
    [switch]$EnableDeveloperMode,   # turn Developer Mode on when it is off (elevated only)
    [string]$PortalDir,             # override portal_dir (a live host's own Portal install folder)
    [string]$LauncherSource,        # override launcher_source (default: the config's, else beside this script)
    [string]$RenderManifestTo,      # write AppxManifest.xml here and stop (no Windows change)
    [switch]$SetHome,               # after registering: make the package the gaming home (HKCU; HKLM too when elevated)
    [switch]$HomeOnly,              # only re-assert the gaming home (the guard tasks); never lays out or registers
    [switch]$InstallGuard,          # desktop-user registration; elevated maintenance must use -GuardOnly. Register \MiOS\ tasks that run -HomeOnly at logon (and at startup as SYSTEM when elevated)
    [switch]$Watch,                 # with -HomeOnly: stay running and re-assert the home within WatchSeconds of any change
    [int]$WatchSeconds = 5,
    [string]$GuardUser,             # desktop user; elevated -GuardOnly preserves the existing task user or requires this
    [switch]$GuardOnly              # make the package the home and install the guards; never lays out or registers (an
                                    # administrator run for the desktop user: no stray registration for the admin account)
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

# Windows contract facts (not operator-tunable): what makes Xbox mode list a packaged app as a home app.
$GamingExtension = 'windows.gamingApp'
$GamingCapability = 'Microsoft.appCategory.gamingHome_8wekyb3d8bbwe'
$DevModeKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock'
$DevModeValue = 'AllowDevelopmentWithoutDevLicense'
$MinVersion = '10.0.19041.0'      # unvirtualizedResources + desktop6 virtualization switches
$MaxVersionTested = '10.0.26100.0'
$PackageVersion = '1.0.0.0'        # a loose layout re-registers in place (-ForceUpdateFromAnyVersion): never bumped
$Logos = [ordered]@{ 'Square44x44Logo.png' = @(44, 44); 'Square150x150Logo.png' = @(150, 150)
                     'Wide310x150Logo.png' = @(310, 150); 'StoreLogo.png' = @(50, 50) }
$ExitBadInput = 2
$ExitNoDeveloperMode = 3
# What Xbox mode (the full screen experience) boots into: Gaming-Configuration, per user and machine-wide. A sign-in
# can put the per-user value back to the Xbox app, and the machine value is what a new account starts from, so the
# home is written to both and the guard tasks write it again at every logon and startup.
$GamingConfigKey = 'Software\Microsoft\Windows\CurrentVersion\GamingConfiguration'
$GuardTaskPath = '\MiOS\'
$SystemGuardDir = 'MiOS\portal-home'   # under %ProgramFiles%: the SYSTEM guard's own script and config (admin-only)
$XboxAutostartPattern = '(?i)XboxPcApp|XboxPcTray|Microsoft\.GamingApp'
$XboxStartupFamilies = @('Microsoft.GamingApp_8wekyb3d8bbwe')   # packages whose StartupTask opens the Xbox app at sign-in
$GuardTasks = @{ User = 'MiOS-PortalHome-Guard-User'; System = 'MiOS-PortalHome-Guard-System' }
# Portal shell mode (config.portal_shell): the desktop user's own Winlogon Shell runs this script from home_dir instead
# of Explorer. A per-user Policies\System\Shell value wins over Winlogon\Shell (a leftover one kept the X570 on
# Explorer, 2026-12-13), so it is removed (recorded first); removing it needs an administrator run (-GuardOnly).
$ShellScriptName = 'MiOS-PortalShell.ps1'
$WinlogonKey = 'Software\Microsoft\Windows NT\CurrentVersion\Winlogon'
$PolicySystemKey = 'Software\Microsoft\Windows\CurrentVersion\Policies\System'
$ShellScriptBody = @'
# MiOS Portal shell (the desktop user's Winlogon Shell, written by Register-MiOSPortalHome.ps1): starts what Explorer
# would have started (HKCU Run), gates startup on a healthy launcher + config, honors an explicit desktop recovery flag,
# keeps the kiosk Portal home running, and falls back to Explorer if the Portal home exits within 20 s three times in a
# row. Log: %LOCALAPPDATA%\MiOS\portal-shell.log
$ErrorActionPreference = 'Continue'
$log = Join-Path $env:LOCALAPPDATA 'MiOS\portal-shell.log'
function Log($m) { try { $d = Split-Path -Parent $log; if ($d -and -not (Test-Path -LiteralPath $d)) { New-Item -ItemType Directory -Path $d -Force | Out-Null }; Add-Content -LiteralPath $log -Value ('{0} {1}' -f [DateTime]::UtcNow.ToString('o'), $m) } catch {} }
$launcher = Join-Path $PSScriptRoot '__LAUNCHER__'
$launcherCfg = Join-Path $PSScriptRoot ([IO.Path]::GetFileNameWithoutExtension('__LAUNCHER__') + '.json')
$desktopFlag = Join-Path $env:LOCALAPPDATA 'MiOS\portal-shell-desktop.flag'
Log "shell start ($env:USERNAME)"
try {
    $run = Get-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -ErrorAction Stop
    foreach ($p in @($run.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' })) {
        try { Start-Process -FilePath 'cmd.exe' -ArgumentList '/d', '/c', ('start "" ' + [string]$p.Value) -WindowStyle Hidden; Log "run $($p.Name)" }
        catch { Log "run $($p.Name) failed: $($_.Exception.Message)" }
    }
} catch { Log "no HKCU Run: $($_.Exception.Message)" }
$healthy = $true
if (Test-Path -LiteralPath $desktopFlag) {
    Log 'explicit desktop recovery flag present; launching Explorer'
    try { Remove-Item -LiteralPath $desktopFlag -Force -ErrorAction SilentlyContinue } catch {}
    $healthy = $false
} elseif (-not (Test-Path -LiteralPath $launcher) -or -not (Test-Path -LiteralPath $launcherCfg)) {
    Log "unhealthy Portal home package (missing launcher or config under $PSScriptRoot)"
    $healthy = $false
} else {
    try {
        $cfgObj = Get-Content -LiteralPath $launcherCfg -Raw -Encoding UTF8 | ConvertFrom-Json
        if (-not $cfgObj.portal_exe -or -not (Test-Path -LiteralPath ([string]$cfgObj.portal_exe))) {
            Log "unhealthy Portal home config: portal_exe missing ($($cfgObj.portal_exe))"
            $healthy = $false
        }
    } catch {
        Log "unhealthy Portal home config JSON: $($_.Exception.Message)"
        $healthy = $false
    }
}
$fails = 0
while ($healthy) {
    if (Test-Path -LiteralPath $desktopFlag) {
        Log 'explicit desktop recovery requested; switching to Explorer'
        try { Remove-Item -LiteralPath $desktopFlag -Force -ErrorAction SilentlyContinue } catch {}
        break
    }
    if (-not (Test-Path -LiteralPath $launcher)) { Log "no launcher at $launcher"; break }
    $t0 = Get-Date
    try { $p = Start-Process -FilePath $launcher -PassThru; Log "portal home started (pid $($p.Id))"; $p.WaitForExit() }
    catch { Log "portal home failed: $($_.Exception.Message)" }
    if (((Get-Date) - $t0).TotalSeconds -lt 20) { $fails++ } else { $fails = 0 }
    if ($fails -ge 3) { Log 'the Portal home exits at once, three times in a row'; break }
    Start-Sleep -Seconds 2
}
Log 'falling back to Explorer'
Start-Process -FilePath (Join-Path $env:SystemRoot 'explorer.exe')
'@

function Fail([string]$Message, [int]$Code) {
    Write-Error -Message "Register-MiOSPortalHome: $Message" -ErrorAction Continue
    exit $Code
}
function Read-Config {
    if (-not (Test-Path -LiteralPath $ConfigPath)) { Fail "$ConfigPath missing (render it: render_spec.py --portal-home-config)" $ExitBadInput }
    $c = Get-Content -LiteralPath $ConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([string]$c.schema -ne 'mios-portal-home/1') { Fail "$ConfigPath is not a mios-portal-home/1 config" $ExitBadInput }
    foreach ($k in 'name', 'publisher', 'publisher_display_name', 'family', 'app_id', 'aumid', 'display_name',
                   'description', 'home_dir', 'tile_color', 'csc', 'portal_dir', 'portal_exe', 'launcher_source') {
        if (-not $c.PSObject.Properties[$k] -or -not [string]$c.$k) { Fail "$ConfigPath has no $k" $ExitBadInput }
    }
    if (@($c.portal_args).Count -lt 1) { Fail "$ConfigPath has no portal_args" $ExitBadInput }
    if ($PortalDir) {
        # re-root the Portal launch line at this host's install folder
        $old = ([string]$c.portal_dir).TrimEnd('\')
        $new = $PortalDir.TrimEnd('\')
        $swap = { param($v) if ($v.StartsWith($old + '\', [StringComparison]::OrdinalIgnoreCase)) { $new + $v.Substring($old.Length) } else { $v } }
        $c.portal_exe = & $swap ([string]$c.portal_exe)
        $c.portal_args = @(@($c.portal_args) | ForEach-Object { & $swap ([string]$_) })
        if ([string]$c.portal_icon) { $c.portal_icon = & $swap ([string]$c.portal_icon) }
        $c.portal_dir = $new
    }
    return $c
}
function Esc([string]$Value) { return [System.Security.SecurityElement]::Escape($Value) }
function Get-ExeName($c) { return [IO.Path]::GetFileNameWithoutExtension(([string]$c.launcher_source -split '\\')[-1]) + '.exe' }
function Get-Manifest($c) {
    $exe = Get-ExeName $c
    $n = Esc $c.display_name; $d = Esc $c.description
    return @"
<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap3="http://schemas.microsoft.com/appx/manifest/uap/windows10/3"
         xmlns:uap4="http://schemas.microsoft.com/appx/manifest/uap/windows10/4"
         xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
         xmlns:desktop6="http://schemas.microsoft.com/appx/manifest/desktop/windows10/6"
         IgnorableNamespaces="uap uap3 uap4 rescap desktop6">
  <Identity Name="$(Esc $c.name)" Publisher="$(Esc $c.publisher)" Version="$PackageVersion" ProcessorArchitecture="neutral" />
  <Properties>
    <DisplayName>$n</DisplayName>
    <PublisherDisplayName>$(Esc $c.publisher_display_name)</PublisherDisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
    <desktop6:FileSystemWriteVirtualization>disabled</desktop6:FileSystemWriteVirtualization>
    <desktop6:RegistryWriteVirtualization>disabled</desktop6:RegistryWriteVirtualization>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="$MinVersion" MaxVersionTested="$MaxVersionTested" />
  </Dependencies>
  <Resources>
    <Resource Language="$(Esc $(if ($c.PSObject.Properties['language'] -and [string]$c.language) { [string]$c.language } else { 'en-us' }))" />
  </Resources>
  <Applications>
    <Application Id="$(Esc $c.app_id)" Executable="$(Esc $exe)" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="$n" Description="$d" BackgroundColor="$(Esc $c.tile_color)"
                          Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png">
        <uap:DefaultTile Wide310x150Logo="Assets\Wide310x150Logo.png" />
      </uap:VisualElements>
      <Extensions>
        <uap3:Extension Category="windows.appExtension">
          <uap3:AppExtension Name="$GamingExtension" Id="$(Esc $c.app_id)" DisplayName="$n" Description="$d" PublicFolder="Public" />
        </uap3:Extension>
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <rescap:Capability Name="unvirtualizedResources" />
    <uap4:CustomCapability Name="$GamingCapability" />
  </Capabilities>
</Package>
"@
}
# Measured on the X570 (build 29704, Developer Mode on, 2026-12-12): Add-AppxPackage -Register refuses a custom capability
# with 0x80073CF6 unless the package root holds CustomCapability.SCCD, even in Developer Mode. Developer Mode accepts an
# unsigned SCCD that authorizes any entity (AllowAny) under the development catalog FFFF; the Store would need a signed one.
function Get-Sccd {
    return @"
<?xml version="1.0" encoding="utf-8"?>
<CustomCapabilityDescriptor xmlns="http://schemas.microsoft.com/appx/2018/sccd" xmlns:s="http://schemas.microsoft.com/appx/2018/sccd">
  <CustomCapabilities>
    <CustomCapability Name="$GamingCapability"></CustomCapability>
  </CustomCapabilities>
  <AuthorizedEntities AllowAny="true"/>
  <Catalog>FFFF</Catalog>
</CustomCapabilityDescriptor>
"@
}
function Write-IfChanged([string]$Path, [string]$Text) {
    if ((Test-Path -LiteralPath $Path) -and ([IO.File]::ReadAllText($Path) -ceq $Text)) { return $false }
    [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding $false))
    return $true
}
function Test-DeveloperMode {
    try { return ([int](Get-ItemProperty -Path $DevModeKey -Name $DevModeValue -ErrorAction Stop).$DevModeValue -eq 1) } catch { return $false }
}
function Test-Elevated {
    try { return ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) } catch { return $false }
}
function Assert-DeveloperMode {
    if (Test-DeveloperMode) { return }
    if (-not $EnableDeveloperMode) {
        Fail ("Developer Mode is off ($DevModeKey $DevModeValue != 1): the $GamingCapability custom capability installs only in " +
              "Developer Mode. Turn it on (Settings > System > For developers), or re-run elevated with -EnableDeveloperMode.") $ExitNoDeveloperMode
    }
    if (-not (Test-Elevated)) { Fail 'Developer Mode is off and -EnableDeveloperMode needs an elevated (administrator) PowerShell to turn it on' $ExitNoDeveloperMode }
    if (-not (Test-Path -LiteralPath $DevModeKey)) { New-Item -Path $DevModeKey | Out-Null }   # forced, it would empty an existing key
    New-ItemProperty -Path $DevModeKey -Name $DevModeValue -PropertyType DWord -Value 1 -Force | Out-Null
    Write-Output "Developer Mode turned on ($DevModeKey $DevModeValue = 1)"
}
function Save-Logos($c, [string]$Dir) {
    Add-Type -AssemblyName System.Drawing
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    $hex = ([string]$c.tile_color).TrimStart('#')
    $bg = [System.Drawing.Color]::FromArgb(255, [Convert]::ToInt32($hex.Substring(0, 2), 16), [Convert]::ToInt32($hex.Substring(2, 2), 16), [Convert]::ToInt32($hex.Substring(4, 2), 16))
    $icon = [string]$c.portal_icon
    foreach ($name in $Logos.Keys) {
        $w = $Logos[$name][0]; $h = $Logos[$name][1]
        $bmp = New-Object System.Drawing.Bitmap $w, $h
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $g.Clear($bg)
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            if ($icon -and (Test-Path -LiteralPath $icon)) {
                $side = [int]([Math]::Min($w, $h) * 0.75)
                # .NET Framework's Icon.ToBitmap throws on a PNG-compressed frame (the 256 px one in Firefox icons):
                # take the largest frame that converts, else keep the solid tile
                foreach ($px in 256, 128, 64, 48, 32) {
                    $ico = $null; $img = $null
                    try {
                        $ico = New-Object System.Drawing.Icon $icon, $px, $px
                        $img = $ico.ToBitmap()
                        $g.DrawImage($img, [int](($w - $side) / 2), [int](($h - $side) / 2), $side, $side)
                        break
                    } catch { continue } finally { if ($img) { $img.Dispose() }; if ($ico) { $ico.Dispose() } }
                }
            }
            $bmp.Save((Join-Path $Dir $name), [System.Drawing.Imaging.ImageFormat]::Png)
        } finally { $g.Dispose(); $bmp.Dispose() }
    }
}
function Install-Layout($c) {
    $home_ = [string]$c.home_dir
    New-Item -ItemType Directory -Force -Path $home_, (Join-Path $home_ 'Public') | Out-Null
    $src = if ($LauncherSource) { $LauncherSource } elseif (Test-Path -LiteralPath ([string]$c.launcher_source)) { [string]$c.launcher_source } else { Join-Path $PSScriptRoot (([string]$c.launcher_source -split '\\')[-1]) }
    if (-not (Test-Path -LiteralPath $src)) { Fail "launcher source $src missing" $ExitBadInput }
    if (-not (Test-Path -LiteralPath ([string]$c.csc))) { Fail "the inbox C# compiler $($c.csc) is missing (.NET Framework 4)" $ExitBadInput }
    $exe = Join-Path $home_ (Get-ExeName $c)
    $stamp = "$exe.sha256"
    $sha = (Get-FileHash -LiteralPath $src -Algorithm SHA256).Hash.ToLowerInvariant()
    if (-not (Test-Path -LiteralPath $exe) -or -not (Test-Path -LiteralPath $stamp) -or ([IO.File]::ReadAllText($stamp).Trim() -ne $sha)) {
        $out = & ([string]$c.csc) /nologo /target:winexe /platform:anycpu /optimize+ /r:System.Runtime.Serialization.dll "/out:$exe" $src 2>&1
        if ($LASTEXITCODE -ne 0) { Fail ("csc exited $LASTEXITCODE`: " + ($out -join ' ')) $ExitBadInput }
        [IO.File]::WriteAllText($stamp, $sha)
        Write-Output "compiled $exe"
    }
    $companions = @(@($c.companions) | Where-Object { $_ } | ForEach-Object { [ordered]@{ aumid = [string]$_.aumid; args = [string]$_.args } })
    $launch = [ordered]@{ portal_exe = [string]$c.portal_exe; portal_args = @($c.portal_args | ForEach-Object { [string]$_ }); aumid = [string]$c.aumid; companions = $companions }
    if (Write-IfChanged (Join-Path $home_ ([IO.Path]::GetFileNameWithoutExtension($exe) + '.json')) ($launch | ConvertTo-Json -Depth 3)) { Write-Output 'wrote the launcher config' }
    $assets = Join-Path $home_ 'Assets'
    Save-Logos $c $assets   # same inputs, same pixels: redrawn every run, so a changed icon or tile colour lands
    if (Write-IfChanged (Join-Path $home_ 'AppxManifest.xml') (Get-Manifest $c)) { Write-Output 'wrote AppxManifest.xml' }
    if (Write-IfChanged (Join-Path $home_ 'CustomCapability.SCCD') (Get-Sccd)) { Write-Output 'wrote CustomCapability.SCCD' }
    if ($c.PSObject.Properties['portal_shell'] -and [bool]$c.portal_shell) {
        if (Write-IfChanged (Join-Path $home_ $ShellScriptName) ($ShellScriptBody.Replace('__LAUNCHER__', [IO.Path]::GetFileName($exe)))) { Write-Output "wrote $ShellScriptName" }
    }
}
function Register-Package($c) {
    $manifest = Join-Path ([string]$c.home_dir) 'AppxManifest.xml'
    Assert-DeveloperMode
    if (-not (Test-Path -LiteralPath $manifest)) { Fail "$manifest missing (lay the package out first: -LayoutOnly as an administrator)" $ExitBadInput }
    # per-user record of what was registered: the manifest's sha256 and where (a re-layout re-registers in place)
    $sha = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()
    $recDir = Join-Path $env:LOCALAPPDATA 'MiOS'
    $rec = Join-Path $recDir 'portal-home.registered'
    $have = Get-AppxPackage -Name ([string]$c.name) -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($have -and $have.InstallLocation -and (Test-Path -LiteralPath $rec) -and ([IO.File]::ReadAllText($rec).Trim() -eq $sha) -and
        ([IO.Path]::GetFullPath([string]$have.InstallLocation).TrimEnd('\') -ieq [IO.Path]::GetFullPath([string]$c.home_dir).TrimEnd('\'))) {
        Write-Output "$($c.aumid) already registered"
        return
    }
    Add-AppxPackage -Register $manifest -ForceApplicationShutdown -ForceUpdateFromAnyVersion
    if (-not (Get-AppxPackage -Name ([string]$c.name) -ErrorAction SilentlyContinue)) { Fail "$($c.name) is not registered after Add-AppxPackage" 1 }
    New-Item -ItemType Directory -Force -Path $recDir | Out-Null
    [IO.File]::WriteAllText($rec, $sha)
    Write-Output "registered $($c.aumid) for $([Security.Principal.WindowsIdentity]::GetCurrent().Name)"
}

# Resolve identity before guard maintenance changes anything. An elevated caller is not evidence of which desktop
# owns the guard: retain its existing principal, or require an explicit user on first installation.
function Get-CallerIdentity { return [Security.Principal.WindowsIdentity]::GetCurrent() }
function Get-AccountSid([string]$Account) {
    if ($Account -match '^S-1-') { return (New-Object Security.Principal.SecurityIdentifier($Account)).Value }
    return (New-Object Security.Principal.NTAccount($Account)).Translate([Security.Principal.SecurityIdentifier]).Value
}
function Test-DesktopCaller {
    $caller = Get-CallerIdentity
    if ($caller.IsSystem) { return $false }
    return (-not $GuardUser -or (Get-AccountSid $GuardUser) -eq $caller.User.Value)
}
function Resolve-GuardUser {
    $user = $GuardUser
    $elevated = Test-Elevated
    if (-not $user -and $elevated) {
        $existing = Get-ScheduledTask -TaskPath $GuardTaskPath -TaskName $GuardTasks.User -ErrorAction SilentlyContinue
        if ($existing) { $user = [string]$existing.Principal.UserId }
        if (-not $user) { Fail 'Elevated guard installation requires -GuardUser for the desktop user when no User guard exists.' $ExitBadInput }
    }
    $caller = Get-CallerIdentity
    if (-not $user) { $user = $caller.Name }
    $sid = Get-AccountSid $user
    if ($sid -in @('S-1-5-18', 'S-1-5-19', 'S-1-5-20')) { Fail 'The User guard requires a desktop account, not a service account.' $ExitBadInput }
    if (-not $elevated -and $sid -ne $caller.User.Value) { Fail 'Installing another desktop user guard requires elevation and -GuardOnly.' $ExitBadInput }
    return $sid
}

function Test-HomeHealthy($c, [bool]$Machine) {
    # The home is only pointed at a package that is installed and healthy: a broken one would boot into nothing.
    $pkg = if ($Machine) { Get-AppxPackage -AllUsers -Name ([string]$c.name) -ErrorAction SilentlyContinue | Select-Object -First 1 }
           else { Get-AppxPackage -Name ([string]$c.name) -ErrorAction SilentlyContinue | Select-Object -First 1 }
    return [bool]($pkg -and ([string]$pkg.Status -in @('', 'Ok')) -and $pkg.InstallLocation -and (Test-Path -LiteralPath ([string]$pkg.InstallLocation)))
}
function Set-GamingHome($c, [switch]$Quiet) {
    if ($c.PSObject.Properties['set_home'] -and -not [bool]$c.set_home) {
        Write-Output "$ConfigPath does not make $($c.aumid) the gaming home ([windows.xbox.xbox].home_app names another app)"
        return
    }
    $elevated = Test-Elevated
    $hives = @()
    # SYSTEM has no desktop session: its HKCU is not a person's, so it writes only the machine value.
    # Another user's HKCU and profile settings are applied by their logon guard, never in the admin's context.
    if (Test-DesktopCaller) { $hives += 'HKCU' }
    if ($elevated) { $hives += 'HKLM' }
    foreach ($hive in $hives) {
        if (-not (Test-HomeHealthy $c ($hive -eq 'HKLM'))) { Write-Output "$($c.name) is not installed and healthy; $hive gaming home left as it is"; continue }
        $key = "${hive}:\$GamingConfigKey"
        # New-Item -Force on an existing registry key recreates it EMPTY (every value and subkey gone): create only
        # when absent. The read goes through PSObject.Properties: a missing value must not throw under StrictMode.
        if (-not (Test-Path -LiteralPath $key)) { New-Item -Path $key | Out-Null }
        $was = $null
        $item = Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue
        if ($item -and $item.PSObject.Properties['GamingHomeApp']) { $was = [string]$item.GamingHomeApp }
        if ($was -ne [string]$c.aumid) {
            Set-ItemProperty -LiteralPath $key -Name GamingHomeApp -Value ([string]$c.aumid) -Type String
            Write-Output "$hive GamingHomeApp: '$was' -> '$($c.aumid)'"
        }
        if ($c.PSObject.Properties['start_on_startup'] -and [bool]$c.start_on_startup) {
            Set-ItemProperty -LiteralPath $key -Name StartupToGamingHome -Value 1 -Type DWord
        }
    }
    if (-not $elevated -and -not $Quiet) { Write-Output 'not elevated: the machine-wide (HKLM) gaming home is left to an administrator run' }
    Remove-XboxAutostart $c
    if (-not $Quiet) { Set-MiOSPalette $c; Set-PortalShell $c }   # once per run, never on every watch cycle
}
# The registry root of the desktop user whose shell is set: HKCU, or with -GuardUser in an elevated run that user's
# loaded hive (an administrator's own HKCU is not the desktop user's). SYSTEM has no desktop hive: $null.
function Get-DesktopHive {
    if ($GuardUser -and (Test-Elevated)) {
        $sid = Get-AccountSid $GuardUser
        $hive = "Registry::HKEY_USERS\$sid"
        if (Test-Path -LiteralPath $hive) { return $hive }
        Write-Warning "$GuardUser is not signed in (HKEY_USERS\$sid not loaded); their shell is left as it is"
        return $null
    }
    if ([Security.Principal.WindowsIdentity]::GetCurrent().IsSystem) { return $null }
    return 'HKCU:'
}
function Get-PortalShellCommand($c) {
    $conhost = Join-Path $env:SystemRoot 'System32\conhost.exe'
    $ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    return ('"{0}" --headless "{1}" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{2}"' -f $conhost, $ps, (Join-Path ([string]$c.home_dir) $ShellScriptName))
}
# Recognize only stock Explorer or exact approved MiOS-owned portal-shell command forms (legacy
# C:\Program Files\MiOS\portal-shell\MiOS-PortalShell.ps1 and current home_dir / %LOCALAPPDATA%\MiOS\PortalHome);
# never match substring hits (e.g. .bak or unrelated commands) or overwrite arbitrary user-configured shells.
function Test-MiOSOwnedShell([string]$ShellValue, [string]$HomeDir) {
    $v = ($ShellValue -as [string]).Trim()
    if (-not $v) { return $false }
    $conhost = Join-Path $env:SystemRoot 'System32\conhost.exe'
    $ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $ownedScripts = @(
        'C:\Program Files\MiOS\portal-shell\MiOS-PortalShell.ps1',
        (Join-Path $HomeDir $ShellScriptName)
    )
    if ($env:LOCALAPPDATA) {
        $ownedScripts += (Join-Path $env:LOCALAPPDATA "MiOS\PortalHome\$ShellScriptName")
    }
    foreach ($s in $ownedScripts) {
        $exactConhost = ('"{0}" --headless "{1}" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{2}"' -f $conhost, $ps, $s)
        $exactConhostShort = ('conhost.exe --headless powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}"' -f $s)
        $exactPs = ('"{0}" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{1}"' -f $ps, $s)
        $exactPsWindow = ('"{0}" -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{1}"' -f $ps, $s)
        if ($v -ieq $exactConhost -or $v -ieq $exactConhostShort -or $v -ieq $exactPs -or $v -ieq $exactPsWindow) {
            return $true
        }
    }
    return $false
}
function Test-MiOSOwnedOrStockShell([string]$ShellValue, [string]$HomeDir) {
    $v = ($ShellValue -as [string]).Trim()
    if (-not $v) { return $true }
    $norm = $v.Trim('"')
    $explorer = Join-Path $env:SystemRoot 'explorer.exe'
    if ($norm -ieq 'explorer.exe' -or $norm -ieq $explorer -or $norm -ieq '%SystemRoot%\explorer.exe') { return $true }
    return (Test-MiOSOwnedShell $v $HomeDir)
}
# Portal shell mode (config.portal_shell): no Xbox full screen experience; the Portal is the desktop user's shell.
function Set-PortalShell($c) {
    if (-not ($c.PSObject.Properties['portal_shell'] -and [bool]$c.portal_shell)) { return }
    $hive = Get-DesktopHive
    if (-not $hive) { return }
    $home_ = [string]$c.home_dir
    $exe = Get-ExeName $c
    $script = Join-Path $home_ $ShellScriptName
    $launcher = Join-Path $home_ $exe
    $launcherCfg = Join-Path $home_ ([IO.Path]::GetFileNameWithoutExtension($exe) + '.json')
    $manifest = Join-Path $home_ 'AppxManifest.xml'
    foreach ($req in @($script, $launcher, $launcherCfg, $manifest)) {
        if (-not (Test-Path -LiteralPath $req)) {
            Write-Output "$req is missing (unhealthy Portal home package); the Windows shell is left as it is"
            return
        }
    }
    # Preserve machine and per-user Policy\System\Shell overrides: surface explicit conflict before touching Winlogon\Shell.
    $mpol = Get-ItemProperty -LiteralPath "HKLM:\$PolicySystemKey" -ErrorAction SilentlyContinue
    if ($mpol -and $mpol.PSObject.Properties['Shell'] -and [string]$mpol.Shell) {
        Write-Warning "policy conflict: machine policy Shell '$($mpol.Shell)' overrides Winlogon\Shell; preserved without modifying Winlogon\Shell"
        return
    }
    $pk = "$hive\$PolicySystemKey"
    $pol = Get-ItemProperty -LiteralPath $pk -ErrorAction SilentlyContinue
    if ($pol -and $pol.PSObject.Properties['Shell'] -and [string]$pol.Shell) {
        Write-Warning "policy conflict: per-user policy Shell '$($pol.Shell)' overrides Winlogon\Shell; preserved without modifying Winlogon\Shell"
        return
    }
    $cmd = Get-PortalShellCommand $c
    $wk = "$hive\$WinlogonKey"
    if (-not (Test-Path -LiteralPath $wk)) { New-Item -Path $wk | Out-Null }
    $item = Get-ItemProperty -LiteralPath $wk -ErrorAction SilentlyContinue
    $was = if ($item -and $item.PSObject.Properties['Shell']) { [string]$item.Shell } else { '' }
    if (-not (Test-MiOSOwnedOrStockShell $was $home_)) {
        Write-Warning "Winlogon Shell '$was' is a non-MiOS custom shell; refusing to overwrite it"
        return
    }
    if ($was -ne $cmd) { Set-ItemProperty -LiteralPath $wk -Name Shell -Value $cmd -Type String; Write-Output "Winlogon Shell: '$was' -> the MiOS Portal shell" }
    $keys = @("$hive\$GamingConfigKey"); if (Test-Elevated) { $keys += "HKLM:\$GamingConfigKey" }
    foreach ($k in $keys) { if (Test-Path -LiteralPath $k) { Set-ItemProperty -LiteralPath $k -Name StartupToGamingHome -Value 0 -Type DWord } }
}
# The MiOS command palette as the only palette (config.palette, set only with the Portal home): the stock Command
# Palette packages are removed for this user (never the MiOS palette's own family), PowerToys' palette module is turned
# off so PowerToys does not bring it back, and the MiOS palette's activation key is written into its settings.
function Set-MiOSPalette($c) {
    if (-not ($c.PSObject.Properties['palette'] -and $c.palette)) { return }
    if (-not (Test-DesktopCaller)) { return }
    $pal = $c.palette
    $utf8 = New-Object Text.UTF8Encoding $false
    foreach ($n in @($pal.stock_packages)) {
        foreach ($pkg in @(Get-AppxPackage -Name ([string]$n) -ErrorAction SilentlyContinue)) {
            if ([string]$pkg.PackageFamilyName -eq [string]$pal.family) { continue }
            try { Remove-AppxPackage -Package $pkg.PackageFullName -ErrorAction Stop; Write-Output "removed the stock command palette $($pkg.PackageFullName)" }
            catch { Write-Output "could not remove $($pkg.PackageFullName): $($_.Exception.Message)" }
        }
    }
    $mod = [string]$pal.powertoys_module
    $pt = Join-Path $env:LOCALAPPDATA 'Microsoft\PowerToys\settings.json'
    if ($mod -and (Test-Path -LiteralPath $pt)) {
        try {
            $j = Get-Content -LiteralPath $pt -Raw | ConvertFrom-Json
            if ($j.PSObject.Properties['enabled'] -and $j.enabled.PSObject.Properties[$mod] -and [bool]$j.enabled.$mod) {
                $j.enabled.$mod = $false
                [IO.File]::WriteAllText($pt, ($j | ConvertTo-Json -Depth 50 -Compress), $utf8)
                Write-Output "PowerToys: turned its $mod module off (the MiOS palette is the only palette)"
            }
        } catch { Write-Output "PowerToys settings left as they are: $($_.Exception.Message)" }
    }
    $state = Join-Path $env:LOCALAPPDATA ('Packages\{0}\LocalState' -f [string]$pal.family)
    if (-not (Test-Path -LiteralPath $state)) { Write-Output "the MiOS palette ($($pal.family)) has no settings yet; its activation key is written on a later run"; return }
    $sj = Join-Path $state 'settings.json'
    try {
        $j = if (Test-Path -LiteralPath $sj) { Get-Content -LiteralPath $sj -Raw | ConvertFrom-Json } else { New-Object psobject }
        $hk = $pal.hotkey
        $want = [ordered]@{ win = [bool]$hk.win; ctrl = [bool]$hk.ctrl; alt = [bool]$hk.alt; shift = [bool]$hk.shift; code = [int]$hk.code; key = '' }
        $have = if ($j.PSObject.Properties['Hotkey']) { $j.Hotkey } else { $null }
        $same = $have -and ([bool]$have.win -eq $want.win) -and ([bool]$have.ctrl -eq $want.ctrl) -and ([bool]$have.alt -eq $want.alt) -and
                ([bool]$have.shift -eq $want.shift) -and ([int]$have.code -eq $want.code) -and
                $j.PSObject.Properties['UseLowLevelGlobalHotkey'] -and [bool]$j.UseLowLevelGlobalHotkey
        if (-not $same) {
            $j | Add-Member -NotePropertyName Hotkey -NotePropertyValue ([pscustomobject]$want) -Force
            $j | Add-Member -NotePropertyName UseLowLevelGlobalHotkey -NotePropertyValue $true -Force
            [IO.File]::WriteAllText($sj, ($j | ConvertTo-Json -Depth 50), $utf8)
            Write-Output "the MiOS palette opens with its configured key (code $($want.code), win=$($want.win))"
        }
    } catch { Write-Output "MiOS palette settings left as they are: $($_.Exception.Message)" }
}
# The Xbox app's sign-in autostart (HKCU Run: XboxPcApp / XboxPcTray) opens the Xbox app over the Portal home and has
# been seen to switch the gaming home back to it. Removed while the Portal is home; each removed value is recorded in
# %LOCALAPPDATA%\MiOS\state\xbox-autostart-removed.json so it can be put back.
function Remove-XboxAutostart($c) {
    if (-not ($c.PSObject.Properties['xbox_autostart_off'] -and [bool]$c.xbox_autostart_off)) { return }
    if (-not (Test-DesktopCaller)) { return }
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $item = Get-ItemProperty -LiteralPath $run -ErrorAction SilentlyContinue
    if (-not $item) { return }
    foreach ($p in @($item.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' })) {
        if ([string]$p.Value -notmatch $XboxAutostartPattern) { continue }
        $state = Join-Path $env:LOCALAPPDATA 'MiOS\state'
        New-Item -ItemType Directory -Path $state -Force | Out-Null
        $log = Join-Path $state 'xbox-autostart-removed.json'
        $kept = @(); if (Test-Path -LiteralPath $log) { $kept = @(Get-Content -LiteralPath $log -Raw | ConvertFrom-Json) }
        $kept += [ordered]@{ at = [DateTime]::UtcNow.ToString('o'); key = $run; name = $p.Name; value = [string]$p.Value }
        [IO.File]::WriteAllText($log, (ConvertTo-Json -InputObject @($kept) -Depth 3), (New-Object Text.UTF8Encoding $false))
        Remove-ItemProperty -LiteralPath $run -Name $p.Name
        Write-Output "removed the Xbox app's sign-in autostart HKCU Run\$($p.Name) (recorded in $log)"
    }
    # The Xbox package's own StartupTask (windows.startupTask): State 2 = enabled; 1 = disabled by the user, which
    # Settings > Apps > Startup shows as off and can turn back on. Recorded the same way.
    $sad = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData'
    foreach ($fam in $XboxStartupFamilies) {
        foreach ($task in @(Get-ChildItem -LiteralPath (Join-Path $sad $fam) -ErrorAction SilentlyContinue)) {
            $st = Get-ItemProperty -LiteralPath $task.PSPath -ErrorAction SilentlyContinue
            if (-not $st -or -not $st.PSObject.Properties['State'] -or [int]$st.State -ne 2) { continue }
            $state = Join-Path $env:LOCALAPPDATA 'MiOS\state'
            New-Item -ItemType Directory -Path $state -Force | Out-Null
            $log = Join-Path $state 'xbox-autostart-removed.json'
            $kept = @(); if (Test-Path -LiteralPath $log) { $kept = @(Get-Content -LiteralPath $log -Raw | ConvertFrom-Json) }
            $kept += [ordered]@{ at = [DateTime]::UtcNow.ToString('o'); key = [string]$task.Name; name = 'State'; value = '2' }
            [IO.File]::WriteAllText($log, (ConvertTo-Json -InputObject @($kept) -Depth 3), (New-Object Text.UTF8Encoding $false))
            Set-ItemProperty -LiteralPath $task.PSPath -Name State -Value 1 -Type DWord
            Write-Output "turned off the Xbox app's startup task $fam\$($task.PSChildName) (recorded in $log)"
        }
    }
}
function Install-HomeGuard($c) {
    $self = $PSCommandPath
    $arg = ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -ConfigPath "{1}" -HomeOnly' -f $self, $ConfigPath)
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $arg
    # The user guard stays running for the session (-Watch): Windows and the Xbox app rewrite HKCU minutes after sign-in.
    # In the user's session PowerShell runs under conhost --headless: with Windows Terminal as the default console,
    # -WindowStyle Hidden still opens a maximized terminal over the Portal home (measured on the X570, 2026-12-13).
    $conhost = Join-Path $env:SystemRoot 'System32\conhost.exe'
    $watch = New-ScheduledTaskAction -Execute $conhost -Argument "--headless powershell.exe $arg -Watch"
    $forever = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    # The desktop user's guard: -GuardUser names them when an administrator runs this for someone else.
    $user = Resolve-GuardUser
    Register-ScheduledTask -TaskPath $GuardTaskPath -TaskName $GuardTasks.User -Action $watch -Settings $forever -Force `
        -Trigger (New-ScheduledTaskTrigger -AtLogOn -User $user) -User $user -RunLevel Limited | Out-Null
    Write-Output "guard task $GuardTaskPath$($GuardTasks.User) (at logon of $user, watching for the session)"
    $action = $null
    if (Test-Elevated) {
        # SYSTEM runs this guard: its script and config must not be writable by a standard user (a script under a
        # user profile or a user's checkout would be a user-to-SYSTEM path), so both are copied into an
        # administrators-only folder and the task runs that copy. The copy is refreshed by every elevated run.
        $sysDir = Join-Path $env:ProgramFiles $SystemGuardDir
        New-Item -ItemType Directory -Force -Path $sysDir | Out-Null
        $sysScript = Join-Path $sysDir (Split-Path -Leaf $self)
        $sysConfig = Join-Path $sysDir 'portal-home.json'
        if (-not [string]::Equals([IO.Path]::GetFullPath($self), $sysScript, [StringComparison]::OrdinalIgnoreCase)) { Copy-Item -LiteralPath $self -Destination $sysScript -Force }
        if (-not [string]::Equals([IO.Path]::GetFullPath($ConfigPath), $sysConfig, [StringComparison]::OrdinalIgnoreCase)) { Copy-Item -LiteralPath $ConfigPath -Destination $sysConfig -Force }
        $sysArg = ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -ConfigPath "{1}" -HomeOnly' -f $sysScript, $sysConfig)
        $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $sysArg
        Register-ScheduledTask -TaskPath $GuardTaskPath -TaskName $GuardTasks.System -Action $action -Force `
            -Trigger (New-ScheduledTaskTrigger -AtStartup) -User 'SYSTEM' -RunLevel Highest | Out-Null
        Write-Output "guard task $GuardTaskPath$($GuardTasks.System) (at startup, SYSTEM)"
    }
}

$cfg = Read-Config
# AppX registration belongs to the interactive desktop user. Refuse an ambiguous elevated install before layout,
# registry, package or task writes; -GuardOnly is the explicit maintenance path and never registers a package.
if ($InstallGuard -and -not $GuardOnly -and -not $LayoutOnly -and -not $HomeOnly -and -not $Unregister -and -not $RenderManifestTo -and (Test-Elevated)) {
    Fail 'Elevated -InstallGuard does not register packages. Use -GuardOnly (and -GuardUser on first install); run -RegisterOnly as the desktop user separately.' $ExitBadInput
}
if ($GuardOnly -or ($InstallGuard -and -not $LayoutOnly -and -not $HomeOnly -and -not $Unregister -and -not $RenderManifestTo)) {
    $GuardUser = Resolve-GuardUser
}
if ($GuardOnly) {
    Set-GamingHome $cfg
    Install-HomeGuard $cfg
    exit 0
}
if ($HomeOnly) {
    Set-GamingHome $cfg
    while ($Watch) {
        Start-Sleep -Seconds ([Math]::Max(1, $WatchSeconds))
        Set-GamingHome $cfg -Quiet
    }
    exit 0
}
if ($RenderManifestTo) {
    [IO.File]::WriteAllText($RenderManifestTo, (Get-Manifest $cfg), (New-Object Text.UTF8Encoding $false))
    [IO.File]::WriteAllText((Join-Path (Split-Path -Parent ([IO.Path]::GetFullPath($RenderManifestTo))) 'CustomCapability.SCCD'), (Get-Sccd), (New-Object Text.UTF8Encoding $false))
    Write-Output "wrote $RenderManifestTo"
    exit 0
}
if ($Unregister) {
    Get-AppxPackage -Name ([string]$cfg.name) -ErrorAction SilentlyContinue | Remove-AppxPackage
    Write-Output "unregistered $($cfg.name) for the current user"
    foreach ($t in $GuardTasks.Values) { Unregister-ScheduledTask -TaskPath $GuardTaskPath -TaskName $t -Confirm:$false -ErrorAction SilentlyContinue }
    $hive = Get-DesktopHive
    if ($hive) {
        $wk = "$hive\$WinlogonKey"
        $item = Get-ItemProperty -LiteralPath $wk -ErrorAction SilentlyContinue
        if ($item -and $item.PSObject.Properties['Shell'] -and (Test-MiOSOwnedShell ([string]$item.Shell) ([string]$cfg.home_dir))) {
            Remove-ItemProperty -LiteralPath $wk -Name Shell
            Write-Output 'removed the MiOS Portal shell (Explorer is the shell again at the next sign-in)'
        }
    }
    if ($LayoutOnly -and (Test-Path -LiteralPath ([string]$cfg.home_dir))) { Remove-Item -LiteralPath ([string]$cfg.home_dir) -Recurse -Force; Write-Output "removed $($cfg.home_dir)" }
    exit 0
}
if (-not $RegisterOnly -and -not $LayoutOnly) { Assert-DeveloperMode }   # refuse before touching anything
if (-not $RegisterOnly) { Install-Layout $cfg }
if (-not $LayoutOnly) { Register-Package $cfg }
if ($SetHome -and -not $LayoutOnly) { Set-GamingHome $cfg }
if ($InstallGuard -and -not $LayoutOnly) { Install-HomeGuard $cfg }
exit 0
