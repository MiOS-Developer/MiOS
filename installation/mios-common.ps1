# AI-hint: Shared library for the mios-install unified dispatcher and its wrapped entrypoints. Contains: 1. Enable-MiosVt / Get-MiosPalette / C / B / Rule / Write-MiosLine /...
# AI-doc: usr/share/doc/mios/manual/installation.md

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
if (-not (Get-Variable -Name Root -Scope Script -ErrorAction SilentlyContinue)) {
    $script:Root = Split-Path -Parent $PSScriptRoot
}

function Enable-MiosVt {
    if ($env:MIOS_NO_COLOR -or $env:NO_COLOR) { return $false }
    if ($env:OS -notmatch 'Windows') { return $true }
    try {
        $sig = '[DllImport("kernel32.dll")] public static extern IntPtr GetStdHandle(int n);' +
               '[DllImport("kernel32.dll")] public static extern bool GetConsoleMode(IntPtr h, out int m);' +
               '[DllImport("kernel32.dll")] public static extern bool SetConsoleMode(IntPtr h, int m);'
        $type = Add-Type -MemberDefinition $sig -Name ('MiosCommonVt_' + [Guid]::NewGuid().ToString('N')) -Namespace 'MiosVt' -PassThru -ErrorAction Stop
        $h = $type::GetStdHandle(-11); $m = 0
        if ($type::GetConsoleMode($h, [ref]$m)) {
            return [bool]$type::SetConsoleMode($h, ($m -bor 0x0004 -bor 0x0001))
        }
    } catch {}
    return $false
}

function Get-MiosSsotValue {
    param(
        [Parameter(Mandatory=$true)][string]$Section,
        [Parameter(Mandatory=$true)][string]$Key,
        [string]$Default = '',
        [string]$TomlPath = ''
    )
    $userHome = if ($env:USERPROFILE) { $env:USERPROFILE } else { $HOME }
    $candidatePaths = if ($TomlPath) { @($TomlPath) } else {
        @(
            (Join-Path $userHome '.config\mios\mios.toml'),
            'C:\ProgramData\MiOS\mios.toml',
            'C:\MiOS\usr\share\mios\mios.toml',
            'C:\Windows\Web\MiOS\mios.toml',
            'M:\etc\mios\mios.toml',
            'M:\usr\share\mios\mios.toml',
            (Join-Path (Split-Path -Parent $PSScriptRoot) 'mios.toml'),
            (Join-Path (Split-Path -Parent $PSScriptRoot) 'usr\share\mios\mios.toml'),
            '/usr/share/mios/mios.toml'
        )
    }
    foreach ($p in $candidatePaths) {
        if (-not (Test-Path -LiteralPath $p)) { continue }
        try {
            $raw = Get-Content -Raw -LiteralPath $p -ErrorAction Stop
            $secMatch = [regex]::Match($raw, "(?ms)^\s*\[" + [regex]::Escape($Section) + "\]\s*(.*?)(?=^\s*\[|\z)")
            if ($secMatch.Success) {
                $keyMatch = [regex]::Match($secMatch.Groups[1].Value, "(?m)^\s*" + [regex]::Escape($Key) + "\s*=\s*(?:`"([^`"]*)`"|'([^']*)'|(\S+))")
                if ($keyMatch.Success) {
                    for ($g = 1; $g -le 3; $g++) {
                        if ($keyMatch.Groups[$g].Success) { return $keyMatch.Groups[$g].Value }
                    }
                }
            }
        } catch {}
    }
    return $Default
}

# The shared mios.toml reader lives in automation/lib/MiOS.Toml.psm1 (one definition, every entrypoint imports it).
Import-Module (Join-Path (Split-Path -Parent $PSScriptRoot) 'automation/lib/MiOS.Toml.psm1') -Force -Global -DisableNameChecking

function Convert-MiosHexToRgb {
    param([string]$Hex, [int[]]$DefaultRgb)
    if ($Hex -and $Hex -match '^#?([0-9a-fA-F]{2})([0-9a-fA-F]{2})([0-9a-fA-F]{2})$') {
        try {
            return @(
                [convert]::ToInt32($Matches[1], 16),
                [convert]::ToInt32($Matches[2], 16),
                [convert]::ToInt32($Matches[3], 16)
            )
        } catch {}
    }
    return $DefaultRgb
}

function Get-MiosPalette {
    param([string]$TomlPath = '')
    $fallback = @{
        bg      = @(40,34,98)
        fg      = @(231,223,211)
        accent  = @(26,64,127)
        cursor  = @(243,92,21)
        success = @(62,119,101)
        warning = @(243,92,21)
        error   = @(220,39,27)
        muted   = @(148,142,142)
        subtle  = @(183,201,215)
    }
    $pal = @{}
    foreach ($k in $fallback.Keys) {
        $defHex = '#{0:X2}{1:X2}{2:X2}' -f $fallback[$k][0], $fallback[$k][1], $fallback[$k][2]
        $hex = Get-MiosSsotValue -Section 'colors' -Key $k -Default $defHex -TomlPath $TomlPath
        $pal[$k] = Convert-MiosHexToRgb $hex $fallback[$k]
    }
    return $pal
}

$script:MiosVtOk = Enable-MiosVt
$script:Pal      = Get-MiosPalette
$script:TomlPath = @(
    (Join-Path (Split-Path -Parent $PSScriptRoot) 'mios.toml'),
    'C:\MiOS\usr\share\mios\mios.toml'
) | Where-Object { Test-Path $_ } | Select-Object -First 1

function C {
    param([int[]]$rgb, [string]$t)
    if (-not $script:MiosVtOk -or $env:MIOS_NO_COLOR -or $env:NO_COLOR) { return $t }
    $e = [char]27
    return "$e[38;2;$($rgb[0]);$($rgb[1]);$($rgb[2])m$t$e[0m"
}

function B {
    param([string]$t)
    if (-not $script:MiosVtOk -or $env:MIOS_NO_COLOR -or $env:NO_COLOR) { return $t }
    $e = [char]27
    return "$e[1m$t$e[0m"
}

function Rule {
    param([int]$Width = 64)
    return (C $script:Pal.muted ("=" * $Width))
}

function Write-MiosLine {
    param([string]$Level, [string]$Message)
    $tag = switch ($Level.ToLower()) {
        'info'  { C $script:Pal.accent  (B '[INFO]') }
        'warn'  { C $script:Pal.warning (B '[WARN]') }
        'err'   { C $script:Pal.error   (B '[FAIL]') }
        'pass'  { C $script:Pal.success (B '[PASS]') }
        default { C $script:Pal.muted   (B "[$Level]") }
    }
    Write-Host "  $tag $Message"
}

function Write-MiosKV {
    param([string]$Key, [string]$Value)
    $k = (C $script:Pal.subtle ("{0,-14}" -f $Key))
    $v = (C $script:Pal.fg $Value)
    Write-Host "  $k : $v"
}

function Test-MiosAdmin {
    if ($env:OS -notmatch 'Windows') { return $true }
    try {
        $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
        $pr = New-Object System.Security.Principal.WindowsPrincipal($id)
        return $pr.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch { return $false }
}

function Invoke-MiosSelfElevate {
    param(
        [string]$ScriptPath = $MyInvocation.PSCommandPath,
        [string[]]$ArgList = @()
    )
    if (Test-MiosAdmin) { return $true }
    if ($env:NONINTERACTIVE -eq '1') {
        if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
            Write-MiosLine 'err' 'Administrator privileges required for non-interactive execution.'
        } else {
            Write-Error 'Administrator privileges required for non-interactive execution.'
        }
        exit 1
    }
    if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
        Write-MiosLine 'warn' 'Requesting administrator privileges (UAC prompt)...'
    } else {
        Write-Host '  [*] Requesting administrator privileges (UAC prompt)...' -ForegroundColor Yellow
    }
    if (-not $ScriptPath) {
        $ScriptPath = $MyInvocation.ScriptName
    }
    $psBin = if (Get-Command pwsh.exe -ErrorAction SilentlyContinue) { 'pwsh.exe' } else { 'powershell.exe' }
    $psArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $ScriptPath) + $ArgList
    try {
        $proc = Start-Process $psBin -ArgumentList $psArgs -Verb RunAs -PassThru
        $proc.WaitForExit()
        exit $proc.ExitCode
    } catch {
        if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
            Write-MiosLine 'err' 'Elevation declined or failed.'
        } else {
            Write-Error 'Elevation declined or failed.'
        }
        exit 1
    }
}

