#!/bin/bash
# AI-hint: Tests the MiOS Portal as the Xbox mode home on its Windows side: the settings the program writes for it, the launcher's source, and Register-MiOSPortalHome.ps1 (manifest, refusals, guard tasks, palette, order of its steps). It runs under PowerShell on Linux with Windows replaced by mocks; no registry, package or task is touched.
# AI-related: /usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1, /usr/share/mios/windows/portal/mios-portal-home.cs, /tools/lib/native.sh, /tools/native/mios-install/src/xbox/portal_home.rs
# AI-functions: main

set -euo pipefail

main() {
    local root tmp config layers sha rc=0
    root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    command -v pwsh >/dev/null || { echo "$0: needs PowerShell (pwsh)" >&2; exit 1; }
    tmp="$(mktemp -d)"
    # shellcheck disable=SC2064
    trap "rm -rf -- '$tmp'" EXIT
    config="$tmp/portal-home.json"
    layers=("$root/usr/share/mios/mios.toml" "$root/tests/fixtures/mios-xbox/fixture-identity.toml")
    mkdir -p "$tmp/pack/app"
    printf exe >"$tmp/pack/app/firefox.exe"
    sha="$(sha256sum "$tmp/pack/app/firefox.exe" | cut -d' ' -f1)"
    cat >"$tmp/pack/manifest.json" <<JSON
{"executable": "firefox.exe", "app_dir": "app", "files": {"firefox.exe": "$sha"},
 "windows": {"install_dir": "C:\\\\P", "icon": "main.ico", "arguments": ["-app", "C:\\\\P\\\\a.ini", "-profile", "p"]}}
JSON
    # A tool that is not built stops the test here, with the command that builds it.
    MIOS_ROOT="$root" "$root/tools/lib/native.sh" mios-install run render_spec.py --layers "${layers[@]}" \
        --portal-home-config "$config" --pack "$tmp/pack" --portal-dir '%LOCALAPPDATA%\Programs\MiOS Portal'
    MIOS_ROOT="$root" "$root/tools/lib/native.sh" mios-install run render_spec.py --portal-home-config "$config" 2>"$tmp/error" || rc=$?
    [[ $rc -eq 2 ]] && grep -q 'needs --pack' "$tmp/error" || { echo "FAIL: a config without --pack gave $rc" >&2; exit 1; }

    # Mono's compiler, held to the C# 5 of the one Windows ships.
    if command -v mcs >/dev/null; then
        mcs -langversion:5 -target:winexe -r:System.Runtime.Serialization.dll -out:"$tmp/home.exe" \
            "$root/usr/share/mios/windows/portal/mios-portal-home.cs"
    else
        echo "UNRUN: compiling the launcher needs mcs (Mono)"
    fi
    cat >"$tmp/test.ps1"
    pwsh -NoProfile -NonInteractive -File "$tmp/test.ps1" "$root" "$tmp"
}

main "$@" <<'POWERSHELL'
param([string]$Root, [string]$Tmp)
$ErrorActionPreference = 'Stop'
$script:Fail = 0
function Check([bool]$Ok, [string]$Name, $Got = '') {
    if ($Ok) { Write-Host "ok   $Name" } else { $script:Fail++; Write-Host "FAIL $Name`n$Got" }
}
function Read-Text([string]$Path) { [IO.File]::ReadAllText($Path) }
$Windows = Join-Path $Root 'usr/share/mios/windows'
$Register = Join-Path $Windows 'portal/Register-MiOSPortalHome.ps1'
$Provision = Join-Path $Windows 'build/MiOS-Xbox.Provision.ps1'
$src = Read-Text $Register
$cs = Read-Text (Join-Path $Windows 'portal/mios-portal-home.cs')
$ConfigPath = Join-Path $Tmp 'portal-home.json'
$base = Get-Content -LiteralPath $ConfigPath -Raw
function New-Config([hashtable]$Change) {
    $c = $base | ConvertFrom-Json
    foreach ($k in $Change.Keys) { $c | Add-Member -NotePropertyName $k -NotePropertyValue $Change[$k] -Force }
    $path = Join-Path $Tmp 'changed.json'
    [IO.File]::WriteAllText($path, ($c | ConvertTo-Json -Depth 9))
    return $path
}
function Invoke-Script([string]$File, [string[]]$Arguments) {
    $out = & pwsh -NoProfile -NonInteractive -File $File @Arguments 2>&1 | Out-String
    return [pscustomobject]@{ Code = $LASTEXITCODE; Out = $out }
}

