# AI-hint: MiOS PowerShell profile body -- the tracked SSOT (powershell/profile.ps1).
# MiOS PowerShell profile body -- the tracked SSOT (powershell/profile.ps1).
# Deployed verbatim (byte-identical) by Get-MiOS.ps1 to <install root>\powershell\profile.ps1.
# Install-time values live in the generated sibling profile-install.ps1, never in this file.

if ($Global:MiosProfileLoaded) { return }
$Global:MiosProfileLoaded = $true

$_miosInstall = if ($Global:MiosInstall) { $Global:MiosInstall } else { @{} }
$_miosInstallEnv = Join-Path $PSScriptRoot 'profile-install.ps1'
if (Test-Path -LiteralPath $_miosInstallEnv) { . $_miosInstallEnv; $_miosInstall = $Global:MiosInstall }
$_sysDriveRoot = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
function _MiosInstallValue([string]$Name, $Default) { if ($_miosInstall -and $_miosInstall[$Name]) { $_miosInstall[$Name] } else { $Default } }
$_miosInstallRoot = _MiosInstallValue 'InstallRoot' (Join-Path $_sysDriveRoot 'MiOS')
$_miosNativeBin = _MiosInstallValue 'NativeBin' (Join-Path $_miosInstallRoot 'bin')
$_miosOperatorRepoRoot = _MiosInstallValue 'OperatorRepoRoot' (Join-Path $_miosInstallRoot 'repo')
$_miosOmpBlob = _MiosInstallValue 'OmpBlob' ''
$_miosBootstrapRaw = _MiosInstallValue 'BootstrapRaw' 'https://raw.githubusercontent.com/mios-dev/mios-bootstrap/main'
$_miosDevDistro = _MiosInstallValue 'DevDistro' 'MiOS-DEV'
$_miosBuildRef = _MiosInstallValue 'BuildRef' 'main'
$_miosCols = [int](_MiosInstallValue 'Cols' 80)
$_miosRows = [int](_MiosInstallValue 'Rows' 20)
$_miosScroll = [int](_MiosInstallValue 'Scroll' 9000)

try { & chcp.com 65001 *> $null } catch {}
try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch {}
try { [Console]::InputEncoding  = [System.Text.UTF8Encoding]::new($false) } catch {}
try { $OutputEncoding = [System.Text.UTF8Encoding]::new($false) } catch {}

if ($env:MIOS_APP_CONTEXT) {
    try {
        $_curW = [Console]::WindowWidth
        if ($_curW -gt $_miosCols) {
            [Console]::SetWindowSize($_miosCols, $_miosRows)
            [Console]::SetBufferSize($_miosCols, $_miosScroll)
        } else {
            [Console]::SetBufferSize($_miosCols, $_miosScroll)
            [Console]::SetWindowSize($_miosCols, $_miosRows)
        }
    } catch {}
}
if ($env:MIOS_APP_CONTEXT) {
    try {
        Add-Type -Namespace MiosWin -Name N -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern System.IntPtr GetConsoleWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool MoveWindow(System.IntPtr hWnd, int x, int y, int w, int h, bool repaint);
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr hWnd, out System.Drawing.Rectangle rect);
'@ -ReferencedAssemblies System.Drawing -ErrorAction SilentlyContinue
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction SilentlyContinue
        $_hwnd = [MiosWin.N]::GetConsoleWindow()
        $_r = New-Object System.Drawing.Rectangle
        [MiosWin.N]::GetWindowRect($_hwnd, [ref]$_r) | Out-Null
        $_w = $_r.Width  - $_r.X
        $_h = $_r.Height - $_r.Y
        $_cur = [System.Windows.Forms.Cursor]::Position
        $_s   = [System.Windows.Forms.Screen]::FromPoint($_cur).WorkingArea
        $_x = $_s.X + [int](([math]::Max(0, $_s.Width  - $_w)) / 2)
        $_y = $_s.Y + [int](([math]::Max(0, $_s.Height - $_h)) / 2)
        [MiosWin.N]::MoveWindow($_hwnd, $_x, $_y, $_w, $_h, $true) | Out-Null
    } catch {}
}