function Ensure-MiosBootstrapRepo {
    param(
        [string]$TargetDir = 'C:\mios-bootstrap',
        [string]$RepoUrl = 'https://github.com/mios-dev/mios-bootstrap.git',
        [string]$ZipUrl = 'https://codeload.github.com/mios-dev/mios-bootstrap/zip/refs/heads/main',
        [string]$SentinelFile = 'field\autounattend\Build-MiOSXboxISO.ps1'
    )
    if (Get-Command Get-MiosTomlValue -ErrorAction SilentlyContinue) {
        $cfgRepo = Get-MiosTomlValue -Key 'bootstrap.mios_repo' -Default $RepoUrl
        if ($cfgRepo) { $RepoUrl = $cfgRepo }
        $cfgDir = Get-MiosTomlValue -Key 'bootstrap.bootstrap_repo' -Default $TargetDir
        if ($cfgDir) { $TargetDir = $cfgDir }
    }

    $sentinelPath = Join-Path $TargetDir $SentinelFile
    if (Test-Path $sentinelPath) { return $TargetDir }

    if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
        Write-MiosLine 'info' "mios-bootstrap repo missing -- fetching to $TargetDir ..."
    } else {
        Write-Host "  [*] mios-bootstrap repo missing -- fetching to $TargetDir ..." -ForegroundColor Cyan
    }

    if (Get-Command git -ErrorAction SilentlyContinue) {
        try { & git clone --depth 1 $RepoUrl $TargetDir 2>&1 | Out-Null } catch {}
    }

    if (-not (Test-Path $sentinelPath)) {
        $zip = Join-Path $env:TEMP 'mios-bootstrap.zip'
        $tmp = Join-Path $env:TEMP ('mios-bs-' + [System.Guid]::NewGuid().ToString('N').Substring(0,8))
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            Invoke-WebRequest -Uri $ZipUrl -OutFile $zip -UseBasicParsing -ErrorAction Stop
            Expand-Archive -Path $zip -DestinationPath $tmp -Force
            $inner = Get-ChildItem $tmp -Directory | Select-Object -First 1
            if ($inner) {
                New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
                Copy-Item -Path (Join-Path $inner.FullName '*') -Destination $TargetDir -Recurse -Force
            }
        } catch {
            if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
                Write-MiosLine 'warn' "Fetch failed: $($_.Exception.Message)"
            } else {
                Write-Host "  [!] Fetch failed: $($_.Exception.Message)" -ForegroundColor Yellow
            }
        } finally {
            Remove-Item $zip,$tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not (Test-Path $sentinelPath)) {
        if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
            Write-MiosLine 'err' "Failed to fetch mios-bootstrap repository to $TargetDir (sentinel $SentinelFile missing)"
        } else {
            Write-Error "Failed to fetch mios-bootstrap repository to $TargetDir (sentinel $SentinelFile missing)"
        }
        exit 1
    }

    return $TargetDir
}

function Ensure-MiosRepo {
    param([string]$TargetDir = 'C:\mios-bootstrap')
    return (Ensure-MiosBootstrapRepo -TargetDir $TargetDir)
}

function Get-MiosNativeBinCandidates {
    @($env:MIOS_NATIVE_BIN, "$env:SystemDrive\MiOS\bin", "$env:LOCALAPPDATA\MiOS\bin") | Where-Object { $_ }
}

function Find-MiosNativeFile {
    param([Parameter(Mandatory=$true)][string]$Name)
    Get-MiosNativeBinCandidates | ForEach-Object { Join-Path $_ $Name } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
}

function Resolve-MiosMonitorProgram { Find-MiosNativeFile 'mios-mon.exe' }

function Get-MiosMonitorMissingText {
    $program = Join-Path (Get-MiosNativeBinCandidates | Select-Object -First 1) 'mios-mon.exe'
    $log = @($env:MIOS_BUILD_LOG, $env:MIOS_UNIFIED_LOG) | Where-Object { $_ } | Select-Object -First 1
    $where = if ($log) { " The build log is $log." } else { '' }
    "MiOS monitor is not installed yet ($program).$where"
}

# Distro and user of this installation, only while that distro runs: a monitor never starts one.
function Get-MiosRunningGuest {
    $binding = Find-MiosNativeFile 'native-binding.json'
    if ($binding) {
        $guest = Get-Content -Raw -LiteralPath $binding | ConvertFrom-Json
        $names = @($guest.distro); $user = $guest.linuxUser
    } else {
        $machine = Get-MiosSsotValue -Section 'bootstrap.dev_vm' -Key 'machine_name'
        $names = @("podman-$machine", (Get-MiosSsotValue -Section 'bootstrap.dev_vm' -Key 'wsl_distro'))
        $user = Get-MiosSsotValue -Section 'identity' -Key 'username'
    }
    if (-not $user -or -not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) { return }
    $running = @(& wsl.exe --list --running --quiet) -replace "`0", '' | ForEach-Object { $_.Trim() }
    $names | Where-Object { $_ -and $running -contains $_ } | Select-Object -First 1 |
        ForEach-Object { [pscustomobject]@{ Distro = $_; User = $user } }
}

# The monitor on this console: its own program, else the guest's, else one line and exit code 1.
function Invoke-MiosMonitor {
    param([string[]]$Arguments = @())
    $mon = Resolve-MiosMonitorProgram
    if ($mon) { & $mon @Arguments; return }
    $guest = Get-MiosRunningGuest
    if ($guest) { & wsl.exe -d $guest.Distro -u $guest.User -- /usr/bin/mios mon @Arguments; return }
    Write-MiosLine 'warn' (Get-MiosMonitorMissingText)
    $global:LASTEXITCODE = 1
}

function Center-MiosMonitorWindow {
    param([int]$WantedWidth = 0, [int]$WantedHeight = 0)
    if (-not ([System.Management.Automation.PSTypeName]'MiosMonitorCenter').Type) {
        Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class MiosMonitorCenter {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr param);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct MonitorInfo { public int cbSize; public Rect monitor, work; public uint flags; }
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc callback, IntPtr param);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int length);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Auto)] public static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int command);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    public static bool Center(int wantedWidth = 0, int wantedHeight = 0) {
        bool centered = false;
        EnumWindows((hwnd, param) => {
            if (!IsWindowVisible(hwnd)) return true;
            StringBuilder title = new StringBuilder(256);
            if (GetWindowText(hwnd, title, title.Capacity) <= 0 ||
                title.ToString().IndexOf("MiOS Build Monitor", StringComparison.OrdinalIgnoreCase) < 0) return true;
            IntPtr previous = IntPtr.Zero;
            try { previous = SetThreadDpiAwarenessContext(new IntPtr(-4)); } catch (EntryPointNotFoundException) {}
            try {
                ShowWindow(hwnd, 9);
                Rect rect;
                MonitorInfo info = new MonitorInfo();
                info.cbSize = Marshal.SizeOf(typeof(MonitorInfo));
                IntPtr monitor = MonitorFromWindow(hwnd, 2);
                if (monitor != IntPtr.Zero && GetMonitorInfo(monitor, ref info) && GetWindowRect(hwnd, out rect)) {
                    int width = (wantedWidth > 0) ? Math.Min(wantedWidth, info.work.Right - info.work.Left) : Math.Min(rect.Right - rect.Left, info.work.Right - info.work.Left);
                    int height = (wantedHeight > 0) ? Math.Min(wantedHeight, info.work.Bottom - info.work.Top) : Math.Min(rect.Bottom - rect.Top, info.work.Bottom - info.work.Top);
                    if (width > 0 && height > 0) {
                        int x = info.work.Left + (info.work.Right - info.work.Left - width) / 2;
                        int y = info.work.Top + (info.work.Bottom - info.work.Top - height) / 2;
                        centered = SetWindowPos(hwnd, IntPtr.Zero, x, y, width, height, 0x14);
                        SetWindowPos(hwnd, new IntPtr(-1), 0, 0, 0, 0, 0x03);
                        SetWindowPos(hwnd, new IntPtr(-2), 0, 0, 0, 0, 0x03);
                        SetForegroundWindow(hwnd);
                    }
                }
            } finally { if (previous != IntPtr.Zero) SetThreadDpiAwarenessContext(previous); }
            return false;
        }, IntPtr.Zero);
        return centered;
    }
}
'@ -ErrorAction Stop
    }
    return [MiosMonitorCenter]::Center($WantedWidth, $WantedHeight)
}

