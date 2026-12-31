# AI-hint: Runs Register-MiOSPortalHome.ps1 under PowerShell on Linux with Windows replaced by stand-ins: its manifest, refusals, guard tasks and palette. Fixture of the Rust row "the Portal home on Windows".
# AI-related: src/mios-rs/mios-tests/src/xbox.rs, usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1
param([string]$Register, [string]$Tmp)   # $Tmp holds the portal-home.json the build wrote
$ErrorActionPreference = 'Stop'
$count = 0; $bad = 0
function Check([string]$Name, [bool]$Ok, $Seen = '') {
    $script:count++
    if (-not $Ok) { $script:bad++; "FAIL $Name  $Seen" }
}
$src = [IO.File]::ReadAllText($Register)
$base = Get-Content -LiteralPath "$Tmp/portal-home.json" -Raw
$cfg = $base | ConvertFrom-Json
function New-Config([hashtable]$Change) {
    $c = $base | ConvertFrom-Json
    foreach ($k in $Change.Keys) { $c | Add-Member -NotePropertyName $k -NotePropertyValue $Change[$k] -Force }
    $c | ConvertTo-Json -Depth 9 | Set-Content -LiteralPath "$Tmp/changed.json"
    "$Tmp/changed.json"
}
function Invoke-Script([string]$File, [string[]]$Arguments) {
    $out = & pwsh -NoProfile -NonInteractive -File $File @Arguments 2>&1 | Out-String
    [pscustomobject]@{ Code = $LASTEXITCODE; Out = $out }
}

# ---- the manifest ----
$out = "$Tmp/AppxManifest.xml"
$r = Invoke-Script $Register @('-ConfigPath', (New-Config @{ language = 'en-US' }), '-RenderManifestTo', $out)
Check 'the manifest renders' ($r.Code -eq 0) $r.Out
$xml = [xml][IO.File]::ReadAllText($out)
# The custom capability is refused without this file in the package, also in Developer Mode.
$sccd = [xml][IO.File]::ReadAllText("$Tmp/CustomCapability.SCCD")
$ns = [Xml.XmlNamespaceManager]::new($xml.NameTable)
$appx = 'http://schemas.microsoft.com/appx/manifest'
foreach ($p in @{ a = "$appx/foundation/windows10"; r = "$appx/foundation/windows10/restrictedcapabilities"; u3 = "$appx/uap/windows10/3"
        u4 = "$appx/uap/windows10/4"; d6 = "$appx/desktop/windows10/6"; s = 'http://schemas.microsoft.com/appx/2018/sccd' }.GetEnumerator()) { $ns.AddNamespace($p.Key, $p.Value) }
$capability = 'Microsoft.appCategory.gamingHome_8wekyb3d8bbwe'
$app = 'a:Applications/a:Application'; $extension = "$app/a:Extensions/u3:Extension"
foreach ($row in @(
    @('a:Identity/@Name', $cfg.name), @('a:Identity/@Publisher', $cfg.publisher), @('a:Resources/a:Resource/@Language', 'en-US'),
    @("$app/@Id", $cfg.app_id), @("$app/@EntryPoint", 'Windows.FullTrustApplication'), @("$app/@Executable", 'mios-portal-home.exe'),
    @("$extension/@Category", 'windows.appExtension'), @("$extension/u3:AppExtension/@Name", 'windows.gamingApp'),
    @("$extension/u3:AppExtension/@Id", $cfg.app_id), @("$extension/u3:AppExtension/@PublicFolder", 'Public'),
    @('a:Capabilities/*[1][self::r:Capability]/@Name', 'runFullTrust'), @('a:Capabilities/*[2][self::r:Capability]/@Name', 'unvirtualizedResources'),
    @('a:Capabilities/*[3][self::u4:CustomCapability][last()]/@Name', $capability), @('a:Capabilities[count(*)=3]/*[3]/@Name', $capability),
    @('a:Properties/d6:FileSystemWriteVirtualization', 'disabled'), @('a:Properties/d6:RegistryWriteVirtualization', 'disabled'),
    @('s:CustomCapabilities/*/@Name', $capability), @('s:AuthorizedEntities/@AllowAny', 'true'), @('s:Catalog', 'FFFF')
)) {
    $path = if ($row[0].StartsWith('s:')) { $doc = $sccd; "/s:CustomCapabilityDescriptor/$($row[0])" } else { $doc = $xml; "/a:Package/$($row[0])" }
    $got = @($doc.SelectNodes($path, $ns) | ForEach-Object { $_.CreateNavigator().Value })
    Check "$path is $($row[1])" ($got.Count -eq 1 -and $got[0] -ceq $row[1]) "$got"
}