if (-not $_miosExplicitCommand) {

    foreach ($mod in @('Terminal-Icons','posh-git','CompletionPredictor','Microsoft.WinGet.CommandNotFound')) {
        if (Get-Module -ListAvailable -Name $mod -ErrorAction SilentlyContinue) {
            try { Import-Module $mod -ErrorAction SilentlyContinue } catch {}
        }
    }

    try {
        $latestPSRL = Get-Module -ListAvailable -Name PSReadLine |
                       Sort-Object Version -Descending | Select-Object -First 1
        if ($latestPSRL -and $latestPSRL.Version -ge [version]'2.3.5') {
            Import-Module PSReadLine -RequiredVersion $latestPSRL.Version -Force -ErrorAction SilentlyContinue
        }
    } catch {}

    $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    $miosArtifactRoot = $_miosInstallRoot
    if (-not (Test-Path -LiteralPath $miosArtifactRoot)) {
        try { New-Item -ItemType Directory -Path $miosArtifactRoot -Force | Out-Null } catch {}
    }
    function _MiosSelfHeal {
        param([string]$RelDir, [string]$FileName, [string]$Blob)
        $dir = Join-Path $miosArtifactRoot $RelDir
        if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
        $path = Join-Path $dir $FileName
        if (-not (Test-Path -LiteralPath $path)) {
            try { [System.IO.File]::WriteAllBytes($path, [Convert]::FromBase64String($Blob)) } catch { return $null }
        }
        return $path
    }

    # oh-my-posh config -- probe canonical paths, self-heal if missing.
    $miosOmp = $null
    $ompCands = @()
    if ($env:MIOS_OMP_JSON) { $ompCands += $env:MIOS_OMP_JSON }
    $ompCands += @(
        (Join-Path $_sysDrive 'MiOS\themes\mios.omp.json'),
        (Join-Path $_sysDrive 'usr\share\mios\oh-my-posh\mios.omp.json'),
        'M:\MiOS\themes\mios.omp.json',
        'M:\usr\share\mios\oh-my-posh\mios.omp.json'
    )
    foreach ($c in $ompCands) {
        if ($c -and (Test-Path -LiteralPath $c)) { $miosOmp = $c; break }
    }
    if (-not $miosOmp -and $_miosOmpBlob) {
        $miosOmp = _MiosSelfHeal 'themes' 'mios.omp.json' $_miosOmpBlob
    }

    # Both variants use the same native dashboard; no embedded roster or TOML scrape.
    function Show-MiosDashboard {
        param([string]$ConfigPath, [string]$LogoPath)
        $_native = if ($env:MIOS_NATIVE_BIN) { $env:MIOS_NATIVE_BIN } else { $_miosNativeBin }
        $_shell = Join-Path $_native 'mios-native-shell.ps1'
        if (-not (Test-Path -LiteralPath $_shell)) {
            Write-Host "  [!] MiOS native shell missing at $_shell -- finish the MiOS install, then open a new terminal." -ForegroundColor Yellow
            return
        }
        . $_shell -BinDirectory $_native
        Invoke-MiosNativeDashboard
    }

    if (Get-Command oh-my-posh -ErrorAction SilentlyContinue) {
        $_ompShell = if ($PSVersionTable.PSEdition -eq 'Desktop') { 'powershell' } else { 'pwsh' }
        $ompInit = if ($miosOmp -and (Test-Path -LiteralPath $miosOmp)) {
            (oh-my-posh init $_ompShell --config $miosOmp --print) -join "`n"
        } else {
            (oh-my-posh init $_ompShell --print) -join "`n"
        }
        if ($ompInit) {
            $ompInit = [regex]::Replace($ompInit, 'Get-PSReadLineKeyHandler\s+(?!-)([A-Za-z][\w+]*)', 'Get-PSReadLineKeyHandler -Chord ''$1''')
            try { Invoke-Expression $ompInit } catch {}
        }
    }
}