function Start-MiosMonitor {
    param([string]$LogPath, [string]$MarkerPath, [string]$Title = 'MiOS-Field', [switch]$InProcess)
    if ("$($env:MIOS_NO_MONITOR)".ToLower() -in @('1','true','yes','on') -or
        "$($env:MIOS_HEADLESS)".ToLower() -in @('1','true','yes','on')) { return $null }

    $mon = Resolve-MiosMonitorProgram
    if (-not $mon) { return $null }

    $cols = [int](Get-MiosSsotValue -Section 'terminal.monitor' -Key 'cols' -Default '80')
    $rows = [int](Get-MiosSsotValue -Section 'terminal.monitor' -Key 'rows' -Default '20')
    $cellW = [int](Get-MiosSsotValue -Section 'theme.font' -Key 'cell_w_px' -Default '10')
    $cellH = [int](Get-MiosSsotValue -Section 'theme.font' -Key 'cell_h_px' -Default '20')
    $chromeW = [int](Get-MiosSsotValue -Section 'theme.font' -Key 'chrome_w_px' -Default '20')
    $chromeH = [int](Get-MiosSsotValue -Section 'theme.font' -Key 'chrome_h_px' -Default '12')
    $wantedW = ($cols * $cellW) + $chromeW
    $wantedH = ($rows * $cellH) + $chromeH

    $alreadyRunning = Get-CimInstance Win32_Process -Filter "Name = 'mios-mon.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -match '--pipeline' } |
        Select-Object -First 1
    if ($alreadyRunning -and (Center-MiosMonitorWindow -WantedWidth $wantedW -WantedHeight $wantedH)) { return $alreadyRunning }

    if ($InProcess) {
        $env:MIOS_MONITOR_RUNNING = '1'
        & $mon --pipeline
        return $null
    }

    $wtExe = Get-Command wt.exe -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source
    if (-not $wtExe) { return $null }
    $profile = Get-MiosSsotValue -Section 'theme.terminal' -Key 'profile_name' -Default 'MiOS-WIN'
    $scheme = Get-MiosSsotValue -Section 'theme.terminal' -Key 'scheme_name' -Default 'MiOS'
    $mode = Get-MiosSsotValue -Section 'theme' -Key 'launch_mode' -Default 'focus'
    Add-Type -AssemblyName System.Windows.Forms
    $work = [System.Windows.Forms.Screen]::FromPoint([System.Windows.Forms.Cursor]::Position).WorkingArea
    $x = [int]($work.X + [Math]::Max(0, $work.Width - $wantedW) / 2)
    $y = [int]($work.Y + [Math]::Max(0, $work.Height - $wantedH) / 2)
    $modeArgs = switch ($mode) {
        'focus' { @('--focus') }
        'maximized' { @('--maximized') }
        'maximizedFocus' { @('--maximized', '--focus') }
        'fullscreen' { @('--fullscreen') }
        'focusFullscreen' { @('--fullscreen', '--focus') }
        default { @() }
    }
    $modeText = @($modeArgs) -join ' '

    $tmuxExe = Get-Command tmux.exe -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source
    if (-not $tmuxExe) {
        foreach ($tc in @(
            "$env:LOCALAPPDATA\Microsoft\WinGet\Links\tmux.exe",
            "$env:ProgramFiles\WinGet\Links\tmux.exe"
        )) { if (Test-Path -LiteralPath $tc) { $tmuxExe = $tc; break } }
    }
    if ($tmuxExe) {
        & $tmuxExe kill-session -t mios-mon 2>$null
        $pwsh = (Get-Command pwsh.exe -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty Source)
        if (-not $pwsh) {
            foreach ($cand in @(
                "$env:LOCALAPPDATA\Microsoft\WindowsApps\pwsh.exe",
                "$env:ProgramFiles\PowerShell\7\pwsh.exe",
                "$env:ProgramFiles\PowerShell\7-preview\pwsh.exe"
            )) {
                if (Test-Path -LiteralPath $cand) { $pwsh = $cand; break }
            }
        }
        if (-not $pwsh) { $pwsh = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" }
        $monitorShell = $pwsh

        $interactiveProfile = if (Test-Path -LiteralPath 'M:\MiOS\powershell\profile.ps1') {
            'M:\MiOS\powershell\profile.ps1'
        } elseif (Test-Path -LiteralPath "$env:USERPROFILE\Documents\PowerShell\Microsoft.PowerShell_profile.ps1") {
            "$env:USERPROFILE\Documents\PowerShell\Microsoft.PowerShell_profile.ps1"
        } else { '' }

        $interactiveShell = if ($interactiveProfile) {
            "$pwsh -NoLogo -NoExit -Command `"`$env:MIOS_APP_CONTEXT='1'; . '$interactiveProfile'`""
        } else {
            "$pwsh -NoLogo -NoExit"
        }

        $monRunner = "`"$mon`" --pipeline"
        if ($mode -in @('fullscreen', 'focusFullscreen')) {
            # 1 + 4 Expanded View: Head (smaller ~38%) on LEFT, Monitor + 3 Workers (2x2 grid ~62%) on RIGHT
            & $tmuxExe new-session -d -s mios-mon -n "MiOS" -x $cols -y $rows $interactiveShell
            & $tmuxExe set-option -w -t mios-mon:0 automatic-rename off
            & $tmuxExe rename-window -t mios-mon:0 "MiOS"
            & $tmuxExe split-window -h -p 62 -t mios-mon:0.0 $monRunner
            & $tmuxExe split-window -v -t mios-mon:0.1 $interactiveShell
            & $tmuxExe split-window -h -t mios-mon:0.1 $interactiveShell
            & $tmuxExe split-window -h -t mios-mon:0.2 $interactiveShell
            & $tmuxExe select-pane -t mios-mon:0.1
        } elseif ($cols -ge $rows) {
            # Landscape Golden Ratio: Head (smaller 38.2%) on LEFT, Monitor (bigger 61.8%) on RIGHT
            & $tmuxExe new-session -d -s mios-mon -n "MiOS" -x $cols -y $rows $interactiveShell
            & $tmuxExe set-option -w -t mios-mon:0 automatic-rename off
            & $tmuxExe rename-window -t mios-mon:0 "MiOS"
            & $tmuxExe split-window -h -p 62 -t mios-mon:0.0 $monRunner
            & $tmuxExe select-pane -t mios-mon:0.1
        } else {
            # Portrait & Mobile Golden Ratio: Monitor (bigger 61.8%) on TOP, Head (smaller 38.2%) on BOTTOM
            & $tmuxExe new-session -d -s mios-mon -n "MiOS" -x $cols -y $rows $monRunner
            & $tmuxExe set-option -w -t mios-mon:0 automatic-rename off
            & $tmuxExe rename-window -t mios-mon:0 "MiOS"
            & $tmuxExe split-window -v -p 38 -t mios-mon:0.0 $interactiveShell
            & $tmuxExe select-pane -t mios-mon:0.0
        }
        $wtInner = "`"$tmuxExe`" attach-session -t mios-mon"
    } else {
        $wtInner = "`"$mon`" --pipeline"
    }
    $wtArgs = "$modeText --pos `"$x,$y`" --size `"$cols,$rows`" -w new new-tab --profile `"$profile`" --colorScheme `"$scheme`" --title `"MiOS Build Monitor`" $wtInner"
    try {
        $p = Start-Process -FilePath $wtExe -ArgumentList $wtArgs -WindowStyle Normal -PassThru -ErrorAction Stop
        $deadline = (Get-Date).AddSeconds(6)
        while ((Get-Date) -lt $deadline) {
            [void](Center-MiosMonitorWindow -WantedWidth $wantedW -WantedHeight $wantedH)
            Start-Sleep -Milliseconds 250
        }
        return $p
    } catch { return $null }
}

function Read-MiosSecret {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory=$false)][string]$Prompt = "Secret:",
        [switch]$AsSecureString,
        [switch]$PersistDpapi,
        [string]$PersistPath = ""
    )
    if ($Prompt) {
        Write-Host "  $Prompt " -NoNewline -ForegroundColor White
    }

    $secure = Read-Host -MaskInput -AsSecureString
    if ($AsSecureString) {
        return $secure
    }

    $bstr = [System.Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
    $plain = ""
    try {
        $plain = [System.Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
    } finally {
        [System.Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
    }

    if ($PersistDpapi) {
        if (-not $PersistPath) {
            $MiosAppDir = Join-Path $env:LOCALAPPDATA "MiOS"
            if (-not (Test-Path $MiosAppDir)) { New-Item -ItemType Directory -Path $MiosAppDir -Force | Out-Null }
            $PersistPath = Join-Path $MiosAppDir ".mios-secrets.dpapi"
        }
        $dir = Split-Path $PersistPath -Parent
        if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }

        $encrypted = ConvertFrom-SecureString -SecureString $secure
        Set-Content -Path $PersistPath -Value $encrypted -Encoding UTF8

        try {
            $acl = Get-Acl $PersistPath
            $acl.SetAccessRuleProtection($true, $false)
            $rule = New-Object System.Security.AccessControl.FileSystemAccessRule(
                [System.Security.Principal.WindowsIdentity]::GetCurrent().Name,
                "FullControl", "Allow"
            )
            $acl.AddAccessRule($rule)
            Set-Acl $PersistPath $acl
        } catch {}
    }

    return $plain
}

function Get-MiosSecretDpapi {
    param([string]$PersistPath = "")
    if (-not $PersistPath) {
        $PersistPath = Join-Path $env:LOCALAPPDATA "MiOS\.mios-secrets.dpapi"
    }
    if (-not (Test-Path $PersistPath)) { return $null }
    try {
        $encrypted = Get-Content -Raw -Path $PersistPath
        return ConvertTo-SecureString $encrypted.Trim()
    } catch {
        return $null
    }
}

function Resolve-MiosDistro {
    param([string]$Default = 'podman-MiOS-DEV')
    if ($env:MIOS_WSL_DISTRO) { return $env:MIOS_WSL_DISTRO }
    try {
        $lxss = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
        if (Test-Path $lxss) {
            $all = @(Get-ChildItem $lxss -ErrorAction SilentlyContinue |
                     ForEach-Object { (Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue).DistributionName } |
                     Where-Object { $_ })
            $resolved = ($all | Where-Object { $_ -match 'MiOS' } | Select-Object -First 1)
            if ($resolved) { return $resolved }
            $defGuid = (Get-ItemProperty $lxss -Name DefaultDistribution -ErrorAction SilentlyContinue).DefaultDistribution
            if ($defGuid) {
                $defName = (Get-ItemProperty (Join-Path $lxss $defGuid) -ErrorAction SilentlyContinue).DistributionName
                if ($defName) { return $defName }
            }
            if ($all.Count -gt 0) { return $all[0] }
        }
    } catch {}
    return $Default
}

# ============================================================================
#  MiOS-Data & OCI Bulk Staging (task_239 / task_3411)
# ============================================================================

function Read-MiosTarEntry {
    param([string]$ArchivePath, [string]$Entry, [switch]$KeepBytes)
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = (Get-Command tar.exe -ErrorAction Stop).Source
    $start.Arguments = '-xOf "' + $ArchivePath + '" "' + $Entry + '"'
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.CreateNoWindow = $true
    $process = [System.Diagnostics.Process]::Start($start)
    $sha = [Security.Cryptography.SHA256]::Create()
    $memory = if ($KeepBytes) { New-Object IO.MemoryStream } else { $null }
    $buffer = New-Object byte[] (1024 * 1024)
    [long]$size = 0
    try {
        while (($count = $process.StandardOutput.BaseStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $null = $sha.TransformBlock($buffer, 0, $count, $buffer, 0)
            if ($memory) { $memory.Write($buffer, 0, $count) }
            $size += $count
        }
        $null = $sha.TransformFinalBlock([byte[]]@(), 0, 0)
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { throw "Cannot read OCI tar entry $Entry" }
        return [pscustomobject]@{
            Size = $size
            Sha256 = (-join ($sha.Hash | ForEach-Object { $_.ToString('x2') }))
            Bytes = if ($memory) { $memory.ToArray() } else { $null }
        }
    } finally {
        if ($memory) { $memory.Dispose() }
        $sha.Dispose()
        $process.Dispose()
    }
}

function Assert-MiosOCIBlob {
    param([string]$ArchivePath, [hashtable]$Entries, $Descriptor, [switch]$KeepBytes)
    if ($Descriptor.digest -notmatch '^sha256:([a-fA-F0-9]{64})$') { throw 'Invalid OCI descriptor digest' }
    $expected = $Matches[1]
    $key = "blobs/sha256/$expected"
    if (-not $Entries.ContainsKey($key)) { throw "Missing OCI blob $key" }
    $blob = Read-MiosTarEntry -ArchivePath $ArchivePath -Entry $Entries[$key] -KeepBytes:$KeepBytes
    if ($blob.Size -ne [long]$Descriptor.size -or $blob.Sha256 -ine $expected) { throw "OCI blob mismatch: $key" }
    return $blob
}

function Test-MiosOCIArchive {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$ArchiveFilePath)
    if (-not (Test-Path -LiteralPath $ArchiveFilePath -PathType Leaf) -or
        (Get-Item -LiteralPath $ArchiveFilePath).Length -eq 0 -or
        -not (Get-Command tar.exe -ErrorAction SilentlyContinue)) { return $false }
    try {
        $entries = @{}
        foreach ($entry in @(& tar.exe -tf $ArchiveFilePath 2>$null)) {
            if ($entry -match '(^/|^[A-Za-z]:|(^|/|\\)\.\.(/|\\|$))') { return $false }
            $key = $entry -replace '^\./', ''
            if ($entries.ContainsKey($key)) { return $false }
            $entries[$key] = $entry
        }
        if ($LASTEXITCODE -ne 0 -or -not $entries.ContainsKey('oci-layout') -or -not $entries.ContainsKey('index.json')) { return $false }
        $layoutBytes = (Read-MiosTarEntry -ArchivePath $ArchiveFilePath -Entry $entries['oci-layout'] -KeepBytes).Bytes
        $indexBytes = (Read-MiosTarEntry -ArchivePath $ArchiveFilePath -Entry $entries['index.json'] -KeepBytes).Bytes
        $layout = [Text.Encoding]::UTF8.GetString($layoutBytes) | ConvertFrom-Json
        $index = [Text.Encoding]::UTF8.GetString($indexBytes) | ConvertFrom-Json
        if ($layout.imageLayoutVersion -ne '1.0.0' -or $index.schemaVersion -ne 2 -or @($index.manifests).Count -eq 0) { return $false }
        foreach ($descriptor in @($index.manifests)) {
            if ($descriptor.mediaType -ne 'application/vnd.oci.image.manifest.v1+json') { return $false }
            $manifestBlob = Assert-MiosOCIBlob -ArchivePath $ArchiveFilePath -Entries $entries -Descriptor $descriptor -KeepBytes
            $manifest = [Text.Encoding]::UTF8.GetString($manifestBlob.Bytes) | ConvertFrom-Json
            if ($manifest.schemaVersion -ne 2 -or @($manifest.layers).Count -eq 0) { return $false }
            $configBlob = Assert-MiosOCIBlob -ArchivePath $ArchiveFilePath -Entries $entries -Descriptor $manifest.config -KeepBytes
            $config = [Text.Encoding]::UTF8.GetString($configBlob.Bytes) | ConvertFrom-Json
            if ($config.os -ne 'linux' -or @($config.rootfs.diff_ids).Count -ne @($manifest.layers).Count) { return $false }
            foreach ($layer in @($manifest.layers)) {
                if ([long]$layer.size -le 0) { return $false }
                $null = Assert-MiosOCIBlob -ArchivePath $ArchiveFilePath -Entries $entries -Descriptor $layer
            }
        }
        return $true
    } catch { return $false }
}

function New-MiosOCIArchive {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$DestinationTarPath,
          [Parameter(Mandatory)][string]$SourceArchivePath)
    if (-not (Test-MiosOCIArchive -ArchiveFilePath $SourceArchivePath)) { throw "No valid bootable MiOS OCI archive at $SourceArchivePath" }
    Copy-Item -LiteralPath $SourceArchivePath -Destination $DestinationTarPath -Force
}

