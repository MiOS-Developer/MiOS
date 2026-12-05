# AI-hint: Keeps MiOS-DEV running on a Windows host ([wsl2].keep_alive). WSL stops a guest about 15 seconds after the last Windows process that uses it exits, whatever its systemd services do, and nothing starts it again. -Install turns that timeout off in the account's .wslconfig, stages this script in its profile and starts it at each of its logons (HKCU\Run, no elevation); it then holds one `sleep infinity` in the guest and starts the guest again when it stops, so `wsl --shutdown` restarts it. It starts the guest only from a Windows desktop session, never from session 0 (services, SSH, tasks that run without a logon): WSL runs WSLg's window client (msrdc.exe) in the session that started the guest, and from session 0 no Linux window reaches the screen while WSLg's compositor restarts every 100 seconds. -Uninstall undoes all of that and lasts until somebody runs -Install on Windows. To stop the guest and free its memory: -Uninstall, then `wsl --shutdown`; -Install -Distro <name> brings it back.
# AI-related: usr/share/mios/mios.toml [wsl2], build-mios.ps1 (Set-MiosGuestKeepAlive), mios-wsl-keepalive.service, tests/powershell/WslKeepAlive.Tests.ps1
# AI-doc: usr/share/doc/mios/manual/windows.md

[CmdletBinding()]
param(
    [string]$Distro = '',
    [switch]$Install,
    [switch]$Uninstall,
    [switch]$FromConfig   # the installer, the uninstallers or the guest's boot: not the owner's own choice on Windows
)

function Get-MiosKeepAliveRunKey { 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' }

function Get-MiosKeepAliveGuest {
    # The distribution to hold: the last argument of the logon entry. Nothing once the keep-alive is uninstalled.
    $entry = Get-ItemProperty -Path (Get-MiosKeepAliveRunKey) -Name 'MiOS-Autostart' -ErrorAction SilentlyContinue
    if ($entry -and $entry.'MiOS-Autostart' -match 'mios-wsl-keepalive\.ps1" (\S+)$') { return $Matches[1] }
}

function Test-MiosInstallerRunning {
    # build-mios.ps1 has this mutex open while it runs: it stops, exports and replaces the distribution.
    try { [Threading.Mutex]::OpenExisting('Global\MiOS-Installer').Dispose(); return $true }
    catch [Threading.WaitHandleCannotBeOpenedException] { return $false }
    catch { return $true }   # it exists, and belongs to an elevated installer
}

function Get-MiosKeepAliveCommand {
    # The HKCU\Run value. Windows ignores a Run value over 260 characters, so it names powershell.exe by file name only.
    param([Parameter(Mandatory)][string]$BinDir, [Parameter(Mandatory)][string]$Distro)
    $value = 'wscript.exe //B "{0}\run-hidden.vbs" powershell.exe -NoProfile -ExecutionPolicy Bypass -File "{0}\mios-wsl-keepalive.ps1" {1}' -f $BinDir.TrimEnd('\'), $Distro
    if ($value.Length -gt 260) { throw "the logon command is $($value.Length) characters long; Windows ignores a Run value over 260" }
    return $value
}

function Get-MiosKeepAliveWslConfig {
    # .wslconfig with the idle shutdown of a distribution off ([general] instanceIdleTimeout=-1). KeepAlive false takes
    # that -1 out again. Every other line is kept, and the installers' .wslconfig writers keep this one.
    param([AllowEmptyString()][string]$Text = '', [Parameter(Mandatory)][bool]$KeepAlive)
    $out = New-Object System.Collections.Generic.List[string]
    $inside = $false; $placed = $false
    foreach ($line in ($Text.TrimEnd() -split "`r?`n")) {
        if ($line -match '^\s*\[') {
            $inside = $line -match '^\s*\[\s*general\s*\]'
            $out.Add($line)
            if ($inside -and $KeepAlive -and -not $placed) { $out.Add('instanceIdleTimeout=-1'); $placed = $true }
            continue
        }
        if ($inside -and $line -match '^\s*instanceIdleTimeout\s*=\s*(\S*)' -and ($KeepAlive -or $Matches[1] -eq '-1')) { continue }
        $out.Add($line)
    }
    if ($KeepAlive -and -not $placed) { $out.Add('[general]'); $out.Add('instanceIdleTimeout=-1') }
    return (($out -join "`r`n").Trim() + "`r`n")
}

function Set-MiosKeepAliveWslConfig {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][bool]$KeepAlive)
    $text = if (Test-Path -LiteralPath $Path) { [IO.File]::ReadAllText($Path) } else { '' }
    if (-not $text -and -not $KeepAlive) { return }
    $new = Get-MiosKeepAliveWslConfig -Text $text -KeepAlive $KeepAlive
    if ((($text -replace "`r", '').Trim()) -ceq (($new -replace "`r", '').Trim())) { return }
    [IO.File]::WriteAllText($Path, $new, (New-Object Text.UTF8Encoding($false)))   # a UTF-8 BOM makes WSL ignore [wsl2]
}