$Script:MiosBootstrapRaw = $_miosBootstrapRaw
function Resolve-MiosDevDistro {
    $name = $_miosDevDistro
    $registered = @((& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ })
    if ($LASTEXITCODE -ne 0) { throw 'Could not enumerate the configured MiOS builder.' }
    foreach ($candidate in @(('podman-' + $name), $name)) { if ($registered -contains $candidate) { return $candidate } }
    throw 'The configured MiOS builder is unavailable; the saved TOML was retained for retry.'
}

function mios-build {
    [CmdletBinding()]
    param([Parameter(ValueFromRemainingArguments)]$Args)
    $skipConfig = $Args -contains '-SkipConfig'
    $skipPull   = $Args -contains '-SkipPull'
    $syncedUserToml = $false
    $forwardArgs = @($Args | Where-Object { $_ -notin @('-SkipConfig','-SkipPull') })

    # -- Step 1 + 2: configurator pass ------------------------------
    if (-not $skipConfig) {
        $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
        $cfgHtml = $null
        foreach ($c in @(
            (Join-Path $_miosOperatorRepoRoot 'usr\share\mios\configurator\mios.html'),
            (Join-Path $_miosInstallRoot 'usr\share\mios\configurator\mios.html'),
            (Join-Path $_miosOperatorRepoRoot 'usr\share\mios\configurator\mios.html'),
        (Join-Path $_miosInstallRoot 'usr\share\mios\configurator\mios.html'),
        (Join-Path $_sysDrive 'usr\share\mios\configurator\mios.html'),
            (Join-Path $_sysDrive 'MiOS\usr\share\mios\configurator\mios.html'),
            'M:\usr\share\mios\configurator\mios.html',
            'M:\MiOS\usr\share\mios\configurator\mios.html'
        )) { if (Test-Path -LiteralPath $c) { $cfgHtml = $c; break } }
        if ($cfgHtml) {
            $cfgMtimeBefore = (Get-Item -LiteralPath $cfgHtml).LastWriteTimeUtc
            Write-Host ''
            Write-Host '  [1/4] Opening MiOS configurator in your browser...' -ForegroundColor Cyan
            Write-Host ('         '+$cfgHtml) -ForegroundColor DarkGray
            Write-Host '         Edit values, click Save -> the browser writes mios.toml' -ForegroundColor DarkGray
            Write-Host '         to your Downloads folder (file:// URLs cannot write back).' -ForegroundColor DarkGray
            try { Start-Process $cfgHtml | Out-Null } catch {}
            Write-Host ''
            Write-Host '  Press Enter when you''ve saved the configurator (or to skip the edit pass)...' -ForegroundColor Yellow -NoNewline
            $null = Read-Host
        } else {
            Write-Host '  [!] Configurator HTML not found -- skipping edit pass.' -ForegroundColor Yellow
            Write-Host '      Run mios pull first to seed the overlay.' -ForegroundColor DarkGray
        }

        Write-Host ''
        Write-Host '  [2/4] Scanning Downloads for edited config files...' -ForegroundColor Cyan
        $dlDir = Join-Path $env:USERPROFILE 'Downloads'
        if (Test-Path -LiteralPath $dlDir) {
            $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
            # Operator edits are a host overlay. Keep the fetched vendor
            # mios.toml in usr\share\mios intact for layered resolution.
            $tomlSrc = Get-ChildItem -LiteralPath $dlDir -Filter 'mios*.toml' -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -notmatch '\.imported-' } |
                Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
            if ($tomlSrc) {
                # mios-boot-win-03: the saved configurator file carries the D0 credential, so it is the USER tier:
                # ~\.config\mios\mios.toml here, and ~/.config/mios/mios.toml (0600, written from stdin, never a
                # command line) for the builder distro's mios user. It is never copied into C:\etc\mios or M:\etc\mios.
                $tomlDst = Import-MiosUserToml -SourcePath $tomlSrc.FullName
                $_devDistro = Resolve-MiosDevDistro
                Sync-MiosUserTomlToBuilder -Path $tomlDst -Distro $_devDistro -User (Get-MiosLinuxLogin $_devDistro)
                $syncedUserToml = $true
                Write-Host ('         [+] '+$tomlSrc.Name+' -> private user tiers (Windows + '+$_devDistro+')') -ForegroundColor Green
                $archive = Join-Path $dlDir ($tomlSrc.BaseName+'.imported-'+$stamp+'.toml')
                Move-Item -LiteralPath $tomlSrc.FullName -Destination $archive -Force
            } else {
                Write-Host '         [-] no mios*.toml in Downloads -- using existing overlay' -ForegroundColor DarkGray
            }
            # Also pick up an edited HTML configurator (rare; the
            # configurator emits TOML by default but operators may save
            # a hand-edited HTML).
            $htmlSrc = Get-ChildItem -LiteralPath $dlDir -Filter '*mios*.html' -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -notmatch '\.imported-' } |
                Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
            if ($htmlSrc) {
                $htmlDst = Join-Path $_miosOperatorRepoRoot 'usr\share\mios\configurator\mios.html'
                $htmlPar = Split-Path -Parent $htmlDst
                if (-not (Test-Path -LiteralPath $htmlPar)) {
                    New-Item -ItemType Directory -Path $htmlPar -Force | Out-Null
                }
                Copy-Item -LiteralPath $htmlSrc.FullName -Destination $htmlDst -Force
                Write-Host ('         [+] '+$htmlSrc.Name+' -> '+$htmlDst) -ForegroundColor Green
                $archive = Join-Path $dlDir ($htmlSrc.BaseName+'.imported-'+$stamp+'.html')
                Move-Item -LiteralPath $htmlSrc.FullName -Destination $archive -Force
            }
        } else {
            Write-Host '         [-] '$dlDir' does not exist -- skipping promote' -ForegroundColor DarkGray
        }
    }

    # Existing user tiers and -SkipConfig retries must reach the builder as well.
    $existingUserToml = Join-Path $env:USERPROFILE '.config\mios\mios.toml'
    if (-not $syncedUserToml -and (Test-Path -LiteralPath $existingUserToml -PathType Leaf)) {
        $_devDistro = Resolve-MiosDevDistro
        Sync-MiosUserTomlToBuilder -Path $existingUserToml -Distro $_devDistro -User (Get-MiosLinuxLogin $_devDistro)
    }
    # END PRIVATE USER CONFIGURATION HANDOFF

    if (-not $skipPull) {
        Write-Host ''
        Write-Host '  [3/4] Syncing root overlay (mios.git + mios-bootstrap)...' -ForegroundColor Cyan
        try { mios-pull } catch { Write-Host "  [!] mios-pull failed: $($_.Exception.Message)" -ForegroundColor Yellow }
    }

    # -- Step 4: ignite the build -----------------------------------
    Write-Host ''
    Write-Host '  [4/4] Running build pipeline (build-mios.ps1)...' -ForegroundColor Cyan
    $env:MIOS_DASHBOARD_MODE = 'log'
    $cb = [int][double]::Parse((Get-Date -UFormat %s))
    $src = Invoke-RestMethod -Uri "$Script:MiosBootstrapRaw/build-mios.ps1?cb=$cb" -Headers @{ 'Cache-Control' = 'no-cache' }
    & ([scriptblock]::Create($src)) @forwardArgs
}