function Expand-MiosOCIImage {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string]$ArchiveFilePath,

        [Parameter(Mandatory = $true)]
        [string]$DestinationPath
    )
    if (-not (Test-Path -LiteralPath $ArchiveFilePath)) {
        $global:LASTEXITCODE = 1
        return $false
    }
    if (-not (Test-MiosOCIArchive -ArchiveFilePath $ArchiveFilePath)) { $global:LASTEXITCODE = 1; return $false }
    $null = New-Item -ItemType Directory -Force -Path $DestinationPath
    try {
        if (Get-Command tar.exe -ErrorAction SilentlyContinue) {
            & tar.exe -xf $ArchiveFilePath -C $DestinationPath 2>&1 | Out-Null
        }
        $hasLayout = Test-Path -LiteralPath (Join-Path $DestinationPath "oci-layout")
        $hasIndex = Test-Path -LiteralPath (Join-Path $DestinationPath "index.json")
        $hasBlobs = Test-Path -LiteralPath (Join-Path $DestinationPath "blobs")
        if ($hasLayout -and $hasIndex -and $hasBlobs) {
            $global:LASTEXITCODE = 0
            return $true
        } else {
            $global:LASTEXITCODE = 1
            return $false
        }
    } catch {
        $global:LASTEXITCODE = 1
        return $false
    }
}