# ---- refusals; there is no Developer Mode here, and never elevation ----
Remove-Item -LiteralPath $out
foreach ($change in @{ aumid = '' }, @{ schema = 'other/1' }) {
    $r = Invoke-Script $Register @('-ConfigPath', (New-Config $change), '-RenderManifestTo', $out)
    Check "a bad $($change.Keys) writes no manifest" ($r.Code -eq 2 -and -not (Test-Path -LiteralPath $out)) "$($r.Code) $($r.Out)"
}
foreach ($more in @(), @('-RegisterOnly'), @('-EnableDeveloperMode')) {
    $r = Invoke-Script $Register (@('-ConfigPath', (New-Config @{ home_dir = "$Tmp/home" })) + $more)
    Check "nothing is laid out without Developer Mode ($more)" ($r.Code -eq 3 -and $r.Out.Contains('Developer Mode') -and -not (Test-Path "$Tmp/home")) "$($r.Code) $($r.Out)"
}

# ---- the guard tasks: the script's own dispatch, over stand-ins for what it would change ----
$at = $src.LastIndexOf('$cfg = Read-Config', [StringComparison]::Ordinal)
$head, $tail = $src.Substring(0, $at), $src.Substring($at)
$mocks = @'
$env:SystemRoot = '/fixture/windows'; $env:ProgramFiles = '/fixture/programs'
function Test-Elevated { return __ELEVATED__ }
function Get-CallerIdentity { [pscustomobject]@{ Name = 'fixture-caller'; IsSystem = $false; User = [pscustomobject]@{ Value = '__CALLER__' } } }
function Get-AccountSid([string]$Account) { if ($Account -eq 'fixture-caller') { return '__CALLER__' }; return $Account }
function Get-ScheduledTask { if ('__EXISTING__') { [pscustomobject]@{ Principal = [pscustomobject]@{ UserId = '__EXISTING__' } } } }
function Read-Config { [pscustomobject]@{ name = 'MiOS.PortalHome'; aumid = 'fixture!App'; home_dir = '/fixture/home'; set_home = $true; xbox_autostart_off = $true; palette = [pscustomobject]@{ stock_packages = @('fixture-stock') }; portal_shell = $false } }
function Assert-DeveloperMode { 'DEVELOPER' }
function Install-Layout($c) { 'LAYOUT' }
function Register-Package($c) { 'PACKAGE' }
function New-ScheduledTaskAction { param($Execute, $Argument) [pscustomobject]@{ Execute = $Execute; Argument = $Argument } }
function New-ScheduledTaskSettingsSet { param($ExecutionTimeLimit, $MultipleInstances, [switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries) @{} }
function New-ScheduledTaskTrigger { param([switch]$AtLogOn, [switch]$AtStartup, $User) [pscustomobject]@{ User = $User } }
function Register-ScheduledTask { param($TaskPath, $TaskName, $Action, $Settings, [switch]$Force, $Trigger, $User, $RunLevel)
    if ($User -ne 'SYSTEM' -and $Trigger.User -ne $User) { throw 'trigger principal mismatch' }
    if ($Action.Argument -notmatch '-HomeOnly' -or $Action.Argument -match '-GuardUser') { throw 'guard must run in its own user context' }
    [Console]::WriteLine('TASK=' + $User + ':' + $RunLevel)
}
function New-Item { param($ItemType, [switch]$Force, $Path) }
function Copy-Item { param($LiteralPath, $Destination, [switch]$Force) }

'@
$dispatch = "function Set-GamingHome(`$c) { 'HOME-CALLER=' + (Test-DesktopCaller) }`n$tail"
function Test-Guard([string]$Arguments, [bool]$Elevated, [string]$Existing, [string]$Caller, [int]$Code, [string[]]$Said, [string[]]$Unsaid, [string]$Body = $dispatch) {
    $text = $mocks.Replace('__ELEVATED__', "`$$Elevated").Replace('__EXISTING__', $Existing).Replace('__CALLER__', $Caller)
    [IO.File]::WriteAllText("$Tmp/guard.ps1", $head + $text + $Body)
    $r = Invoke-Script "$Tmp/guard.ps1" (@('-ConfigPath', '/fixture/config.json') + @($Arguments -split ' ' | Where-Object { $_ }))
    $wrong = @($Said | Where-Object { -not $r.Out.Contains($_) }) + @($Unsaid | Where-Object { $r.Out.Contains($_) })
    Check "guard '$Arguments' elevated=$Elevated existing='$Existing' caller=$Caller" ($r.Code -eq $Code -and -not $wrong) "$($r.Code) $($r.Out)"
}
$desk, $admin, $other = 'S-1-5-21-1000', 'S-1-5-21-2000', 'S-1-5-21-3000'
$install = '-RegisterOnly -SetHome -InstallGuard'
$every = 'LAYOUT', 'PACKAGE', 'HOME-CALLER=', 'TASK='
# An administrator must say whose desktop it is.
Test-Guard '-InstallGuard' $true $desk $admin 2 'Use -GuardOnly' $every
Test-Guard $install $true $desk $admin 2 'Use -GuardOnly' $every
Test-Guard '-GuardOnly' $true '' $admin 2 @() $every
Test-Guard '-GuardOnly' $true 'S-1-5-18' $admin 2 @() $every
Test-Guard '-GuardOnly' $true $desk $admin 0 "TASK=${desk}:Limited", 'TASK=SYSTEM:Highest', 'HOME-CALLER=False' 'PACKAGE', 'LAYOUT'
Test-Guard "-GuardOnly -GuardUser $other" $true '' $admin 0 "TASK=${other}:Limited", 'TASK=SYSTEM:Highest', 'HOME-CALLER=False' 'PACKAGE', 'LAYOUT'
# The desktop user registers for themselves, and guards no one else.
Test-Guard $install $false $desk $desk 0 'PACKAGE', 'HOME-CALLER=True', "TASK=${desk}:Limited" 'TASK=SYSTEM', 'LAYOUT'
Test-Guard "-GuardOnly -GuardUser $other" $false $desk $admin 2 @() $every
# For someone else's desktop the home step reads HKLM only, never the administrator's own profile or packages.
$own = @'
function Test-HomeHealthy($c, [bool]$Machine) { if (-not $Machine) { throw 'wrong-user package probe' }; return $true }
function Test-Path { param($LiteralPath) return $true }
function Get-ItemProperty { param($LiteralPath, $ErrorAction)
    if ($LiteralPath -notlike 'HKLM:*') { throw 'wrong-user registry read' }
    [pscustomobject]@{ GamingHomeApp = 'fixture!App' }
}
function Get-AppxPackage { throw 'wrong-user package access' }
function Get-Content { throw 'wrong-user profile access' }
$GuardUser = Resolve-GuardUser
Set-GamingHome (Read-Config)
'PROFILE-UNTOUCHED'
'@
Test-Guard '' $true $desk $admin 0 'PROFILE-UNTOUCHED' @() $own
Test-Guard '' $true $desk $desk 1 'wrong-user package probe' 'PROFILE-UNTOUCHED' $own

# ---- the palette ----
$at = $src.IndexOf('function Set-MiOSPalette', [StringComparison]::Ordinal)
$palette = $src.Substring($at, $src.IndexOf('# The Xbox app''s sign-in autostart', $at, [StringComparison]::Ordinal) - $at)
$family = $cfg.palette.family
foreach ($set in $true, $false) {
    $env:LOCALAPPDATA = "$Tmp/local-$set"
    $toys = Join-Path $env:LOCALAPPDATA 'Microsoft\PowerToys\settings.json'
    $state = Join-Path $env:LOCALAPPDATA "Packages\$family\LocalState\settings.json"
    foreach ($f in $toys, $state) { [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $f)) }
    Set-Content -LiteralPath $toys '{"enabled": {"CmdPal": true, "FancyZones": true}, "theme": "dark"}'
    Set-Content -LiteralPath $state '{"Hotkey": {"win": true, "ctrl": false, "alt": true, "shift": false, "code": 32, "key": ""}, "Other": 7}'
    $removed = [Collections.Generic.List[string]]::new()
    & {
        Set-StrictMode -Version 2.0
        function Test-DesktopCaller { return $true }
        function Get-AppxPackage { param([string]$Name, $ErrorAction)
            if ($Name -ne 'Microsoft.CommandPalette') { return }
            [pscustomobject]@{ PackageFullName = 'stock'; PackageFamilyName = 'Microsoft.CommandPalette_8wekyb3d8bbwe' }
            [pscustomobject]@{ PackageFullName = 'own'; PackageFamilyName = $family }
        }
        function Remove-AppxPackage { param([string]$Package, $ErrorAction) $removed.Add($Package) }
        . ([scriptblock]::Create($palette))
        Set-MiOSPalette ([pscustomobject]@{ palette = $(if ($set) { $cfg.palette }) })
    } | Out-Null
    $t, $o = (Get-Content -LiteralPath $toys -Raw), (Get-Content -LiteralPath $state -Raw) | ConvertFrom-Json
    # Only the stock palette goes, only PowerToys' own palette is off, and the other settings stay.
    $got = "$removed|$($t.enabled.CmdPal) $($t.enabled.FancyZones) $($t.theme)|$($o.Hotkey | ConvertTo-Json -Compress) $($o.UseLowLevelGlobalHotkey) $($o.Other)"
    $want = if ($set) { 'stock|False True dark|{"win":true,"ctrl":false,"alt":false,"shift":false,"code":32,"key":""} True 7' }
        else { '|True True dark|{"win":true,"ctrl":false,"alt":true,"shift":false,"code":32,"key":""}  7' }
    Check "the palette, set=$set" ($got -ceq $want) $got
}

"$count checks"
if ($bad) { exit 1 }