function Install-MiosKeepAlive {
    # Everything is written as the calling account, in its own profile: a standard account has no write access to
    # %ProgramData%\MiOS on a machine whose image created it as SYSTEM.
    param([Parameter(Mandatory)][string]$BinDir, [Parameter(Mandatory)][string]$Source, [Parameter(Mandatory)][string]$Distro)
    $command = Get-MiosKeepAliveCommand -BinDir $BinDir -Distro $Distro
    $null = New-Item -ItemType Directory -Force -Path $BinDir
    foreach ($name in 'run-hidden.vbs', 'mios-wsl-keepalive.ps1') {
        $from = Join-Path $Source $name
        $to = Join-Path $BinDir $name
        if ($from -ieq $to) { continue }
        if (-not (Test-Path -LiteralPath $from)) { throw "missing $from" }
        Copy-Item -LiteralPath $from -Destination $to -Force
    }
    $key = Get-MiosKeepAliveRunKey
    if (-not (Test-Path $key)) { $null = New-Item -Path $key -Force }
    Set-ItemProperty -Path $key -Name 'MiOS-Autostart' -Value $command -Force
    # Tasks that earlier installers registered for the same job.
    if (Get-Command Unregister-ScheduledTask -ErrorAction SilentlyContinue) {
        foreach ($task in 'MiOS-Autostart', 'MiOS-WSL-KeepAlive') {
            Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
        }
    }
}

function Set-MiosKeepAlive {
    # [wsl2].keep_alive is applied at every guest boot, so the owner's -Uninstall on Windows leaves a marker that only
    # the owner's -Install takes away.
    param([Parameter(Mandatory)][bool]$On, [string]$Distro = '', [switch]$FromConfig, [string]$Source = $PSScriptRoot)
    $bin = Join-Path $env:LOCALAPPDATA 'MiOS\bin'
    $off = Join-Path $env:LOCALAPPDATA 'MiOS\wsl-keep-alive.off'
    $wslConfig = Join-Path $env:USERPROFILE '.wslconfig'
    if (-not $On) {
        Remove-ItemProperty -Path (Get-MiosKeepAliveRunKey) -Name 'MiOS-Autostart' -ErrorAction SilentlyContinue
        Set-MiosKeepAliveWslConfig -Path $wslConfig -KeepAlive $false
        if (-not $FromConfig) { $null = New-Item -ItemType File -Force -Path $off }
        return 'MiOS-DEV is no longer started at logon'
    }
    if (-not $Distro) { throw 'name the guest to keep running: -Install -Distro <name> (wsl --list)' }
    if ($FromConfig -and (Test-Path -LiteralPath $off)) { return "left off: mios-wsl-keepalive.ps1 -Uninstall was run on this account ($off)" }
    Install-MiosKeepAlive -BinDir $bin -Source $Source -Distro $Distro
    Set-MiosKeepAliveWslConfig -Path $wslConfig -KeepAlive $true
    if (Test-Path -LiteralPath $off) { Remove-Item -LiteralPath $off }
    Start-Process -FilePath "$env:SystemRoot\System32\wscript.exe" -ArgumentList '//B', "`"$bin\run-hidden.vbs`"",
        'powershell.exe', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$bin\mios-wsl-keepalive.ps1`""
    return "$Distro is started and held open at each logon"
}

function Test-MiosDesktopSession {
    # True in a Windows desktop session (any session but 0). Session 0 holds services, the SSH server's logons and
    # scheduled tasks that run without a logon; a guest started there gets WSLg's window client in session 0 too.
    param([int]$SessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId)
    return ($SessionId -ne 0)
}

function Invoke-MiosKeepAlive {
    # One `sleep infinity` per pass. It returns when the guest stops (out of memory, `wsl --shutdown`, a reboot of the
    # guest, a WSL update); the next pass starts the guest again, later each time while it fails at once, not while the
    # installer works on it, and never after an uninstall. wsl.exe starts it, not `podman machine start`, which can
    # move the guest's ssh port to another one. Outside a desktop session it starts nothing (Test-MiosDesktopSession).
    param(
        [scriptblock]$Hold = { param($Name) & "$env:SystemRoot\System32\wsl.exe" -d $Name --exec /usr/bin/sleep infinity *> $null },
        [scriptblock]$Wait = { param($Seconds) Start-Sleep -Seconds $Seconds },
        [scriptblock]$Clock = { Get-Date },
        [bool]$DesktopSession = (Test-MiosDesktopSession)
    )
    if (-not $DesktopSession) {
        Write-Warning 'MiOS-DEV is not started from session 0: Linux windows would not reach the screen. It starts at the next logon to the Windows desktop.'
        return
    }
    $delay = 5
    while ($guest = Get-MiosKeepAliveGuest) {
        if (Test-MiosInstallerRunning) { & $Wait 10; continue }
        $started = & $Clock
        & $Hold $guest
        $delay = if (((& $Clock) - $started).TotalSeconds -lt 60) { [math]::Min($delay * 2, 300) } else { 5 }
        & $Wait $delay
    }
}

if ($MyInvocation.InvocationName -eq '.') { return }   # dot-sourced by the tests

if ($Install -or $Uninstall) {
    $ErrorActionPreference = 'Stop'
    Set-MiosKeepAlive -On (-not $Uninstall) -Distro $Distro -FromConfig:$FromConfig
    return
}

# One holder per Windows session; a second start ends here.
$ErrorActionPreference = 'Continue'
$mutex = New-Object System.Threading.Mutex($false, 'Local\MiOS-WSL-KeepAlive')
try { $owned = $mutex.WaitOne(0) } catch [System.Threading.AbandonedMutexException] { $owned = $true }
if (-not $owned) { return }
try { Invoke-MiosKeepAlive } finally { $mutex.ReleaseMutex(); $mutex.Dispose() }