# First string value of [<Section>].<Key> across the given mios.toml files (first file that
# has it wins). Returns '' when none has it: callers never default it.
function Get-MiosFieldTomlValue {
    param(
        [Parameter(Mandatory = $true)][string]$Section,
        [Parameter(Mandatory = $true)][string]$Key,
        [string[]]$Paths
    )
    $rxSec = '(?ms)^\s*\[' + [regex]::Escape($Section) + '\][ \t]*\r?\n(?<body>.*?)(?=^\s*\[|\z)'
    $rxKey = '(?m)^\s*' + [regex]::Escape($Key) + '\s*=\s*"(?<v>[^"]*)"'
    foreach ($path in $Paths) {
        if (-not $path -or -not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
        try { $text = [System.IO.File]::ReadAllText($path) } catch { continue }
        $mSec = [regex]::Match($text, $rxSec)
        if (-not $mSec.Success) { continue }
        $mKey = [regex]::Match($mSec.Groups['body'].Value, $rxKey)
        if ($mKey.Success -and $mKey.Groups['v'].Value.Trim()) { return $mKey.Groups['v'].Value.Trim() }
    }
    return ''
}

# [field.data_partition].image_archive: the OCI archive's path inside MiOS-Data. The stager
# writes it there and tools/install.sh reads it there. A path that leaves the volume is refused.
function Get-MiosFieldImageArchive {
    param([string[]]$Paths)
    $rel = (Get-MiosFieldTomlValue -Section 'field.data_partition' -Key 'image_archive' -Paths $Paths).Replace('\', '/').TrimStart('/')
    if (-not $rel -or ('/' + $rel + '/').Contains('/../')) { return '' }
    return $rel
}

# ADR-0008 D4 / task_241: the offline dnf, flatpak and pip mirrors inside MiOS-Data, twin of
# invoke_mios_data_mirrors in mios-common.sh. The SSOT lists ([packages].sections closure,
# [desktop].flatpaks, [packages.ai].python_requirements) and [field.mirrors] are read by the one
# planner that file carries (MIOS_FIELD_MIRROR_PLAN_PY), run with python. Best effort per tool:
# a missing tool, list or key is a named skip in the returned record, never a failed stage.
function Invoke-MiosDataMirrors {
    param(
        [Parameter(Mandatory = $true)][string]$DataDir,
        [string]$SourceRoot = '',
        [string]$RepoRoot = '',
        [string[]]$Paths
    )
    $result = [ordered]@{}
    $record = {
        param($name, $status, $sub, $reason, $requested, $count, $tool)
        $result[$name] = [ordered]@{
            status = $status; path = $(if ($sub) { "MiOS-Data/$sub" } else { '' })
            requested = [int]$requested; count = [int]$count; tool = [string]$tool; reason = [string]$reason
        }
        if ($status -ne 'ok') { Write-Host "  [WARN] Offline $name mirror: $status$(if ($reason) { " ($reason)" })" -ForegroundColor Yellow }
    }
    $python = $null
    foreach ($cand in @('python3', 'python')) {
        $cmd = Get-Command $cand -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($cmd) { $python = $cmd.Source; break }
    }
    $planner = ''
    $commonSh = Join-Path $PSScriptRoot 'mios-common.sh'
    if (Test-Path -LiteralPath $commonSh -PathType Leaf) {
        $m = [regex]::Match([System.IO.File]::ReadAllText($commonSh), "(?ms)^MIOS_FIELD_MIRROR_PLAN_PY='(?<py>.*?)^'")
        if ($m.Success) { $planner = $m.Groups['py'].Value }
    }
    $plan = Join-Path ([System.IO.Path]::GetTempPath()) ("mios-mirrors-" + [guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Force -Path $plan
    $lines = @()
    if (-not $python) {
        $why = 'python3/python not found (needed to read the SSOT lists)'
    } elseif (-not $planner) {
        $why = "the mirror planner was not found in $commonSh"
    } else {
        $why = 'could not read the SSOT for this mirror'
        $pyFile = Join-Path $plan 'plan.py'
        [System.IO.File]::WriteAllText($pyFile, $planner)
        $existing = @($Paths | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) })
        $lines = @(& $python $pyFile $plan $SourceRoot.TrimEnd('/', '\') $RepoRoot @existing 2>$null)
    }
    foreach ($line in $lines) {
        $f = ([string]$line).Split("`t")
        if ($f.Count -lt 4) { continue }
        $name = $f[0]; $state = $f[1]; $sub = $f[2]; $reason = $f[3]
        $itemsFile = Join-Path $plan "$name.items"
        $items = @()
        if (Test-Path -LiteralPath $itemsFile) { $items = @(Get-Content -LiteralPath $itemsFile | Where-Object { $_ }) }
        if ($state -ne 'run') { & $record $name $state $sub $reason $items.Count 0 ''; continue }
        $dest = Join-Path $DataDir $sub
        $null = New-Item -ItemType Directory -Force -Path $dest
        switch ($name) {
            'dnf' {
                if (-not (Get-Command dnf -CommandType Application -ErrorAction SilentlyContinue)) { & $record $name 'skipped' $sub 'dnf not found on PATH' $items.Count 0 ''; break }
                Write-Host "Mirroring $($items.Count) rpm package(s) into $dest..." -ForegroundColor Cyan
                & dnf download --resolve --alldeps --destdir (Join-Path $dest 'Packages') @items | Out-Host
                $rc = $LASTEXITCODE; $tool = 'dnf'
                if ($rc -ne 0) { $status = 'failed'; $why2 = "dnf download exited $rc" }
                elseif (-not (Get-Command createrepo_c -CommandType Application -ErrorAction SilentlyContinue)) {
                    $status = 'incomplete'; $why2 = 'createrepo_c not found on PATH: packages downloaded without repo metadata'
                } else {
                    $tool = 'dnf+createrepo_c'
                    & createrepo_c --update $dest | Out-Host
                    if ($LASTEXITCODE -eq 0) { $status = 'ok'; $why2 = '' } else { $status = 'failed'; $why2 = "createrepo_c exited $LASTEXITCODE" }
                }
                $count = @(Get-ChildItem -LiteralPath $dest -Recurse -File -Filter '*.rpm' -ErrorAction SilentlyContinue).Count
                & $record $name $status $sub $why2 $items.Count $count $tool
            }
            'flatpak' {
                if (-not (Get-Command flatpak -CommandType Application -ErrorAction SilentlyContinue)) { & $record $name 'skipped' $sub 'flatpak not found on PATH' $items.Count 0 ''; break }
                Write-Host "Mirroring $($items.Count) flatpak ref(s) into $dest..." -ForegroundColor Cyan
                & flatpak create-usb --allow-partial $dest @items | Out-Host
                if ($LASTEXITCODE -eq 0) { & $record $name 'ok' $sub '' $items.Count $items.Count 'flatpak' }
                else { & $record $name 'failed' $sub "flatpak create-usb exited $LASTEXITCODE" $items.Count 0 'flatpak' }
            }
            'pip' {
                $pip = $null
                foreach ($cand in @('pip3', 'pip')) {
                    if (Get-Command $cand -CommandType Application -ErrorAction SilentlyContinue) { $pip = $cand; break }
                }
                if (-not $pip) { & $record $name 'skipped' $sub 'pip3/pip not found on PATH' $items.Count 0 ''; break }
                $reqArgs = @(); foreach ($req in $items) { $reqArgs += @('-r', $req) }
                Write-Host "Mirroring wheels for $($items.Count) requirements file(s) into $dest..." -ForegroundColor Cyan
                & $pip download -d $dest @reqArgs | Out-Host
                $rc = $LASTEXITCODE
                $count = @(Get-ChildItem -LiteralPath $dest -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '\.(whl|tar\.gz|zip)$' }).Count
                if ($rc -eq 0) { & $record $name 'ok' $sub '' $items.Count $count $pip }
                else { & $record $name 'failed' $sub "$pip download exited $rc" $items.Count $count $pip }
            }
        }
    }
    foreach ($name in @('dnf', 'flatpak', 'pip')) {
        if (-not $result.Contains($name)) { & $record $name 'skipped' '' $why 0 0 '' }
    }
    Remove-Item -LiteralPath $plan -Recurse -Force -ErrorAction SilentlyContinue
    return $result
}

function Test-MiosMediaLayout {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string]$TargetPath
    )
    if (-not (Test-Path -LiteralPath $TargetPath)) {
        return $false
    }
    $repoDir = Join-Path $TargetPath "MiOS-Repo"
    if (-not (Test-Path -LiteralPath $repoDir)) {
        return $false
    }
    $dataDir = Join-Path $TargetPath "MiOS-Data"
    if (Test-Path -LiteralPath $dataDir) {
        if (-not (Test-Path -LiteralPath (Join-Path $dataDir "images"))) { return $false }
        if (-not (Test-Path -LiteralPath (Join-Path $dataDir "models"))) { return $false }
    }
    return $true
}

function Invoke-MiosStage {
    [CmdletBinding()]
    param(
        [Parameter(Position = 0)]
        [string]$DriveLetter = "D",

        [Parameter()]
        [int]$MinDiskGB = 0,

        [Parameter()]
        [int]$SimulatedDiskSizeGB = 0,

        [Parameter()]
        [double]$SimulatedFreeSpaceGB = 0,

        [Parameter()]
        [switch]$Extract,

        [Parameter()]
        [string]$ArchivePath = '',

        # Root of the MiOS overlay the stager copies from (models, configurator, Portal):
        # C:\MiOS on Windows, / elsewhere, a fixture tree in tests.
        [Parameter()]
        [string]$SourceRoot = ''
    )
    Write-Host "[MiOS-Install] Executing target: stage" -ForegroundColor Green
    if (-not $SourceRoot) { $SourceRoot = $env:MIOS_FIELD_SOURCE_ROOT }
    if (-not $SourceRoot) { $SourceRoot = if ($IsLinux -or $IsMacOS) { '/' } else { 'C:\MiOS' } }

    $cleanLetter = $DriveLetter.TrimEnd(':\')
    $isPath = ($DriveLetter.Contains('\') -or $DriveLetter.Contains('/') -or (Test-Path -LiteralPath $DriveLetter))
    $drivePath = if ($isPath) { $DriveLetter } else { "${cleanLetter}:\" }

    if (-not (Test-Path -LiteralPath $drivePath)) {
        if (Get-Command 'Write-MiosLine' -ErrorAction SilentlyContinue) {
            Write-MiosLine 'err' "Drive or directory $drivePath not found!"
        } else {
            Write-Host "  [FAIL] Drive or directory $drivePath not found!" -ForegroundColor Red
        }
        $global:LASTEXITCODE = 1
        return $false
    }

    # Resolve min_disk_gb threshold from parameter, environment, SSOT, or fallback to 512
    if ($MinDiskGB -le 0) {
        if ($env:MIOS_FIELD_DATA_PARTITION_MIN_DISK_GB) {
            $parsedEnv = 0
            if ([int]::TryParse($env:MIOS_FIELD_DATA_PARTITION_MIN_DISK_GB, [ref]$parsedEnv) -and $parsedEnv -gt 0) {
                $MinDiskGB = $parsedEnv
            }
        }
    }

    if ($MinDiskGB -le 0) {
        $candidatePaths = @(
            "C:\MiOS\usr\share\mios\mios.toml",
            "C:\MiOS\mios.toml",
            (Join-Path $PSScriptRoot "..\mios.toml"),
            (Join-Path $PSScriptRoot "..\usr\share\mios\mios.toml"),
            (Join-Path $PSScriptRoot "..\..\usr\share\mios\mios.toml"),
            "M:\usr\share\mios\mios.toml",
            "M:\etc\mios\mios.toml"
        )
        foreach ($ssotPath in $candidatePaths) {
            if ($ssotPath -and (Test-Path -LiteralPath $ssotPath)) {
                try {
                    $content = [System.IO.File]::ReadAllText($ssotPath)
                    $rxSec = '(?ms)^\s*\[field\.data_partition\][ \t]*\r?\n(?<body>.*?)(?=^\s*\[|\z)'
                    $mSec = [regex]::Match($content, $rxSec)
                    if ($mSec.Success) {
                        $mKey = [regex]::Match($mSec.Groups['body'].Value, '(?m)^\s*min_disk_gb\s*=\s*(\d+)')
                        if ($mKey.Success) {
                            $MinDiskGB = [int]$mKey.Groups[1].Value
                            break
                        }
                    }
                    $mAny = [regex]::Match($content, '(?m)^\s*min_disk_gb\s*=\s*(\d+)')
                    if ($mAny.Success) {
                        $MinDiskGB = [int]$mAny.Groups[1].Value
                        break
                    }
                } catch {}
            }
        }
    }

    if ($MinDiskGB -le 0) {
        $MinDiskGB = 512
    }

    # Free space is checked after the physical disk gate is known.
    $freeSpaceGB = 0.0
    if ($SimulatedFreeSpaceGB -gt 0) {
        $freeSpaceGB = $SimulatedFreeSpaceGB
    } else {
        try {
            $root = [System.IO.Path]::GetPathRoot((Resolve-Path $drivePath).Path)
            $driveInfo = [System.IO.DriveInfo]::new($root)
            $freeSpaceGB = [math]::Round($driveInfo.AvailableFreeSpace / 1GB, 2)
        } catch {}
    }

    # Total disk size check
    $diskSizeGB = 0
    if ($SimulatedDiskSizeGB -gt 0) {
        $diskSizeGB = $SimulatedDiskSizeGB
    }

    if ($diskSizeGB -le 0) {
        try {
            if (-not $isPath -or $cleanLetter.Length -eq 1) {
                $letterToProbe = if ($cleanLetter.Length -eq 1) { $cleanLetter } else { $cleanLetter.Substring(0, 1) }
                $part = Get-Partition -DriveLetter $letterToProbe -ErrorAction SilentlyContinue
                if ($part) {
                    $disk = Get-Disk -Number $part.DiskNumber -ErrorAction SilentlyContinue
                    if ($disk -and $disk.Size) { $diskSizeGB = [math]::Round($disk.Size / 1GB) }
                }
            } else {
                $item = Get-Item -LiteralPath $drivePath -ErrorAction SilentlyContinue
                if ($item) {
                    $root = [System.IO.Path]::GetPathRoot($item.FullName)
                    $rootLetter = $root.TrimEnd(':\')
                    if ($rootLetter.Length -eq 1) {
                        $part = Get-Partition -DriveLetter $rootLetter -ErrorAction SilentlyContinue
                        if ($part) {
                            $disk = Get-Disk -Number $part.DiskNumber -ErrorAction SilentlyContinue
                            if ($disk -and $disk.Size) { $diskSizeGB = [math]::Round($disk.Size / 1GB) }
                        }
                    }
                }
            }
        } catch {}
    }

    Write-Host "Target disk: $drivePath (Total: $diskSizeGB GB, Free: $freeSpaceGB GB, min_disk_gb: $MinDiskGB GB)"
    if ($diskSizeGB -le 0) {
        Write-Host "  [FAIL] Cannot determine physical disk size for $drivePath." -ForegroundColor Red
        $global:LASTEXITCODE = 1; return $false
    }
    $minRequiredFreeGB = if ($diskSizeGB -ge $MinDiskGB) { 10 } else { 1 }
    if ($freeSpaceGB -lt $minRequiredFreeGB) {
        Write-Host "  [FAIL] Insufficient or unknown free disk space on $drivePath ($freeSpaceGB GB available, $minRequiredFreeGB GB required)." -ForegroundColor Red
        $global:LASTEXITCODE = 1; return $false
    }

    # A large disk is an offline image carrier only when a real image is available.
    # Resolve relative to this checkout, never to the caller's working directory.
    $sourceArchive = ''
    $podmanRef = ''
    # The SSOT this checkout carries, then the host's; the staged MiOS-Repo copy goes first
    # once it exists (it is what tools/install.sh reads on the stick).
    $checkoutRoot = Split-Path -Parent $PSScriptRoot
    $ssotFiles = @(
        (Join-Path $checkoutRoot 'usr/share/mios/mios.toml'),
        (Join-Path $checkoutRoot 'mios.toml'),
        '/usr/share/mios/mios.toml',
        'C:\MiOS\usr\share\mios\mios.toml'
    )
    if ($diskSizeGB -ge $MinDiskGB) {
        $archiveCandidates = @()
        if ($ArchivePath) { $archiveCandidates += $ArchivePath }
        if ($env:MIOS_OCI_ARCHIVE) { $archiveCandidates += $env:MIOS_OCI_ARCHIVE }
        $repoRoot = Split-Path -Parent $PSScriptRoot
        $archiveCandidates += (Join-Path $repoRoot 'build/oci-archive/mios-latest.tar')
        $archiveCandidates += (Join-Path $repoRoot 'build/mios-latest.tar')
        foreach ($candidate in $archiveCandidates) {
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                if (-not (Test-MiosOCIArchive -ArchiveFilePath $candidate)) {
                    Write-Host "  [FAIL] Invalid OCI archive: $candidate" -ForegroundColor Red
                    $global:LASTEXITCODE = 1; return $false
                }
                $sourceArchive = (Resolve-Path -LiteralPath $candidate).Path
                break
            }
        }
        # No prebuilt archive: save the image this host already has ([image].local_tag, then
        # [image].ref) with podman. Nothing is built or pulled here.
        if (-not $sourceArchive -and (Get-Command podman -ErrorAction SilentlyContinue)) {
            foreach ($imageKey in @('local_tag', 'ref')) {
                $imageRef = Get-MiosFieldTomlValue -Section 'image' -Key $imageKey -Paths $ssotFiles
                if (-not $imageRef) { continue }
                & podman image exists $imageRef 2>$null | Out-Null
                if ($LASTEXITCODE -eq 0) { $podmanRef = $imageRef; break }
            }
        }
        if (-not $sourceArchive -and -not $podmanRef) {
            Write-Host '  [FAIL] Large media requires a real MiOS OCI archive. Supply -ArchivePath or MIOS_OCI_ARCHIVE, or have [image].local_tag or [image].ref present in podman.' -ForegroundColor Red
            $global:LASTEXITCODE = 1; return $false
        }
    }

    # Always create MiOS-Repo (the lightweight config brain < 16GB)
    $repoDir = Join-Path $drivePath "MiOS-Repo"
    $reposDir = Join-Path $repoDir "repos"
    $null = New-Item -ItemType Directory -Force -Path $reposDir

    # Copy shadow config into MiOS-Repo
    $shadowToml = Join-Path $repoDir 'mios.toml'
    if (-not (Test-Path -LiteralPath $shadowToml)) {
        $tomlCandidates = @(
            (Join-Path $HOME '.config/mios/mios.toml'),
            (Join-Path $PSScriptRoot '../mios.toml'),
            "C:\MiOS\usr\share\mios\mios.toml"
        )
        foreach ($cand in $tomlCandidates) {
            if (Test-Path -LiteralPath $cand -PathType Leaf) {
                Copy-Item -LiteralPath $cand -Destination $shadowToml -ErrorAction Stop
                break
            }
        }
    }
    if (-not (Test-Path -LiteralPath $shadowToml)) { $global:LASTEXITCODE = 1; return $false }

    # Clone/copy repos into MiOS-Repo
    $miosGit = Join-Path $reposDir "MiOS"
    $bootstrapGit = Join-Path $reposDir "mios-bootstrap"
    if (-not (Test-Path -LiteralPath $miosGit)) {
        if (Test-Path "C:\MiOS\.git") {
            try { git clone --depth 1 "file:///C:/MiOS" $miosGit 2>$null } catch {}
        }
        if (-not (Test-Path -LiteralPath $miosGit) -and $env:MIOS_OFFLINE -ne "1") {
            try { git clone --depth 1 https://github.com/mios-dev/mios.git $miosGit 2>$null } catch {}
        }
    }
    if (-not (Test-Path -LiteralPath $bootstrapGit)) {
        if (Test-Path "C:\mios-bootstrap\.git") {
            try { git clone --depth 1 "file:///C:/mios-bootstrap" $bootstrapGit 2>$null } catch {}
        }
        if (-not (Test-Path -LiteralPath $bootstrapGit) -and $env:MIOS_OFFLINE -ne "1") {
            try { git clone --depth 1 https://github.com/mios-dev/mios-bootstrap.git $bootstrapGit 2>$null } catch {}
        }
    }

    # ADR-0008 D4: MiOS-Repo also carries the configurator (mios.html), the Portal assets
    # and a copy of the launcher (field\). The configurator directory is read from the staged
    # SSOT ([paths].share_dir / share_configurator_dir); the Portal has no key of its own and
    # sits at <share_dir>/portal. Overlay sources, first hit wins: the source root, the MiOS
    # clone just staged under repos\, then C:\MiOS.
    $shareDir = '/usr/share/mios'
    $configuratorDir = ''
    $tomlText = Get-Content -LiteralPath $shadowToml -Raw -ErrorAction SilentlyContinue
    $pathsBlock = [regex]::Match([string]$tomlText, '(?ms)^\[paths\][^\S\n]*\n(.*?)(?=^\[|\z)')
    if ($pathsBlock.Success) {
        $mShare = [regex]::Match($pathsBlock.Groups[1].Value, '(?m)^\s*share_dir\s*=\s*"([^"]+)"')
        if ($mShare.Success) { $shareDir = $mShare.Groups[1].Value.TrimEnd('/') }
        $mConf = [regex]::Match($pathsBlock.Groups[1].Value, '(?m)^\s*share_configurator_dir\s*=\s*"([^"]+)"')
        if ($mConf.Success) { $configuratorDir = $mConf.Groups[1].Value.Replace('${MIOS_SHARE_DIR}', $shareDir).TrimEnd('/') }
    }
    if (-not $configuratorDir) { $configuratorDir = "$shareDir/configurator" }
    $htmlSrc = $null
    $portalSrc = $null
    foreach ($overlayRoot in @($SourceRoot, $miosGit, 'C:\MiOS')) {
        $htmlCand = [IO.Path]::Combine($overlayRoot, $configuratorDir.TrimStart('/'), 'mios.html')
        $portalCand = [IO.Path]::Combine($overlayRoot, $shareDir.TrimStart('/'), 'portal')
        if (-not $htmlSrc -and (Test-Path -LiteralPath $htmlCand -PathType Leaf)) { $htmlSrc = $htmlCand }
        if (-not $portalSrc -and (Test-Path -LiteralPath $portalCand -PathType Container)) { $portalSrc = $portalCand }
    }
    if ($htmlSrc) {
        Copy-Item -LiteralPath $htmlSrc -Destination (Join-Path $repoDir 'mios.html') -Force -ErrorAction Stop
    } else {
        Write-Host "  [WARN] No configurator (mios.html) found under $configuratorDir; MiOS-Repo carries none." -ForegroundColor Yellow
    }
    if ($portalSrc) {
        $portalDst = Join-Path $repoDir 'portal'
        $null = New-Item -ItemType Directory -Force -Path $portalDst
        Copy-Item -Path (Join-Path $portalSrc '*') -Destination $portalDst -Recurse -Force -ErrorAction Stop
    } else {
        Write-Host "  [WARN] No Portal assets found under $shareDir/portal; MiOS-Repo carries none." -ForegroundColor Yellow
    }
    $launcherSrc = $null
    foreach ($cand in @((Join-Path (Split-Path -Parent $PSScriptRoot) 'field'), (Join-Path $bootstrapGit 'field'))) {
        if (Test-Path -LiteralPath (Join-Path $cand 'MiOS-Field.ps1') -PathType Leaf) { $launcherSrc = $cand; break }
    }
    if ($launcherSrc) {
        $launcherDst = Join-Path $repoDir 'field'
        $null = New-Item -ItemType Directory -Force -Path $launcherDst
        Copy-Item -Path (Join-Path $launcherSrc '*') -Destination $launcherDst -Recurse -Force -ErrorAction Stop
    } else {
        Write-Host '  [WARN] No launcher (field\) found beside this script or under repos\mios-bootstrap; MiOS-Repo carries none.' -ForegroundColor Yellow
    }

    # task_239: Stage separate MiOS-Data bulk store ONLY on disks meeting min_disk_gb gate
    if ($diskSizeGB -ge $MinDiskGB) {
        Write-Host "Disk >= ${MinDiskGB}GB gate met ($diskSizeGB GB). Staging separate MiOS-Data bulk store..." -ForegroundColor Cyan
        $dataDir = Join-Path $drivePath "MiOS-Data"
        $imagesDir = Join-Path $dataDir "images"
        $modelsDir = Join-Path $dataDir "models"

        $null = New-Item -ItemType Directory -Force -Path $imagesDir
        $null = New-Item -ItemType Directory -Force -Path $modelsDir

        # Stage the OCI archive at [field.data_partition].image_archive, where tools/install.sh
        # looks first.
        $archiveRel = Get-MiosFieldImageArchive -Paths (@($shadowToml) + $ssotFiles)
        if (-not $archiveRel) {
            Write-Host '  [FAIL] [field.data_partition].image_archive is not set (or leaves MiOS-Data) in any mios.toml' -ForegroundColor Red
            $global:LASTEXITCODE = 1; return $false
        }
        $stagedArchive = Join-Path $dataDir $archiveRel
        $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $stagedArchive)
        Write-Host "Staging OCI archive to $stagedArchive..." -ForegroundColor Cyan

        if ($sourceArchive) {
            if ([System.IO.Path]::GetFullPath($sourceArchive) -ine [System.IO.Path]::GetFullPath($stagedArchive)) {
                Copy-Item -LiteralPath $sourceArchive -Destination $stagedArchive -Force -ErrorAction Stop
            }
        } else {
            Write-Host "Saving local image $podmanRef with podman..." -ForegroundColor Cyan
            $partial = "$stagedArchive.partial"
            Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
            & podman save --format oci-archive -o $partial $podmanRef
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $partial -PathType Leaf)) {
                Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
                Write-Host "  [FAIL] podman save of $podmanRef failed" -ForegroundColor Red
                $global:LASTEXITCODE = 1; return $false
            }
            Move-Item -LiteralPath $partial -Destination $stagedArchive -Force -ErrorAction Stop
        }
        if (-not (Test-MiosOCIArchive -ArchiveFilePath $stagedArchive)) { $global:LASTEXITCODE = 1; return $false }

        # Calculate sha256 of OCI archive
        $archiveSha256 = ""
        if (Test-Path -LiteralPath $stagedArchive) {
            $archiveSha256 = (Get-FileHash -LiteralPath $stagedArchive -Algorithm SHA256).Hash.ToLower()
        }

        # Extract OCI Image Layout if requested
        $extractedSuccessfully = $false
        if ($Extract) {
            $extractDir = Join-Path $imagesDir "extracted"
            Write-Host "Extracting OCI Image Layout to $extractDir..." -ForegroundColor Cyan
            $extractedSuccessfully = Expand-MiosOCIImage -ArchiveFilePath $stagedArchive -DestinationPath $extractDir
            if (-not $extractedSuccessfully) { $global:LASTEXITCODE = 1; return $false }
        }

        # Copy build artifacts if available
        if (Test-Path "M:\MiOS-images\") {
            Copy-Item "M:\MiOS-images\*" -Destination $imagesDir -Recurse -Force
        }
        $buildDiskArtifacts = Get-ChildItem -Path "build\*.vhdx", "build\*.raw", "build\*.qcow2", "build\*.iso" -ErrorAction SilentlyContinue
        if ($buildDiskArtifacts) {
            foreach ($art in $buildDiskArtifacts) {
                Copy-Item $art.FullName -Destination $imagesDir -Force
            }
        }

        # Stage model artifacts into MiOS-Data/models/
        Write-Host "Staging model artifacts to $modelsDir..." -ForegroundColor Cyan
        # The heavy lane serves var/lib/mios/vllm/model (wave 8 provision target); hosts
        # provisioned before that still carry usr/share/mios/vllm/model. Only the first of the
        # two that exists is staged, and it goes first: a file name staged once in this run is
        # never overwritten by a later source.
        $vllmSrc = $null
        foreach ($vc in @([IO.Path]::Combine($SourceRoot, 'var/lib/mios/vllm/model'), [IO.Path]::Combine($SourceRoot, 'usr/share/mios/vllm/model'), "usr\share\mios\vllm\model")) {
            if (Test-Path -LiteralPath $vc -PathType Container) { $vllmSrc = $vc; break }
        }
        $modelSources = @()
        if ($vllmSrc) { $modelSources += $vllmSrc }
        $modelSources += @(
            "C:\MiOS\models",
            "M:\models",
            "M:\MiOS-models",
            "build\models",
            [IO.Path]::Combine($SourceRoot, 'usr/share/mios/models'),
            "usr\share\mios\models"
        )
        $stagedModelCount = 0
        $stagedNames = @{}
        foreach ($ms in $modelSources) {
            if (Test-Path -LiteralPath $ms) {
                $mFiles = Get-ChildItem -Path $ms -File -Include "*.gguf", "*.bin", "*.safetensors", "*.pt", "*.json" -Recurse -ErrorAction SilentlyContinue
                if ($mFiles) {
                    foreach ($mf in $mFiles) {
                        if ($stagedNames.ContainsKey($mf.Name)) { continue }
                        Copy-Item $mf.FullName -Destination $modelsDir -Force
                        $stagedNames[$mf.Name] = $true
                        $stagedModelCount++
                    }
                }
            }
        }

        # Stamped models inventory / manifest
        $modelsManifest = Join-Path $modelsDir "models.json"
        $modelsList = @(Get-ChildItem -LiteralPath $modelsDir -File | Where-Object { $_.Name -ne 'models.json' } | ForEach-Object {
            @{ name = $_.Name; size_bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower() }
        })
        $modelsObj = @{
            staged_count = $stagedModelCount
            catalog = $modelsList
            updated = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
        }
        $modelsObj | ConvertTo-Json -Depth 4 | Out-File -FilePath $modelsManifest -Encoding utf8

        # Offline dnf/flatpak/pip mirrors ([field.mirrors]); `update` re-runs this stage, so it
        # refreshes them and re-stamps the manifest below.
        $mirrors = Invoke-MiosDataMirrors -DataDir $dataDir -SourceRoot $SourceRoot -RepoRoot $checkoutRoot -Paths (@($shadowToml) + $ssotFiles)

        # Stamp MiOS-Data manifest.json
        $manifestPath = Join-Path $dataDir "manifest.json"
        $manifestObj = [ordered]@{
            version = "1.0"
            updated = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
            disk_size_gb = $diskSizeGB
            min_disk_gb = $MinDiskGB
            gate_passed = $true
            oci_archive = [ordered]@{
                path = "MiOS-Data/$archiveRel"
                sha256 = $archiveSha256
                extracted = [bool]$extractedSuccessfully
            }
            components = [ordered]@{
                images = "MiOS-Data/images"
                models = "MiOS-Data/models"
            }
            mirrors = $mirrors
        }
        $manifestObj | ConvertTo-Json -Depth 5 | Out-File -FilePath $manifestPath -Encoding utf8
        Write-Host "MiOS-Data bulk store staged successfully ($manifestPath)." -ForegroundColor Green
    } else {
        Write-Host "[MiOS-Install] Disk size ($diskSizeGB GB) < min_disk_gb ($MinDiskGB GB) gate from [field.data_partition]." -ForegroundColor Yellow
        Write-Host "[MiOS-Install] Skipping separate MiOS-Data bulk store staging (degrade-open offline mode: small USB stick carries MiOS-Repo config brain only)." -ForegroundColor Yellow
    }

    $global:LASTEXITCODE = 0
    return $true
}

function Invoke-MiosVerify {
    [CmdletBinding()]
    param(
        [Parameter(Position = 0)]
        [string]$DriveLetter = "D",

        [Parameter()]
        [int]$MinDiskGB = 512,

        [int]$SimulatedDiskSizeGB = 0
    )
    $cleanLetter = $DriveLetter.TrimEnd(':\')
    $isPath = ($DriveLetter.Contains('\') -or $DriveLetter.Contains('/') -or (Test-Path -LiteralPath $DriveLetter))
    $drivePath = if ($isPath) { $DriveLetter } else { "${cleanLetter}:\" }

    if (-not (Test-Path -LiteralPath $drivePath)) {
        $global:LASTEXITCODE = 1
        return $false
    }

    $diskSizeGB = $SimulatedDiskSizeGB
    if ($diskSizeGB -le 0) {
        try {
            $root = [IO.Path]::GetPathRoot((Resolve-Path -LiteralPath $drivePath).Path)
            $letter = $root.TrimEnd(':\')
            if ($letter.Length -eq 1) {
                $part = Get-Partition -DriveLetter $letter -ErrorAction SilentlyContinue
                if ($part) {
                    $disk = Get-Disk -Number $part.DiskNumber -ErrorAction SilentlyContinue
                    if ($disk) { $diskSizeGB = [math]::Round($disk.Size / 1GB) }
                }
            }
        } catch {}
    }
    if ($diskSizeGB -le 0) { $global:LASTEXITCODE = 1; return $false }

    $repoDir = Join-Path $drivePath "MiOS-Repo"
    if (-not (Test-Path -LiteralPath $repoDir) -or -not (Test-Path -LiteralPath (Join-Path $repoDir "mios.toml"))) {
        $global:LASTEXITCODE = 1
        return $false
    }

    $dataDir = Join-Path $drivePath "MiOS-Data"
    if ($diskSizeGB -ge $MinDiskGB -and -not (Test-Path -LiteralPath $dataDir)) {
        $global:LASTEXITCODE = 1; return $false
    }
    if ($diskSizeGB -lt $MinDiskGB -and (Test-Path -LiteralPath $dataDir)) {
        $global:LASTEXITCODE = 1; return $false
    }
    if (Test-Path -LiteralPath $dataDir) {
        $imagesDir = Join-Path $dataDir "images"
        $modelsDir = Join-Path $dataDir "models"
        $manifestPath = Join-Path $dataDir "manifest.json"
        if (-not (Test-Path -LiteralPath $imagesDir) -or
            -not (Test-Path -LiteralPath $modelsDir) -or
            -not (Test-Path -LiteralPath $manifestPath)) {
            $global:LASTEXITCODE = 1
            return $false
        }
        try {
            $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
            if ($manifest.gate_passed -ne $true) {
                $global:LASTEXITCODE = 1
                return $false
            }
            $archiveRel = Get-MiosFieldImageArchive -Paths @(
                (Join-Path $repoDir 'mios.toml'),
                (Join-Path (Split-Path -Parent $PSScriptRoot) 'usr/share/mios/mios.toml'),
                '/usr/share/mios/mios.toml',
                'C:\MiOS\usr\share\mios\mios.toml')
            if (-not $archiveRel) { $global:LASTEXITCODE = 1; return $false }
            $archive = Join-Path $dataDir $archiveRel
            if (-not (Test-MiosOCIArchive -ArchiveFilePath $archive) -or
                (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ine $manifest.oci_archive.sha256) {
                $global:LASTEXITCODE = 1
                return $false
            }
        } catch {
            $global:LASTEXITCODE = 1
            return $false
        }
    }

    $global:LASTEXITCODE = 0
    return $true
}

# ============================================================================
#  Backward Compatibility Aliases (task_3411)
# ============================================================================
function Invoke-MiOSFieldStage { Invoke-MiosStage @args }
function Invoke-MiOSFieldVerify { Invoke-MiosVerify @args }