function mios-update {
    [CmdletBinding()]
    param([Parameter(ValueFromRemainingArguments)]$Args)
    $cb = [int][double]::Parse((Get-Date -UFormat %s))
    $src = Invoke-RestMethod -Uri "$Script:MiosBootstrapRaw/Get-MiOS.ps1?cb=$cb" -Headers @{ 'Cache-Control' = 'no-cache' }
    & ([scriptblock]::Create($src)) @Args
}

function mios-pull {
    $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    $_targetRoot = $_miosOperatorRepoRoot
    if (-not (Test-Path (Join-Path $_targetRoot '.git'))) {
        Write-Host "  [!] $_targetRoot is not a git working tree -- run mios-build first." -ForegroundColor Yellow
        return
    }
    Update-MiosWindowsBuildCheckout -Path $_targetRoot -Ref $_miosBuildRef

}

function mios-config {
    $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    $cfg = $null
    foreach ($_cand in @(
        (Join-Path $_sysDrive 'usr\share\mios\configurator\mios.html'),
        (Join-Path $_sysDrive 'MiOS\usr\share\mios\configurator\mios.html'),
        'M:\usr\share\mios\configurator\mios.html',
        'M:\MiOS\usr\share\mios\configurator\mios.html'
    )) {
        if (Test-Path -LiteralPath $_cand) { $cfg = $_cand; break }
    }
    if ($cfg) {
        Start-Process $cfg
        Write-Host "  [+] Opened $cfg" -ForegroundColor DarkGray
    } else {
        Write-Host '  [!] configurator not found -- run mios-build to deploy it.' -ForegroundColor Yellow
    }
}