$cfg = $base | ConvertFrom-Json
Check ($cfg.portal_dir -ceq '%LOCALAPPDATA%\Programs\MiOS Portal') 'the program writes a live config for its own Portal folder' $base

foreach ($f in $Register, $Provision) {
    $errors = $null
    [void][Management.Automation.Language.Parser]::ParseFile($f, [ref]$null, [ref]$errors)
    Check (-not $errors) "$(Split-Path -Leaf $f) parses" $errors
}

# ---- the order of what the sources do ----
# The text from $From up to the first $To after it; -Last starts at the last $From.
function Get-Part([string]$Text, [string]$From, [string]$To, [switch]$Last) {
    $at = if ($Last) { $Text.LastIndexOf($From, [StringComparison]::Ordinal) } else { $Text.IndexOf($From, [StringComparison]::Ordinal) }
    if ($at -lt 0) { throw "no '$From' in the source" }
    if (-not $To) { return $Text.Substring($at) }
    $end = $Text.IndexOf($To, $at, [StringComparison]::Ordinal)
    if ($end -lt 0) { throw "no '$To' after '$From' in the source" }
    return $Text.Substring($at, $end - $at)
}
# Every part is there, and each first one comes after the first one of the part before it.
function Test-Order([string]$Name, [string]$Text, [string[]]$Parts) {
    $last = -1
    foreach ($p in $Parts) {
        $at = $Text.IndexOf($p, [StringComparison]::Ordinal)
        if ($at -le $last) { Check $false "$Name" "'$p' is at $at, after $last"; return }
        $last = $at
    }
    Check $true $Name
}
$gaming = Get-Part $src 'function Set-GamingHome' 'function Install-HomeGuard'
$xbox = Get-Part $src 'function Remove-XboxAutostart' 'function Install-HomeGuard'
$guard = Get-Part $src 'function Install-HomeGuard' '$cfg = Read-Config'
$system = Get-Part $guard 'if (Test-Elevated)'
$shell = Get-Part $src 'function Set-PortalShell' '# The MiOS command palette as the only palette'
$hive = Get-Part $src 'function Get-DesktopHive' 'function Get-PortalShellCommand'
$body = Get-Part $src '$ShellScriptBody = @''' "'@"
$run = Get-Part $src '$cfg = Read-Config' -Last
foreach ($row in @(
    # The home is written only for a healthy package the config makes the home; HKLM only when elevated.
    @('the home: asked for, then written', $gaming, 'set_home', 'Set-ItemProperty'),
    @('the home: healthy, then written', $gaming, 'Test-HomeHealthy', 'Set-ItemProperty'),
    @('the machine home needs elevation', $gaming, 'if ($elevated) { $hives += ''HKLM'' }'),
    @('SYSTEM has no home of its own', $gaming, 'IsSystem'),
    @('a missing home value does not throw', $gaming, 'PSObject.Properties[''GamingHomeApp'']'),
    @('palette and shell once per run', $src, 'Set-MiOSPalette $c; Set-PortalShell $c'),
    # What the Xbox app starts is recorded before it is removed; only an enabled startup task is turned off.
    @('Xbox autostart: asked, recorded, removed', $xbox, 'xbox_autostart_off', 'xbox-autostart-removed.json', 'Remove-ItemProperty'),
    @('Xbox startup task: enabled ones only', $xbox, '[int]$st.State -ne 2) { continue }'),
    @('Xbox startup task: recorded, turned off', (Get-Part $xbox 'SystemAppData'), 'xbox-autostart-removed.json', '-Name State -Value 1'),
    # Tasks of the desktop session run under a headless console host; the SYSTEM guard runs its protected copy.
    @('the user guard watches', $guard, '"--headless powershell.exe $arg -Watch"'),
    @('the user guard has no window', $guard, '-Execute $conhost'),
    @('the user guard is not stopped', $guard, 'ExecutionTimeLimit ([TimeSpan]::Zero)'),
    @('the user guard is the desktop user''s', $guard, '$user = Resolve-GuardUser'),
    @('the guards only set the home', $guard, '-HomeOnly'),
    @('the SYSTEM guard needs elevation', $guard, 'Test-Elevated', '-User ''SYSTEM'''),
    @('the SYSTEM guard: copied, then registered', $system, 'Copy-Item -LiteralPath $self', '-User ''SYSTEM'''),
    @('the SYSTEM guard runs the copy', $system, '-File "{0}" -ConfigPath "{1}" -HomeOnly'' -f $sysScript, $sysConfig'),
    # The shell of the desktop user, whose policy value would win over it; never the administrator's own.
    @('the shell is set', $shell, 'Set-ItemProperty -LiteralPath $wk -Name Shell -Value $cmd'),
    @('the shell has no window', (Get-Part $src 'function Get-PortalShellCommand' 'function Set-PortalShell'), '--headless'),
    @('a policy shell: recorded, removed', $shell, 'policy-shell-removed.json', 'Remove-ItemProperty -LiteralPath $pk -Name Shell'),
    @('the policy key', $src, 'Software\Microsoft\Windows\CurrentVersion\Policies\System'),
    @('no Xbox mode at startup', $shell, 'StartupToGamingHome -Value 0'),
    @('another user''s hive before one''s own', $hive, 'HKEY_USERS', 'return ''HKCU:'''),
    @('SYSTEM has no shell', $hive, 'IsSystem', 'return ''HKCU:'''),
    @('the shell starts the Run apps first', $body, 'CurrentVersion\Run', 'while ($true)'),
    @('Explorer only after three quick exits', $body, '$fails -ge 3', 'explorer.exe'),
    @('unregistering gives Explorer back', $src, '([string]$item.Shell).Contains($ShellScriptName)'),
    @('the run: guard, home, refusal, layout, package, home', $run, 'if ($GuardOnly)', 'if ($HomeOnly)', 'Assert-DeveloperMode',
        'Install-Layout $cfg', 'Register-Package $cfg', 'if ($SetHome -and -not $LayoutOnly) { Set-GamingHome'),
    @('watching ends the home-only run', (Get-Part $src 'if ($HomeOnly)' -Last), 'while ($Watch)', 'exit 0'),
    @('Developer Mode is switched on only when elevated', (Get-Part $src 'function Assert-DeveloperMode' 'function Save-Logos'), 'Test-Elevated', 'New-ItemProperty'),
    @('the Hydrate stage registers, sets and guards', (Read-Text $Provision), '-RegisterOnly -SetHome -InstallGuard'),
    # The launcher starts or focuses the Portal, then the companions, and leaves the package's context.
    @('the launcher gets the companions', $src, 'companions = $companions'),
    @('the launcher: Portal, companions, wait', (Get-Part $cs 'private static int Main()' 'private static Config Load()'),
        'Start(cfg);', 'StartCompanions(cfg);', 'WaitForPortal(cfg.Exe);'),
    @('launcher policy attribute', $cs, 'PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = new IntPtr(0x00020012)'),
    @('launcher breakaway flag', $cs, 'PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE = 0x00000001'),
    @('launcher sets the attribute', $cs, 'UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY'),
    @('launcher startup info', $cs, 'STARTUPINFOEX'),
    @('launcher startup flag', $cs, 'EXTENDED_STARTUPINFO_PRESENT'),
    @('launcher runs once', $cs, 'new Mutex(')
)) { Test-Order $row[0] $row[1] @($row | Select-Object -Skip 2) }
Check (-not $system.Contains('$self, $ConfigPath')) 'the SYSTEM guard never runs the caller''s script'
Check ($gaming -notmatch 'Get-ItemProperty[^\n]*-Name GamingHomeApp') 'the home value is read without -Name'
foreach ($deny in 'Main\s*\(\s*string\s*\[\]', 'GetCommandLineArgs', 'Environment\.CommandLine\b', 'GetCommandLine[AW]?\b') {
    Check ($cs -cnotmatch $deny) "the launcher takes no arguments: $deny"
}
Check ($src.StartsWith('# AI-hint: ') -and $cs.StartsWith('// AI-hint: ')) 'both sources have their header'
# New-Item -Force on an existing registry key empties it.
$forced = $src -split "`n" | Where-Object { $_ -cmatch '\bNew-Item\s' -and $_ -notmatch '-ItemType Directory' -and $_ -notmatch '^\s*#' } |
    Where-Object { $_ -match '-Force' -or -not $_.Contains('if (-not (Test-Path -LiteralPath') }
