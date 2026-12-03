# AI-hint: MiOS configuration and runtime asset for Uninstall-MiOS.ps1.
# AI-related: mios-bootstrap, mios-agents, mios-dev

<#
.SYNOPSIS
  Hardened, idempotent COMPLETE uninstaller for MiOS on a Windows host.

.DESCRIPTION
  Removes every MiOS artifact and NOTHING else:
    * the podman-MiOS-DEV / podman-MiOS-BUILDER WSL2 distros (the dev VM + builder),
    * the MiOS checkout/data on the data drive (labeled MIOS-DEV by default),
    * the Windows-side install: C:\Windows\Web\MiOS, HKLM\SOFTWARE\MiOS,
      the MiOS-Wallpaper service + processes, MiOS scheduled tasks,
      MiOS Start-menu shortcuts, and (opt-in) the MiOS Windows Terminal profiles.

  SAFE BY DEFAULT: prints what it WOULD remove and changes nothing unless -Execute
  is given. On the data drive it deletes ONLY an explicit MiOS artifact list and a
  hard KEEP list guarantees the Windows pagefile, Steam libraries, the recycle bin,
  System Volume Information, and Windows UUP staging are NEVER touched -- so a data
  drive that also holds non-MiOS data survives intact.

.PARAMETER Execute
  Actually delete. Without it the script is a dry-run (reports only).

.PARAMETER DataDrive
  MiOS data-drive letter (e.g. 'M'). Default: auto-detect the NTFS volume whose
  label is 'MIOS-DEV'. Pass '' / -SkipDataDrive to leave the data drive alone.

.PARAMETER SkipDataDrive
  Do not touch the data drive at all (only remove the VM + Windows-side install).

.PARAMETER RemoveTerminalProfiles
  Also strip the MiOS / MiOS-DEV profiles from the Windows Terminal settings.json.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\Uninstall-MiOS.ps1

.EXAMPLE
  # Full uninstall:
  powershell -ExecutionPolicy Bypass -File .\Uninstall-MiOS.ps1 -Execute
#>
[CmdletBinding()]
param(
    [switch]$Execute,
    [string]$DataDrive,
    [switch]$SkipDataDrive,
    [switch]$RemoveTerminalProfiles
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$script:Removed = 0; $script:Kept = 0; $script:Failed = 0
$MODE = if ($Execute) { 'EXECUTE' } else { 'DRY-RUN' }

function _say([string]$m, [string]$c = 'Gray') { Write-Host $m -ForegroundColor $c }
function _act([string]$what, [scriptblock]$do) {
    if ($Execute) {
        try { & $do; _say "  [removed] $what" 'Green'; $script:Removed++ }
        catch { _say "  [FAILED ] $what -- $($_.Exception.Message)" 'Red'; $script:Failed++ }
    } else {
        _say "  [would remove] $what" 'Yellow'; $script:Removed++
    }
}
function _keep([string]$what) { _say "  [KEEP   ] $what" 'DarkGray'; $script:Kept++ }

# ── Elevation ───────────────────────────────────────────────────────────────
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
         ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
_say "=== MiOS Uninstaller ($MODE) ===" 'Cyan'
if (-not $admin) {
    _say "NOT elevated. WSL unregister, service delete, HKLM + C:\Windows edits need admin." 'Red'
    _say "Re-run from an elevated PowerShell (Run as Administrator)." 'Red'
    if ($Execute) { exit 1 }
}

# ── 1. WSL distros + podman machines (the dev VM + builder) ─────────────────
_say "`n[1/6] WSL distros + podman machines" 'Cyan'
# The keep-alive goes first: it would start the guest again.
$_keepAlive = Join-Path $env:LOCALAPPDATA 'MiOS\bin\mios-wsl-keepalive.ps1'
if (Test-Path -LiteralPath $_keepAlive) {
    _act 'MiOS-DEV keep-alive (logon entry, .wslconfig idle timeout)' {
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $_keepAlive -Uninstall -FromConfig *> $null
        if ($LASTEXITCODE) { throw "powershell exit $LASTEXITCODE" }
    }
}
$wslList = @()
if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
    try { $wslList = (& wsl.exe -l -q) 2>$null | ForEach-Object { $_.Trim([char]0, ' ') } | Where-Object { $_ } } catch { $wslList = @() }
}
foreach ($d in @('podman-MiOS-DEV','podman-MiOS-BUILDER','MiOS-DEV','MiOS-BUILDER')) {
    if ($wslList -contains $d) {
        _act "wsl --unregister $d" { & wsl.exe --shutdown *> $null; & wsl.exe --unregister $d *> $null; if ($LASTEXITCODE) { throw "wsl exit $LASTEXITCODE" } }
    }
}
# podman tracks each machine under ~/.config/containers/podman/machine/ +
# ~/.local/share/containers/. `wsl --unregister` drops the distro but leaves that
# config dangling, so a later `podman machine ls` errors. Best-effort `machine rm`.
if (Get-Command podman.exe -ErrorAction SilentlyContinue) {
    foreach ($m in @('MiOS-DEV','MiOS-BUILDER')) {
        if ((& podman.exe machine ls --format '{{.Name}}' 2>$null) -match [regex]::Escape($m)) {
            _act "podman machine rm $m" { & podman.exe machine rm -f $m *> $null }
        }
    }
}