function mios-dev {
    [CmdletBinding()]
    param([Parameter(ValueFromRemainingArguments)]$Args)
    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        Write-Host '  [!] wsl.exe not on PATH -- WSL2 may not be installed.' -ForegroundColor Yellow
        return
    }
    # Probe for the actual on-disk WSL distro name. With the default
    # rename-skipped behavior (MIOS_RENAME_DISTRO unset), the distro is
    # 'podman-MiOS-DEV' (preserved from podman machine init so Podman
    # Desktop can see it). With opt-in rename, it's 'MiOS-DEV'. Either
    # works -- we resolve at call time so the helper survives both modes.
    $_devDistro = $null
    try {
        $_wsl = (& wsl.exe -l -q 2>$null) -split "`r?`n" |
            ForEach-Object { ($_ -replace [char]0,'').Trim() } |
            Where-Object { $_ }
        foreach ($_cand in @('podman-MiOS-DEV','MiOS-DEV','podman-MiOS-BUILDER','MiOS-BUILDER')) {
            if ($_wsl -contains $_cand) { $_devDistro = $_cand; break }
        }
    } catch {}
    if (-not $_devDistro) {
        Write-Host '  [!] No MiOS-DEV / podman-MiOS-DEV WSL distro registered. Run irm|iex one-liner to provision.' -ForegroundColor Yellow
        return
    }
    if ($Args.Count -eq 0) {
        & (Join-Path $Global:MiosBin 'mios.cmd') terminal
    } else {
        & wsl.exe -d $_devDistro --cd / --user (Get-MiosLinuxLogin $_devDistro) @Args
    }
}

function mios-mini {
    [CmdletBinding()]
    param([Parameter(ValueFromRemainingArguments)]$Args)
    if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
        $_distro = $null
        foreach ($_d in @('podman-MiOS-DEV','MiOS-DEV')) {
            try {
                $_chk = & wsl.exe -d $_d -u root --exec echo ready 2>$null
                if ($LASTEXITCODE -eq 0 -and $_chk -match 'ready') { $_distro = $_d; break }
            } catch {}
        }
        if ($_distro) {
            & wsl.exe -d $_distro --cd / --user (Get-MiosLinuxLogin $_distro) -- /usr/libexec/mios/mios-dashboard --mini --once @Args
            return
        }
    }
    if (Get-Command Show-MiosDashboard -ErrorAction SilentlyContinue) {
        $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
        $cfg  = ''
        foreach ($_c in @((Join-Path $_miosInstallRoot 'fastfetch\config.jsonc'), (Join-Path $_sysDrive 'MiOS\fastfetch\config.jsonc'), 'M:\MiOS\fastfetch\config.jsonc')) {
            if (Test-Path -LiteralPath $_c) { $cfg = $_c; break }
        }
        $logo = ''
        foreach ($_l in @((Join-Path $_miosInstallRoot 'fastfetch\mios.txt'), (Join-Path $_sysDrive 'MiOS\fastfetch\mios.txt'), 'M:\MiOS\fastfetch\mios.txt')) {
            if (Test-Path -LiteralPath $_l) { $logo = $_l; break }
        }
        Show-MiosDashboard -ConfigPath $cfg -LogoPath $logo
    } else {
        if (Get-Command fastfetch -ErrorAction SilentlyContinue) {
            & fastfetch --logo none
        } else {
            Write-Host '  MiOS Mini: WSL distro not running. Start with: mios dev' -ForegroundColor DarkGray
        }
    }
}