Check (-not $forced) 'a registry key is only made when it is absent' $forced

# ---- the manifest ----
$out = Join-Path $Tmp 'AppxManifest.xml'
$r = Invoke-Script $Register @('-ConfigPath', (New-Config @{ language = 'en-US' }), '-RenderManifestTo', $out)
Check ($r.Code -eq 0) 'the manifest renders' $r.Out
$xml = [xml](Read-Text $out)
$ns = [Xml.XmlNamespaceManager]::new($xml.NameTable)
$foundation = 'http://schemas.microsoft.com/appx/manifest/foundation/windows10'
$appx = 'http://schemas.microsoft.com/appx/manifest'
foreach ($p in @{ a = $foundation; r = "$foundation/restrictedcapabilities"; u3 = "$appx/uap/windows10/3"; u4 = "$appx/uap/windows10/4"
                  d6 = "$appx/desktop/windows10/6"; s = 'http://schemas.microsoft.com/appx/2018/sccd' }.GetEnumerator()) { $ns.AddNamespace($p.Key, $p.Value) }
$cap = 'Microsoft.appCategory.gamingHome_8wekyb3d8bbwe'
# The custom capability is refused without this file in the package, also in Developer Mode.
$sccd = [xml](Read-Text (Join-Path $Tmp 'CustomCapability.SCCD'))
$app = '/a:Package/a:Applications/a:Application'
foreach ($row in @(
    @($xml, '/a:Package/a:Identity/@Name', $cfg.name),
    @($xml, '/a:Package/a:Identity/@Publisher', $cfg.publisher),
    @($xml, "$app/@Id", $cfg.app_id),
    @($xml, "$app/@EntryPoint", 'Windows.FullTrustApplication'),
    @($xml, "$app/@Executable", 'mios-portal-home.exe'),
    @($xml, "$app/a:Extensions/u3:Extension/@Category", 'windows.appExtension'),
    @($xml, "$app/a:Extensions/u3:Extension/u3:AppExtension/@Name", 'windows.gamingApp'),
    @($xml, "$app/a:Extensions/u3:Extension/u3:AppExtension/@Id", $cfg.app_id),
    @($xml, "$app/a:Extensions/u3:Extension/u3:AppExtension/@PublicFolder", 'Public'),
    @($xml, '/a:Package/a:Capabilities/*[1][self::r:Capability]/@Name', 'runFullTrust'),
    @($xml, '/a:Package/a:Capabilities/*[2][self::r:Capability]/@Name', 'unvirtualizedResources'),
    @($xml, '/a:Package/a:Capabilities/*[3][self::u4:CustomCapability][last()]/@Name', $cap),
    @($xml, '/a:Package/a:Properties/d6:FileSystemWriteVirtualization', 'disabled'),
    @($xml, '/a:Package/a:Properties/d6:RegistryWriteVirtualization', 'disabled'),
    @($xml, '/a:Package/a:Resources/a:Resource/@Language', 'en-US'),
    @($sccd, '/s:CustomCapabilityDescriptor/s:CustomCapabilities/*/@Name', $cap),
    @($sccd, '/s:CustomCapabilityDescriptor/s:AuthorizedEntities/@AllowAny', 'true'),
    @($sccd, '/s:CustomCapabilityDescriptor/s:Catalog', 'FFFF')
)) {
    $got = @($row[0].SelectNodes($row[1], $ns) | ForEach-Object { $_.CreateNavigator().Value })
    Check ($got.Count -eq 1 -and $got[0] -ceq $row[2]) "$($row[1]) is $($row[2])" ($got -join ', ')
}
Check ($xml.SelectNodes('/a:Package/a:Capabilities/*', $ns).Count -eq 3) 'the manifest asks for no other capability'