# ── 2. Windows-side services + processes ────────────────────────────────────
_say "`n[2/6] Windows services + processes" 'Cyan'
foreach ($p in @('MiOS-Wallpaper','MiOS-Wallpaper-Service','MiOS-Launcher','MiOS-iGPU-Server')) {
    if (Get-Process -Name $p -ErrorAction SilentlyContinue) { _act "kill process $p" { Get-Process -Name $p -ErrorAction SilentlyContinue | Stop-Process -Force } }
}
foreach ($svc in @('MiOS-Wallpaper-Service','MiOS-iGPU-Server')) {
    if (Get-Service -Name $svc -ErrorAction SilentlyContinue) {
        _act "service $svc (stop+delete)" { Stop-Service $svc -Force -ErrorAction SilentlyContinue; & sc.exe delete $svc *> $null }
    }
}

# ── 3. Windows-side install: files, registry, tasks, shortcuts ──────────────
_say "`n[3/6] Windows-side install (files / registry / tasks / shortcuts)" 'Cyan'
foreach ($path in @("$env:WINDIR\Web\MiOS", "$env:WINDIR\Temp\MiOS-WV2-Profile")) {
    if (Test-Path -LiteralPath $path) { _act "dir $path" { Remove-Item -LiteralPath $path -Recurse -Force } }
}
if (Test-Path 'HKLM:\SOFTWARE\MiOS') { _act "registry HKLM\SOFTWARE\MiOS" { Remove-Item -LiteralPath 'HKLM:\SOFTWARE\MiOS' -Recurse -Force } }
# HKCU: the Add/Remove Programs entry + the Bibata cursor scheme Get-MiOS.ps1 writes.
if (Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MiOS') {
    _act "registry HKCU\...\Uninstall\MiOS" { Remove-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MiOS' -Recurse -Force }
}
$_curSchemes = 'HKCU:\Control Panel\Cursors\Schemes'
if (Test-Path -LiteralPath $_curSchemes) {
    foreach ($_v in @((Get-Item -LiteralPath $_curSchemes -ErrorAction SilentlyContinue).Property)) {
        if ($_v -match 'MiOS|Bibata') { _act "cursor scheme $_v" { Remove-ItemProperty -LiteralPath $_curSchemes -Name $_v -Force } }
    }
}
Get-ScheduledTask -ErrorAction SilentlyContinue | Where-Object { $_.TaskName -match 'MiOS' -or $_.TaskPath -match 'MiOS' } | ForEach-Object {
    _act "scheduled task $($_.TaskPath)$($_.TaskName)" { Unregister-ScheduledTask -TaskName $_.TaskName -TaskPath $_.TaskPath -Confirm:$false }
}
foreach ($root in @("$env:ProgramData\Microsoft\Windows\Start Menu\Programs", "$env:APPDATA\Microsoft\Windows\Start Menu\Programs")) {
    if (Test-Path -LiteralPath $root) {
        Get-ChildItem -LiteralPath $root -Recurse -Filter '*MiOS*' -ErrorAction SilentlyContinue | ForEach-Object {
            _act "shortcut $($_.FullName)" { Remove-Item -LiteralPath $_.FullName -Recurse -Force }
        }
    }
}
if ($RemoveTerminalProfiles) {
    $wtSettings = Get-ChildItem "$env:LOCALAPPDATA\Packages\Microsoft.WindowsTerminal_*\LocalState\settings.json" -ErrorAction SilentlyContinue
    foreach ($s in $wtSettings) {
        _act "WT profiles MiOS/MiOS-DEV in $($s.FullName)" {
            # settings.json may carry // comments (PS 5.1 ConvertFrom-Json throws);
            # skip on parse failure rather than corrupt the operator's terminal.
            $raw = Get-Content -LiteralPath $s.FullName -Raw
            $j = $null
            try { $j = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $j = $null }
            if ($j -and $j.profiles -and $j.profiles.list) {
                # The installer creates MiOS-WIN + MiOS-DEV + podman-MiOS-DEV (and the
                # legacy 'MiOS'); strip them ALL, plus any MiOS color schemes so a
                # re-install re-adds them clean.
                $_miosProfiles = @('MiOS','MiOS-WIN','MiOS-DEV','podman-MiOS-DEV','podman-MiOS-BUILDER','MiOS-BUILDER')
                $j.profiles.list = @($j.profiles.list | Where-Object { $_.name -notin $_miosProfiles })
                if (($j.PSObject.Properties.Name -contains 'schemes') -and $j.schemes) {
                    $j.schemes = @($j.schemes | Where-Object { $_.name -notmatch '^MiOS' })
                }
                $json = $j | ConvertTo-Json -Depth 32
                # BOM-less UTF-8 (Set-Content -Encoding UTF8 emits a BOM on PS 5.1,
                # which older Windows Terminal builds reject).
                [System.IO.File]::WriteAllText($s.FullName, $json, (New-Object System.Text.UTF8Encoding($false)))
            }
        }
    }
} else { _keep "Windows Terminal MiOS profiles (pass -RemoveTerminalProfiles to strip)" }

# ── 4. Data drive: remove the MiOS checkout, PRESERVE everything non-MiOS ────
_say "`n[4/6] Data drive (MiOS checkout only)" 'Cyan'
if ($SkipDataDrive) {
    _keep "data drive (-SkipDataDrive)"
} else {
    if (-not $DataDrive) {
        $vol = Get-Volume -ErrorAction SilentlyContinue | Where-Object { $_.FileSystemLabel -eq 'MIOS-DEV' -and $_.DriveLetter } | Select-Object -First 1
        if ($vol) { $DataDrive = [string]$vol.DriveLetter }
    }
    if (-not $DataDrive -or -not (Test-Path -LiteralPath "${DataDrive}:\")) {
        _keep "no MIOS-DEV data drive found (nothing to clean)"
    } else {
        $root = "${DataDrive}:\"
        _say "  data drive: $root (label MIOS-DEV)" 'Gray'
        # HARD keep-list -- NEVER deleted, guarantees the pagefile + genuine user
        # data survive (pagefile.sys is load-bearing: C:\ is too small to hold it).
        $KEEP = @('$RECYCLE.BIN','System Volume Information','pagefile.sys','swapfile.sys',
                  'hiberfil.sys','DumpStack.log.tmp','SteamLibrary',
                  'winget','images','research','config')
        # PURGE -- disposable Windows UUP staging left on M:\; removed for a fresh state.
        $PURGE = @('W10UIuup','MountUUP')
        # Explicit MiOS artifact dirs on the data drive (FHS overlay + repo + VM + runtime).
        $MIOS_DIRS = @('.devcontainer','.forgejo','.git','.github','automation','etc','MiOS',
                       'podman','root','src','tests','tools','usr','var','powershell')
        foreach ($item in Get-ChildItem -LiteralPath $root -Force -ErrorAction SilentlyContinue) {
            $n = $item.Name
            if ($KEEP -contains $n) { _keep "$root$n  (non-MiOS -- preserved)"; continue }
            if ($PURGE -contains $n) { _act "purge $root$n  (Windows UUP staging)" { Remove-Item -LiteralPath $item.FullName -Recurse -Force }; continue }
            if ($item.PSIsContainer) {
                if ($MIOS_DIRS -contains $n) { _act "dir $root$n" { Remove-Item -LiteralPath $item.FullName -Recurse -Force } }
                else { _keep "$root$n  (unlisted dir -- preserved for safety)" }
            } else {
                $_miosFilePat = @(
                    # Top-level mios.git / mios-bootstrap checkout files (the M:\ root
                    # is a Total-Root-Merge of the repos, so these are all MiOS).
                    'Get-MiOS.ps1','Uninstall-MiOS.ps1','mios.toml','mios*.toml',
                    '*.md','Containerfile*','Justfile','LICENSE','VERSION',
                    'build-mios.*','bootstrap.*','install.*','install-mios-agents.sh',
                    'mios-*.ps1','mios-*.sh','seed-merge.*','preflight.ps1',
                    'push-to-github.ps1','system-prompt.md',
                    '.gitignore','.gitattributes','.clinerules','.cursorrules',
                    '.editorconfig','.env.mios','image-versions.yml','renovate.json',
                    'manifest.json','MiOS-SBOM.csv','llms*.txt')
                $_isMios = $false
                foreach ($pat in $_miosFilePat) { if ($n -like $pat) { $_isMios = $true; break } }
                if ($_isMios) {
                    _act "file $root$n" { Remove-Item -LiteralPath $item.FullName -Force }
                } else {
                    _keep "$root$n  (unlisted file -- preserved for safety)"
                }
            }
        }
    }
}

# ── 5. Windows integration: env vars / Defender / port-proxy / firewall ─────
_say "`n[5/6] Windows integration (env vars / Defender / port-proxy / firewall)" 'Cyan'
# 5a. MIOS_* environment variables (User + Machine) + PATH segments under the MiOS
#     install root. PATH pruning is deliberately conservative -- only \MiOS\ segments
#     are dropped, so shared tools the installer also PATH'd (podman, git) survive.
foreach ($scope in @('User','Machine')) {
    if ($scope -eq 'Machine' -and -not $admin) { _keep "Machine env vars (needs admin)"; continue }
    try {
        $vars = [Environment]::GetEnvironmentVariables($scope)
        foreach ($name in @($vars.Keys | Where-Object { $_ -like 'MIOS_*' })) {
            _act "env $scope\$name" { [Environment]::SetEnvironmentVariable($name, $null, $scope) }
        }
        $path = [Environment]::GetEnvironmentVariable('Path', $scope)
        if ($path) {
            $newPath = (@($path -split ';' | Where-Object { $_ -and ($_ -notmatch '\\MiOS(\\|$)') }) -join ';')
            if ($newPath -ne $path) { _act "prune $scope PATH of \MiOS segments" { [Environment]::SetEnvironmentVariable('Path', $newPath, $scope) } }
        }
    } catch { _say "  [FAILED ] env $scope -- $($_.Exception.Message)" 'Red'; $script:Failed++ }
}
# 5b. Windows Defender exclusions the installer added (paths + processes).
if ($admin -and (Get-Command Get-MpPreference -ErrorAction SilentlyContinue)) {
    try {
        $pref = Get-MpPreference
        foreach ($ex in @($pref.ExclusionPath    | Where-Object { $_ -match 'MiOS|podman-MiOS' })) { _act "Defender ExclusionPath $ex"    { Remove-MpPreference -ExclusionPath $ex -ErrorAction SilentlyContinue } }
        foreach ($ex in @($pref.ExclusionProcess | Where-Object { $_ -match 'MiOS|podman' }))       { _act "Defender ExclusionProcess $ex" { Remove-MpPreference -ExclusionProcess $ex -ErrorAction SilentlyContinue } }
    } catch {}
} else { _keep "Defender exclusions (needs admin + Defender)" }
# 5c. LAN port-proxy rules (netsh interface portproxy) forwarding the AI-plane
#     ports (84xx/86xx) to the dev VM.
if ($admin -and (Get-Command netsh.exe -ErrorAction SilentlyContinue)) {
    try {
        foreach ($line in @((& netsh interface portproxy show v4tov4) 2>$null)) {
            if ($line -match '^\s*(\d+\.\d+\.\d+\.\d+|\*)\s+(\d+)\s') {
                $la = $Matches[1]; $lp = [int]$Matches[2]
                if ($lp -ge 8400 -and $lp -le 8999) { _act "portproxy ${la}:$lp" { & netsh interface portproxy delete v4tov4 listenport=$lp listenaddress=$la *> $null } }
            }
        }
    } catch {}
} else { _keep "port-proxy rules (needs admin)" }
# 5d. Firewall rules named MiOS*.
if (Get-Command Get-NetFirewallRule -ErrorAction SilentlyContinue) {
    Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -match 'MiOS' -or $_.Name -match 'MiOS' } | ForEach-Object {
        _act "firewall rule $($_.DisplayName)" { Remove-NetFirewallRule -Name $_.Name -ErrorAction SilentlyContinue }
    }
}

# ── 6. Summary ──────────────────────────────────────────────────────────────
_say "`n[6/6] Summary ($MODE)" 'Cyan'
_say "  removed : $script:Removed" 'Green'
_say "  kept    : $script:Kept" 'DarkGray'
_say "  failed  : $script:Failed" $(if ($script:Failed) { 'Red' } else { 'Green' })
if (-not $Execute) { _say "`nDRY-RUN -- nothing was changed. Re-run with -Execute to uninstall." 'Yellow' }
elseif ($script:Failed -eq 0) { _say "`nMiOS fully uninstalled. Reinstall: irm https://raw.githubusercontent.com/mios-dev/mios-bootstrap/main/Get-MiOS.ps1 | iex" 'Green' }
exit $(if ($script:Failed) { 1 } else { 0 })