function mios-metal {
    if (Get-Command Show-MiosDashboard -ErrorAction SilentlyContinue) {
        $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
        $cfg  = ''
        foreach ($_c in @((Join-Path $_miosInstallRoot 'fastfetch\config.jsonc'), (Join-Path $_sysDrive 'MiOS\fastfetch\config.jsonc'), 'M:\MiOS\fastfetch\config.jsonc')) {
            if (Test-Path -LiteralPath $_c) { $cfg = $_c; break }
        }
        $logo = ''
        foreach ($_l in @((Join-Path $_miosInstallRoot 'fastfetch\mios.txt'), (Join-Path $_sysDrive 'MiOS\fastfetch\mios.txt'), 'M:\MiOS\fastfetch\mios.txt')) {
            if (Test-Path -LiteralPath $_l) { $logo = $_l; break }
        }
        Show-MiosDashboard -ConfigPath $cfg -LogoPath $logo
    } else {
        Write-Host '  [!] mios mini: Show-MiosDashboard not loaded.' -ForegroundColor Yellow
    }
}

function mios-dash {
    $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    $_ascii = $null
    foreach ($_p in @(
        (Join-Path $_sysDrive 'MiOS\fastfetch\mios.txt'),
        (Join-Path $_sysDrive 'usr\share\mios\branding\mios.txt'),
        'M:\MiOS\fastfetch\mios.txt',
        'M:\usr\share\mios\branding\mios.txt'
    )) {
        if (Test-Path -LiteralPath $_p) { $_ascii = $_p; break }
    }
    if ($_ascii) {
        Write-Host ''
        foreach ($_l in (Get-Content -LiteralPath $_ascii)) {
            Write-Host $_l -ForegroundColor Blue
        }
        Write-Host ''
    }

    Write-Host '  MiOS -- Full system view' -ForegroundColor Cyan
    Write-Host '  ------------------------' -ForegroundColor DarkCyan

    # Sys specs via fastfetch (full module list, no frame).
    $_ffCfg = $null
    foreach ($_c in @(
        (Join-Path $_sysDrive 'MiOS\fastfetch\config.jsonc'),
        (Join-Path $_sysDrive 'usr\share\mios\fastfetch\config.jsonc'),
        'M:\MiOS\fastfetch\config.jsonc',
        'M:\usr\share\mios\fastfetch\config.jsonc'
    )) {
        if (Test-Path -LiteralPath $_c) { $_ffCfg = $_c; break }
    }
    if (Get-Command fastfetch -ErrorAction SilentlyContinue) {
        if ($_ffCfg) { & fastfetch -c $_ffCfg --logo none } else { & fastfetch --logo none }
    } else {
        Write-Host '  [fastfetch unavailable]' -ForegroundColor DarkGray
    }

    # MiOS-DEV service status (Quadlets + portal + dev-VM-essentials).
    # Reads from the running podman-MiOS-DEV WSL distro via wsl.exe.
    Write-Host ''
    Write-Host '  MiOS-DEV services' -ForegroundColor Cyan
    Write-Host '  -----------------' -ForegroundColor DarkCyan
    if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
        $_distro = $null
        foreach ($_d in @('podman-MiOS-DEV','MiOS-DEV')) {
            try {
                $_chk = & wsl.exe -d $_d -u root --exec echo ready 2>$null
                if ($LASTEXITCODE -eq 0 -and $_chk -match 'ready') { $_distro = $_d; break }
            } catch {}
        }
        if ($_distro) {
            try {
                & wsl.exe -d $_distro --user (Get-MiosLinuxLogin $_distro) -- bash -lc 'systemctl --user list-units --type=service --state=active --no-legend --no-pager 2>/dev/null | head -30; echo ""; echo "graphical-session.target: $(systemctl --user is-active graphical-session.target 2>/dev/null)"; echo "xdg-desktop-portal.service: $(systemctl --user is-active xdg-desktop-portal.service 2>/dev/null)"; echo "podman.socket: $(systemctl --user is-active podman.socket 2>/dev/null)"'
            } catch {
                Write-Host "  [!] failed to query MiOS-DEV services: $_" -ForegroundColor Yellow
            }
        } else {
            Write-Host '  [MiOS-DEV distro not running -- start with: mios dev]' -ForegroundColor DarkGray
        }
    } else {
        Write-Host '  [wsl.exe not available]' -ForegroundColor DarkGray
    }

    # Podman machine state (Windows host side).
    Write-Host ''
    Write-Host '  Podman machine' -ForegroundColor Cyan
    Write-Host '  --------------' -ForegroundColor DarkCyan
    if (Get-Command podman -ErrorAction SilentlyContinue) {
        try { & podman machine list 2>&1 | Out-Host } catch {}
        try { & podman info --format '  Hostname:   {{.Host.Hostname}}
  Server OS:  {{.Host.OS}}
  CPUs:       {{.Host.CPUs}}
  Memory:     {{.Host.MemTotal}} bytes' 2>$null } catch {}
    } else {
        Write-Host '  [podman not on PATH]' -ForegroundColor DarkGray
    }
    Write-Host ''
}