# ---- refusals ----
Remove-Item -LiteralPath $out
foreach ($change in @{ aumid = '' }, @{ schema = 'other/1' }) {
    $r = Invoke-Script $Register @('-ConfigPath', (New-Config $change), '-RenderManifestTo', $out)
    Check ($r.Code -eq 2 -and -not (Test-Path -LiteralPath $out)) "a config with a bad $($change.Keys) writes no manifest" "$($r.Code) $($r.Out)"
}
$homeDir = Join-Path $Tmp 'home'
foreach ($more in @(), @('-RegisterOnly'), @('-EnableDeveloperMode')) {   # no Developer Mode here, and never elevated
    $r = Invoke-Script $Register (@('-ConfigPath', (New-Config @{ home_dir = $homeDir })) + $more)
    Check ($r.Code -eq 3 -and $r.Out.Contains('Developer Mode') -and -not (Test-Path -LiteralPath $homeDir)) "nothing is laid out without Developer Mode ($more)" "$($r.Code) $($r.Out)"
}

# ---- the guard tasks: the script's own dispatch, over mocks of what it would change ----
$at = $src.LastIndexOf('$cfg = Read-Config', [StringComparison]::Ordinal)
$head, $tail = $src.Substring(0, $at), $src.Substring($at)
$mocks = @'
$env:SystemRoot = '/fixture/windows'
$env:ProgramFiles = '/fixture/programs'
function Test-Elevated { return __ELEVATED__ }
function Get-CallerIdentity { return [pscustomobject]@{ Name = 'fixture-caller'; IsSystem = $false; User = [pscustomobject]@{ Value = '__CALLER__' } } }
function Get-AccountSid([string]$Account) { if ($Account -eq 'fixture-caller') { return '__CALLER__' }; return $Account }
function Get-ScheduledTask { param($TaskPath, $TaskName, $ErrorAction)
    if ('__EXISTING__') { return [pscustomobject]@{ Principal = [pscustomobject]@{ UserId = '__EXISTING__' } } }
}
function Read-Config { return [pscustomobject]@{ name = 'MiOS.PortalHome'; aumid = 'fixture!App'; home_dir = '/fixture/home'; set_home = $true; xbox_autostart_off = $true; palette = [pscustomobject]@{ stock_packages = @('fixture-stock') }; portal_shell = $false } }
function Assert-DeveloperMode { 'DEVELOPER' }
function Install-Layout($c) { 'LAYOUT' }
function Register-Package($c) { 'PACKAGE' }
function New-ScheduledTaskAction { param($Execute, $Argument) return [pscustomobject]@{ Execute = $Execute; Argument = $Argument } }
function New-ScheduledTaskSettingsSet { param($ExecutionTimeLimit, $MultipleInstances, [switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries) return @{} }
function New-ScheduledTaskTrigger { param([switch]$AtLogOn, [switch]$AtStartup, $User) return [pscustomobject]@{ User = $User } }
function Register-ScheduledTask { param($TaskPath, $TaskName, $Action, $Settings, [switch]$Force, $Trigger, $User, $RunLevel)
    if ($User -ne 'SYSTEM' -and $Trigger.User -ne $User) { throw 'trigger principal mismatch' }
    if ($Action.Argument -notmatch '-HomeOnly' -or $Action.Argument -match '-GuardUser') { throw 'guard must run in its own user context' }
    [Console]::WriteLine('TASK=' + $User + ':' + $RunLevel)
}
function New-Item { param($ItemType, [switch]$Force, $Path) }
function Copy-Item { param($LiteralPath, $Destination, [switch]$Force) }

'@
$homeMock = "function Set-GamingHome(`$c) { 'HOME-CALLER=' + (Test-DesktopCaller) }`n"
function Invoke-Guard([string]$Arguments, [bool]$Elevated, [string]$Existing, [string]$Caller, [string]$Body = "$homeMock$tail") {
    $text = $mocks.Replace('__ELEVATED__', "`$$Elevated").Replace('__EXISTING__', $Existing).Replace('__CALLER__', $Caller)
    $file = Join-Path $Tmp 'guard.ps1'
    [IO.File]::WriteAllText($file, $head + $text + $Body)
    return Invoke-Script $file (@('-ConfigPath', '/fixture/config.json') + @($Arguments -split ' ' | Where-Object { $_ }))
}
$desk, $admin, $other = 'S-1-5-21-1000', 'S-1-5-21-2000', 'S-1-5-21-3000'
$install = '-RegisterOnly -SetHome -InstallGuard'
$every = 'LAYOUT', 'PACKAGE', 'HOME-CALLER=', 'TASK='
foreach ($row in @(
    # An administrator must say whose desktop it is: arguments, elevated, existing guard's user, caller, exit code, said, not said
    @('-InstallGuard', $true, $desk, $admin, 2, @('Use -GuardOnly'), $every),
    @($install, $true, $desk, $admin, 2, @('Use -GuardOnly'), $every),
    @('-GuardOnly', $true, '', $admin, 2, @(), $every),
    @('-GuardOnly', $true, 'S-1-5-18', $admin, 2, @(), $every),
    @('-GuardOnly', $true, $desk, $admin, 0, @("TASK=${desk}:Limited", 'TASK=SYSTEM:Highest', 'HOME-CALLER=False'), @('PACKAGE', 'LAYOUT')),
    @("-GuardOnly -GuardUser $other", $true, '', $admin, 0, @("TASK=${other}:Limited", 'TASK=SYSTEM:Highest', 'HOME-CALLER=False'), @('PACKAGE', 'LAYOUT')),
    # The desktop user registers for themselves, and guards no one else.
    @($install, $false, $desk, $desk, 0, @('PACKAGE', 'HOME-CALLER=True', "TASK=${desk}:Limited"), @('TASK=SYSTEM', 'LAYOUT')),
    @("-GuardOnly -GuardUser $other", $false, $desk, $admin, 2, @(), $every)
)) {
    $arguments, $elevated, $existing, $caller, $code, $said, $unsaid = $row
    $r = Invoke-Guard $arguments $elevated $existing $caller
    $wrong = @($said | Where-Object { -not $r.Out.Contains($_) }) + @($unsaid | Where-Object { $r.Out.Contains($_) })
    Check ($r.Code -eq $code -and -not $wrong) "guard '$arguments' elevated=$elevated existing='$existing'" "$($r.Code) $($r.Out)"
}
# For someone else's desktop the home step reads HKLM only, never the administrator's own profile or packages.
$own = @'
function Test-HomeHealthy($c, [bool]$Machine) { if (-not $Machine) { throw 'wrong-user package probe' }; return $true }
function Test-Path { param($LiteralPath) return $true }
function Get-ItemProperty { param($LiteralPath, $ErrorAction)
    if ($LiteralPath -notlike 'HKLM:*') { throw 'wrong-user registry read' }
    return [pscustomobject]@{ GamingHomeApp = 'fixture!App' }
}
function Get-AppxPackage { throw 'wrong-user package access' }
function Get-Content { throw 'wrong-user profile access' }
$GuardUser = Resolve-GuardUser
Set-GamingHome (Read-Config)
'PROFILE-UNTOUCHED'
'@
$r = Invoke-Guard '' $true $desk $admin $own
Check ($r.Code -eq 0 -and $r.Out.Contains('PROFILE-UNTOUCHED')) 'an administrator''s own profile is left alone' $r.Out
$r = Invoke-Guard '' $true $desk $desk $own
Check ($r.Code -ne 0 -and $r.Out.Contains('wrong-user package probe')) 'the desktop user''s own profile is reached' $r.Out

# ---- the palette ----
$family = $cfg.palette.family
$palette = Get-Part $src 'function Set-MiOSPalette' '# The Xbox app''s sign-in autostart'
foreach ($set in $true, $false) {
    $env:LOCALAPPDATA = Join-Path $Tmp "local-$set"
    $toys = Join-Path $env:LOCALAPPDATA 'Microsoft\PowerToys\settings.json'
    $own = Join-Path $env:LOCALAPPDATA "Packages\$family\LocalState\settings.json"
    foreach ($f in $toys, $own) { [void](New-Item -ItemType Directory -Force -Path (Split-Path -Parent $f)) }
    Set-Content -LiteralPath $toys '{"enabled": {"CmdPal": true, "FancyZones": true}, "theme": "dark"}'
    Set-Content -LiteralPath $own '{"Hotkey": {"win": true, "ctrl": false, "alt": true, "shift": false, "code": 32, "key": ""}, "Other": 7}'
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
    $t, $o = (Get-Content -LiteralPath $toys -Raw), (Get-Content -LiteralPath $own -Raw) | ConvertFrom-Json
    if ($set) {
        Check (($removed -join ',') -ceq 'stock') 'only the stock palette is removed' ($removed -join ',')
        Check ($t.enabled.CmdPal -eq $false -and $t.enabled.FancyZones -and $t.theme -eq 'dark') 'only PowerToys'' palette is off' $t
        $key = $o.Hotkey | ConvertTo-Json -Compress
        Check ($key -ceq '{"win":true,"ctrl":false,"alt":false,"shift":false,"code":32,"key":""}') 'the palette opens with the configured key' $key
        Check ($o.UseLowLevelGlobalHotkey -eq $true -and $o.Other -eq 7) 'its other settings are kept' $o
    } else {
        Check ($removed.Count -eq 0 -and $t.enabled.CmdPal -and $o.Hotkey.alt) 'without a palette nothing changes' $t
    }
}

if ($script:Fail) { Write-Host "$($script:Fail) check(s) failed"; exit 1 }
POWERSHELL