function mios-help {
    Write-Host ''
    Write-Host '  MiOS commands' -ForegroundColor Cyan
    Write-Host '  -------------' -ForegroundColor DarkCyan
    Write-Host '  mios <verb>   unified dispatcher (tab-complete supported)' -ForegroundColor White
    Write-Host '                  or use mios-<verb> directly:' -ForegroundColor DarkGray
    Write-Host '  mios build    run the full MiOS OS bootstrap (WSL2 + podman + dev VM)' -ForegroundColor White
    Write-Host '  mios update   re-run Get-MiOS.ps1 (refresh terminal install)' -ForegroundColor White
    Write-Host '  mios pull     git fetch + hard reset root overlay to origin/main' -ForegroundColor White
    Write-Host '  mios config   open the HTML configurator (mios.toml editor)' -ForegroundColor White
    Write-Host '  mios ai       open Open WebUI (rich LLM interface) in your browser' -ForegroundColor White
    Write-Host '  mios dev      wsl into MiOS-DEV (root /) as the MiOS login, [identity].username; re-run the installer after changing it' -ForegroundColor White
    Write-Host '  mios dash     FULL dashboard: ASCII banner + services + extended sys specs' -ForegroundColor White
    Write-Host '  mios xbox     Xbox VM Secure Boot / XML repair' -ForegroundColor White
    Write-Host '  mios virt     apply optimized VM config + CPU pinning' -ForegroundColor White
    Write-Host '  mios vfio     configure GPU/USB passthrough (Isolation)' -ForegroundColor White
    Write-Host '  mios help     this list' -ForegroundColor White
    Write-Host ''
}

$Script:MiosKnownVerbs = @('build','update','pull','config','ai','dev','dash','mini','help','code','xbox','virt','vfio','tune','summary','profile','assess','iommu','theme','user')

function mios {
    [CmdletBinding()]
    param(
        [Parameter(Position=0)]
        [string]$Verb,
        [Parameter(ValueFromRemainingArguments)]
        $Args
    )
    if (-not $Verb) { $Verb = 'help' }
    if ($Script:MiosKnownVerbs -contains $Verb.ToLowerInvariant()) {
        $cmd = "mios-$($Verb.ToLowerInvariant())"
        if (Get-Command $cmd -ErrorAction SilentlyContinue) {
            & $cmd @Args
        } else {
            Write-Host "  [!] mios: verb '$Verb' wrapper not found. Try: mios help" -ForegroundColor Yellow
        }
        return
    }
    # Free-form query -> Hermes-Agent /v1/chat/completions.
    $_query = (@($Verb) + @($Args)) -join ' '
    $_ask = Join-Path $Global:MiosBin 'mios-ask.ps1'
    if (Test-Path -LiteralPath $_ask) {
        & $_ask $_query
    } else {
        Write-Host "  [!] mios-ask.ps1 not staged. Try: mios help" -ForegroundColor Yellow
    }
}

Register-ArgumentCompleter -CommandName mios -ParameterName Verb -ScriptBlock {
    param($cmdName, $paramName, $wordToComplete, $cmdAst, $fakeBoundParam)
    $Script:MiosKnownVerbs |
        Where-Object { $_ -like "$wordToComplete*" } |
        ForEach-Object { [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }
}

function _MiosResolveStartupVerb {
    $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    $_cands = @(
        (Join-Path $env:USERPROFILE '.config\mios\mios.toml'),
        (Join-Path $_sysDrive 'etc\mios\mios.toml'),
        (Join-Path $_sysDrive 'usr\share\mios\mios.toml'),
        (Join-Path $_sysDrive 'MiOS\usr\share\mios\mios.toml'),
        'M:\etc\mios\mios.toml',
        'M:\usr\share\mios\mios.toml'
    )
    foreach ($_c in $_cands) {
        if (-not (Test-Path -LiteralPath $_c)) { continue }
        try {
            $_t = [IO.File]::ReadAllText($_c, (New-Object System.Text.UTF8Encoding($false)))
        } catch { continue }
        $_sec = [regex]::Match($_t, '(?ms)^\[terminal\.startup\]\s*\r?\n(?<body>.*?)(?=^\[[^\]]+\]|\z)')
        if (-not $_sec.Success) { continue }
        $_body = $_sec.Groups['body'].Value
        # Per-platform key wins over cross-platform 'verb' key.
        $_keys = @('windows','verb')
        foreach ($_k in $_keys) {
            $_m = [regex]::Match($_body, ('(?m)^\s*' + [regex]::Escape($_k) + '\s*=\s*"([^"]*)"'))
            if ($_m.Success) { return $_m.Groups[1].Value.Trim() }
        }
    }
    return 'mini'
}

if (-not $_miosExplicitCommand -and -not $Global:MiosStartupVerbFired -and $Host.UI.RawUI -and (-not $env:MIOS_SKIP_MOTD) -and (-not [Console]::IsInputRedirected) -and (-not [Console]::IsOutputRedirected)) {
    $Global:MiosStartupVerbFired = $true
    $_startupVerb = _MiosResolveStartupVerb
    if ($_startupVerb) {
        try { mios $_startupVerb } catch {}
    }
}

# btop on Windows -> prefer native btop.exe (btop4win) if available;
# otherwise resize window to reading mode and run the dev VM's Linux btop via WSL (UNIFIED).
function btop {
    $_native = (Get-Command btop.exe -CommandType Application -ErrorAction SilentlyContinue)
    if ($_native) {
        if (-not $env:BTOP_CONFIG_DIR) {
            $_sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
            foreach ($_bDir in @(
                (Join-Path $_sysDrive 'MiOS\btop'),
                'M:\MiOS\btop',
                (Join-Path $env:LOCALAPPDATA 'btop')
            )) {
                if (Test-Path -LiteralPath $_bDir) { $env:BTOP_CONFIG_DIR = $_bDir; break }
            }
        }
        & $_native.Source @args
        return
    }
    $_devCandidates = @('podman-MiOS-DEV','MiOS-DEV','podman-MiOS-BUILDER','MiOS-BUILDER')
    $_wslList = @()
    try { $_wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0,'').Trim() } | Where-Object { $_ } } catch {}
    $_dev = $null
    foreach ($_c in $_devCandidates) {
        if ($_wslList -contains $_c) { $_dev = $_c; break }
    }
    if (-not $_dev) {
        Write-Host '  [!] No native btop.exe or MiOS-DEV WSL distro found -- cannot run btop.' -ForegroundColor Yellow
        return
    }
    try { Set-MiosWindow -Mode reading } catch {}
    Start-Sleep -Milliseconds 200
    try {
        & wsl.exe -d $_dev --user (Get-MiosLinuxLogin $_dev) -- btop @args
    } finally {
        try { Set-MiosWindow -Mode portal } catch {}
    }
}

# Windows tmux dispatch is rendered and enforced by the native Rust SSOT launcher.
function tmux {
    $_nativeBin = if ($env:MIOS_NATIVE_BIN) { $env:MIOS_NATIVE_BIN } else { $_miosNativeBin }
    if (-not $args.Count) {
        $_miosTmux = Start-Process -FilePath (Join-Path $_nativeBin 'mios-launch.exe') -ArgumentList '--tmux' -NoNewWindow -Wait -PassThru
        $global:LASTEXITCODE = $_miosTmux.ExitCode
        return
    }
    & (Join-Path $_nativeBin 'mios-launch.exe') --tmux @args
}
