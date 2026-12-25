# AI-hint: PowerShell entry point for MiOS installation that configures the MiOS-DEV podman-machine, handles initial licensing, and manages the SSH handoff to the Linux-side build driver ...
# AI-doc: usr/share/doc/mios/manual/root.md

param(
    [switch]$BootstrapOnly,
    [switch]$BuildOnly,
    [string]$SourceRoot = '',
    [string]$BuildDistro = '',
    [switch]$FullBuild,
    [switch]$DeployPipeline,

    # -Unattended: take all defaults; no interactive prompts.
    [switch]$Unattended,

    # -ImportWsl: fast-path WSL import without full bootstrap build.
    [switch]$ImportWsl,
    [string]$WslArchive = '',
    [string]$WslInstallDir = '',
    [parameter(ValueFromRemainingArguments = $true)]
    [string[]]$Passthrough = @()
)

$ErrorActionPreference = "Stop"
$ProgressPreference    = "SilentlyContinue"
# This script's own source: Phase 4's elevated exposure worker is compiled from fixed functions in it, never its top
# level. `mios build` runs it as a script block, where $PSCommandPath is empty.
$script:MiosBuildSource = if ($PSCommandPath) { [IO.File]::ReadAllText($PSCommandPath) } else { $MyInvocation.MyCommand.Definition }

function Resolve-MiosBuilderDistribution([string]$Machine) {
    $registered = @(& wsl.exe --list --quiet 2>$null) |
        ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ }
    foreach ($candidate in @($Machine, "podman-$Machine")) {
        if ($registered -contains $candidate) { return $candidate }
    }
    throw "No registered WSL distribution for MiOS builder '$Machine'; existing machines are preserved."
}

function Install-MiosNativeCatalog([string]$Root, [string]$Machine) {
    $Root = (Resolve-Path -LiteralPath $Root -ErrorAction Stop).Path
    foreach ($required in @('usr\share\mios\mios.toml','Containerfile','.devcontainer\Containerfile','automation\55-native-build.sh')) {
        if (-not (Test-Path -LiteralPath (Join-Path $Root $required) -PathType Leaf)) {
            throw "Current-source build input missing: $required"
        }
    }
    $distribution = Resolve-MiosBuilderDistribution $Machine
    $linuxRoot = (& wsl.exe -d $distribution -u root -- wslpath -a -u $Root.Replace('\','/')) -join ''
    if ($LASTEXITCODE -ne 0 -or -not $linuxRoot) { throw 'Current source is not accessible in the MiOS builder' }
    # Bootstrap only the native management executable, then let its SSOT engine
    # build/lint/install the catalog. Use persistent builder output, not the source.
    & wsl.exe -d $distribution -u root -- env CARGO_HOME=/usr/local/cargo RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin CARGO_TARGET_DIR=/var/tmp/mios-native-build MIOS_NATIVE_INSTALL_ROOT=/ bash "$linuxRoot/automation/55-native-build.sh" | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -ne 0) { throw "Native SSOT build/install failed (exit $LASTEXITCODE)" }
    # Publish the vendor layer atomically; /etc and user SSOT layers persist.
    $pendingVendor = '/usr/share/mios/mios.toml.pending-' + [guid]::NewGuid().ToString('N')
    & wsl.exe -d $distribution -u root -- install -D -m 0644 "$linuxRoot/usr/share/mios/mios.toml" $pendingVendor
    if ($LASTEXITCODE -ne 0) { throw 'Current-source vendor SSOT staging failed' }
    & wsl.exe -d $distribution -u root -- mv -f -- $pendingVendor /usr/share/mios/mios.toml
    if ($LASTEXITCODE -ne 0) { throw 'Current-source vendor SSOT publication failed' }
    return @{ Distribution = $distribution; LinuxRoot = $linuxRoot }
}

# The MiOS login: the vendor/host [identity].username through MiOS's identity guard (the text mios.git's
# usr/share/mios/windows/*.ps1 carries), never a uid or a literal name. It is the one resolver every wsl.exe login in
# this installer takes. The guard prints its refusal on stderr; this throws, so a caller never falls back to a name.
# Python is single-quoted for the guest, and there is no 2>$null: Windows PowerShell turns any stderr line (wsl.exe
# prints config notices there) into a terminating error.
function Get-MiosLinuxLogin([string]$Distribution) {
    $identityProbe = 'import sys,pwd; sys.path.insert(0,''/usr/lib/mios''); import mios_toml as m; n=str((m.base_view().get(''identity'') or {}).get(''username'') or '''').strip(); p={e.pw_name: e for e in pwd.getpwall()}.get(n); print(n) if p and p.pw_uid != 0 and p.pw_uid >= m._uid_min() and not p.pw_shell.endswith((''nologin'', ''false'')) else sys.exit(''MiOS identity: the vendor/host [identity].username %r is not a login account here (missing, root, a system uid below UID_MIN, or no login shell)'' % n)'
    $login = ((& wsl.exe -d $Distribution -u root --exec python3 -c $identityProbe) -join '').Trim()
    if ($LASTEXITCODE -ne 0 -or -not $login -or $login -eq 'root') { throw "The MiOS login (vendor/host [identity].username) is not a usable account in $Distribution; set [identity].username and re-run the installer" }
    # Generated scripts and shortcuts carry the name as a literal, so only a plain login name is accepted.
    if ($login -cnotmatch '^[a-z_][a-z0-9_-]*$') { throw "The MiOS login in $Distribution is not a plain login name; set [identity].username and re-run the installer" }
    return $login
}

# MiOS's own offline payload installer, the call its Containerfile makes after [packages.mcp] (realize installs that
# section): the MCP venv from the vendored wheelhouse, tmux-mcp and the terminal fonts, each archive checked against its
# SSOT digest. It runs on every install, with no skip, so the payload always matches the checkout. Then the probe that
# mios-native-client-setup.ps1 runs, as the same uid-1000 user. Either failing is fatal.
function Install-MiosNativeMcp([string]$Machine) {
    $distribution = Resolve-MiosBuilderDistribution $Machine
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) { $PSNativeCommandUseErrorActionPreference = $false }
        $script:_mcpInstallOut = @(& wsl.exe -d $distribution -u root --exec /usr/libexec/mios/mios-mcp-server --install-native --source-root / --root / 2>&1 | ForEach-Object { "$_" })
        $script:_mcpInstallRc = $LASTEXITCODE
    }
    $script:_mcpInstallOut | ForEach-Object { Write-Log "mios-mcp-install: $_" }
    if ($script:_mcpInstallRc -ne 0) { throw "Native MiOS-MCP install failed (exit $($script:_mcpInstallRc)): /usr/libexec/mios/mios-mcp-server --install-native in $distribution" }
    # Python sources are single-quoted for the guest: no double quote reaches a native argument on either PowerShell.
    # No 2>$null: Windows PowerShell turns any stderr line (wsl.exe prints config notices there) into a terminating error.
    # The probe account is the MiOS login (Get-MiosLinuxLogin), never a uid literal; an unusable login is fatal.
    $user = Get-MiosLinuxLogin $distribution
    $python = ((& wsl.exe -d $distribution -u $user --exec python3 -c 'import sys; sys.path.insert(0, ''/usr/lib/mios''); import mios_toml; print(mios_toml.load_merged()[''mcp''][''python''])') -join '').Trim()
    if ($LASTEXITCODE -ne 0 -or -not $python.StartsWith('/')) { throw 'Could not resolve [mcp].python from the MiOS SSOT' }
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) { $PSNativeCommandUseErrorActionPreference = $false }
        $script:_mcpProbeOut = @(& wsl.exe -d $distribution -u $user --exec $python -c 'import os; from mcp import Client; assert os.getuid()!=0; assert os.access(''/usr/libexec/mios/tmux-mcp'',os.X_OK); print(''native-ready'')' 2>&1 | ForEach-Object { "$_" })
        $script:_mcpProbeRc = $LASTEXITCODE
    }
    $script:_mcpProbeOut | ForEach-Object { Write-Log "mios-mcp-probe: $_" }
    if ($script:_mcpProbeRc -ne 0 -or $script:_mcpProbeOut -notcontains 'native-ready') { throw "Native MiOS-MCP probe failed as $user (exit $($script:_mcpProbeRc)); see the mios-mcp-probe lines in the log" }
    Log-Ok "Native MiOS-MCP installed and probed as $user in $distribution"
}

# The installed Windows layout, the one source for every native-bin default and both PowerShell profile redirectors.
# Get-MiOS.ps1 carries the same function over Get-MiosWindowsInstallRoot; tests/test_install_native_layout.ps1 holds the
# two to one answer. Unelevated: %LOCALAPPDATA%\MiOS, User scope. Elevated: %SystemDrive%\MiOS, Machine scope. The
# installer's own paths win once set; MIOS_NATIVE_BIN overrides only the native bin.
function Get-MiosInstalledLayout {
    $elevated = if ($null -ne $script:IsAdmin) { [bool]$script:IsAdmin } else {
        try { ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) } catch { $false }
    }
    $root = if ($script:MiosInstallDir) { $script:MiosInstallDir }
            elseif ($elevated) { Join-Path $env:SystemDrive 'MiOS' }
            else { Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'MiOS' }
    $bin = if ($script:MiosBinDir) { $script:MiosBinDir } else { Join-Path $root 'bin' }
    return [pscustomobject]@{
        Root        = $root
        Bin         = $bin
        NativeBin   = if ($env:MIOS_NATIVE_BIN) { $env:MIOS_NATIVE_BIN } else { $bin }
        ProfileBody = Join-Path $root 'powershell\profile.ps1'
        Scope       = if ($elevated) { 'Machine' } else { 'User' }
    }
}

# Arguments for MiOS's client setup in the installed layout. A User layout (the unelevated install) passes -Scope User
# with its own bin and profile body, so the setup writes only User variables and never requests elevation.
function Get-MiosClientSetupArguments([string]$Setup, [string]$Distro, [string]$SourceRoot) {
    $layout = Get-MiosInstalledLayout
    $arguments = @{ Distro = $Distro; BinDirectory = $layout.Bin; SourceRoot = $SourceRoot }
    if ($layout.Scope -eq 'User') {
        $parameters = (Get-Command -Name $Setup -ErrorAction Stop).Parameters
        if (-not $parameters.ContainsKey('Scope') -or -not $parameters.ContainsKey('ProfilePath')) {
            throw "The MiOS client setup at $Setup has no -Scope User; update the MiOS checkout before a per-user install"
        }
        $arguments['Scope'] = 'User'
        $arguments['ProfilePath'] = $layout.ProfileBody
    }
    return $arguments
}

# True when the first mios.toml in $Candidates sets [bootstrap].dev_overlay_full = false. That skips the full dev
# overlay, whose [packages.build-toolchain] is the only source of the Rust toolchain the native catalog builds with.
function Test-MiosDevOverlayFullDisabled([string[]]$Candidates) {
    $top = $Candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $top) { return $false }
    $text = [IO.File]::ReadAllText($top, (New-Object System.Text.UTF8Encoding($false)))
    $m = [regex]::Match($text, '(?ms)^\[bootstrap\]\s*$.*?^\s*dev_overlay_full\s*=\s*(?<v>true|false)\s*$')
    return ($m.Success -and $m.Groups['v'].Value -eq 'false')
}

function Invoke-MiosNativeImageBuild([string]$Root, [string]$Machine) {
    $catalog = Install-MiosNativeCatalog $Root $Machine
    # The private key stays inside MiOS-DEV. Only its protected file path crosses
    # this argv boundary; native image-build validates and mounts the file. The
    # distribution's shell re-reads this command line, so the path is limited to
    # characters that shell cannot reinterpret.
    $buildEnv = @()
    if ($env:MIOS_RPM_SIGNING_KEY_FILE) {
        if ($env:MIOS_RPM_SIGNING_KEY_FILE -cnotmatch '^/[A-Za-z0-9._+/-]+$') { throw 'MIOS_RPM_SIGNING_KEY_FILE must name an absolute file inside MiOS-DEV using only A-Z a-z 0-9 . _ + / -' }
        $buildEnv += "MIOS_RPM_SIGNING_KEY_FILE=$($env:MIOS_RPM_SIGNING_KEY_FILE)"
    }
    # The Containerfile copies the Portal browser from .staged-portal, which is not in git.
    $staged = "$($catalog.LinuxRoot)/.staged-portal"
    & wsl.exe -d $catalog.Distribution -u root -- rm -rf $staged | Out-Null
    try {
        & wsl.exe -d $catalog.Distribution -u root -- bash "$($catalog.LinuxRoot)/tools/stage-portal.sh" | ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -ne 0) { throw 'The Portal browser could not be staged in MiOS-DEV' }
        & wsl.exe -d $catalog.Distribution -u root -- env @buildEnv /usr/bin/miosd image-build --root $catalog.LinuxRoot --target all | ForEach-Object { Write-Host $_ }
        $result = $LASTEXITCODE
    } finally {
        & wsl.exe -d $catalog.Distribution -u root -- rm -rf $staged | Out-Null
    }
    return $result
}

function Install-MiosNativeWindowsArtifact([string]$Root, [string]$Machine, [string]$Binary, [string]$Destination, [string]$ServiceName = '') {
    $distribution = Resolve-MiosBuilderDistribution $Machine
    $linuxRoot = (& wsl.exe -d $distribution -u root -- wslpath -a -u $Root.Replace('\','/')) -join ''
    if ($LASTEXITCODE -ne 0 -or -not $linuxRoot) { throw 'Windows artifact source is not accessible in MiOS-DEV' }
    $policyJson = & wsl.exe -d $distribution -u root -- env "MIOS_TOML_ROOT=$linuxRoot" /usr/bin/mios-toml-get --section build.native.windows
    if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve SSOT Windows artifact policy' }
    $policy = ($policyJson -join "`n") | ConvertFrom-Json -AsHashtable
    if ($policy.target -notin @('x86_64-pc-windows-gnu','x86_64-pc-windows-msvc')) { throw 'Invalid SSOT Windows artifact target' }
    $buildEnv = @('CARGO_HOME=/usr/local/cargo','RUSTUP_HOME=/usr/local/rustup','PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin')
    & wsl.exe -d $distribution -u root -- env @buildEnv /usr/bin/miosd native-windows-build --root $linuxRoot --binary $Binary --target-dir /var/tmp/mios-native-build | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -ne 0) { throw "SSOT Windows lint/build/static-artifact verification failed: $Binary" }
    $built = Join-Path $Root "tools\native\target\$($policy.target)\release\$Binary.exe"
    if (-not (Test-Path -LiteralPath $built -PathType Leaf)) { throw "Verified Windows artifact was not staged: $Binary" }
    $pending = $Destination + '.pending-' + [guid]::NewGuid().ToString('N')
    Copy-Item -LiteralPath $built -Destination $pending -ErrorAction Stop
    $linuxPending = (& wsl.exe -d $distribution -u root -- wslpath -a -u $pending.Replace('\','/')) -join ''
    if ($LASTEXITCODE -ne 0 -or -not $linuxPending) { throw 'Windows staged artifact is not accessible in MiOS-DEV' }
    & wsl.exe -d $distribution -u root -- /usr/bin/miosd native-artifact-check $linuxPending --platform windows --root $linuxRoot | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -ne 0) { throw "Staged Windows artifact failed the SSOT dependency gate: $Binary" }
    $restart = $false
    if ($ServiceName) {
        $service = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
        if ($service -and $service.Status -eq 'Running') { Stop-Service -Name $ServiceName -ErrorAction Stop; $restart = $true }
    }
    try { [IO.File]::Move($pending, $Destination, $true) }
    finally { if ($restart) { Start-Service -Name $ServiceName -ErrorAction Stop } }
    return $Destination
}

function Get-MiosDistroStepVerdict([int]$Exit, [string]$Script) {
    # A script run inside the distro succeeds only on exit 0. 127 is bash's "No such file or directory" for the script
    # itself: it is not in the distro yet (for example when the mios.git checkout of / did not land).
    if ($Exit -eq 0) { return [pscustomobject]@{ Ok = $true; Detail = '' } }
    if ($Exit -eq 127) { return [pscustomobject]@{ Ok = $false; Detail = "exit 127: $Script is missing in the distro" } }
    return [pscustomobject]@{ Ok = $false; Detail = "exit $Exit from $Script" }
}

function Ensure-MiosBuilder([string]$Machine, [hashtable]$Hardware) {
    $registered = @(& wsl.exe --list --quiet 2>$null) |
        ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ }
    foreach ($candidate in @($Machine, "podman-$Machine")) {
        if ($registered -contains $candidate) {
            & wsl.exe -d $candidate -u root -- /bin/true | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Existing builder '$candidate' is not responsive; its persistent state is preserved." }
            return $candidate
        }
    }
    $machines = @(& podman machine list --format '{{.Name}}' 2>$null)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect Podman machines; refusing to recreate an unknown builder.' }
    if ($machines -contains $Machine) {
        & podman machine start $Machine | ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -ne 0) { throw "Cannot start existing machine '$Machine'; its persistent state is preserved." }
    } else {
        New-BuilderDistro -HW $Hardware
    }
    return Resolve-MiosBuilderDistribution $Machine
}

# Build the current checkout without entering the provisioning/reset phases.
# The native engine reads layered SSOT, builds both declared images and verifies
# their runtime commands. It never fetches, resets, overlays or reaps the source.
if ($BuildOnly) {
    if (-not $SourceRoot) { $SourceRoot = $PSScriptRoot }
    $SourceRoot = (Resolve-Path -LiteralPath $SourceRoot -ErrorAction Stop).Path
    foreach ($required in @('usr\share\mios\mios.toml','Containerfile','.devcontainer\Containerfile')) {
        if (-not (Test-Path -LiteralPath (Join-Path $SourceRoot $required) -PathType Leaf)) { throw "Current-source build input missing: $required" }
    }
    if (-not $BuildDistro) {
        $binding = Get-Content -Raw -LiteralPath (Join-Path (Get-MiosInstalledLayout).NativeBin 'native-binding.json') -ErrorAction Stop | ConvertFrom-Json
        $BuildDistro = $binding.distro
    }
    if (-not $BuildDistro) { throw 'A provisioned MiOS builder distribution is required' }
    $nativeExit = Invoke-MiosNativeImageBuild -Root $SourceRoot -Machine $BuildDistro
    exit $nativeExit
}

function Disable-ConsoleQuickEdit {
    try {
        if (-not ('MiosConsole.Win32' -as [type])) {
            Add-Type -Namespace MiosConsole -Name Win32 -MemberDefinition '[System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern System.IntPtr GetStdHandle(int nStdHandle); [System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool GetConsoleMode(System.IntPtr hConsoleHandle, out uint lpMode); [System.Runtime.InteropServices.DllImport("kernel32.dll", SetLastError=true)] public static extern bool SetConsoleMode(System.IntPtr hConsoleHandle, uint dwMode);' -ErrorAction Stop
        }
        $h = [MiosConsole.Win32]::GetStdHandle(-10)   # STD_INPUT_HANDLE
        [uint32]$mode = 0
        if ([MiosConsole.Win32]::GetConsoleMode($h, [ref]$mode)) {
            $mode = ($mode -band (-bnot [uint32]0x40)) -bor [uint32]0x80
            [void][MiosConsole.Win32]::SetConsoleMode($h, $mode)
        }
    } catch {}
}
Disable-ConsoleQuickEdit

# Import MiOS.Build sub-modules
# A fetched script runs as a script block: it has no folder of its own, and its settings reader is fetched too.
$Script:MiosEntryRoot = if ($PSScriptRoot) { $PSScriptRoot } else { $PSHOME }
$buildModuleDir = Join-Path $Script:MiosEntryRoot 'automation\lib\MiOS.Build'
if (Test-Path $buildModuleDir) {
    Get-ChildItem -Path $buildModuleDir -Filter '*.psm1' -ErrorAction SilentlyContinue | ForEach-Object {
        Import-Module $_.FullName -Force -ErrorAction SilentlyContinue
    }
}

$_tomlModule = Join-Path $Script:MiosEntryRoot 'automation\lib\MiOS.Toml.psm1'
$Script:MiosTomlSource = if (Test-Path -LiteralPath $_tomlModule -PathType Leaf) { [IO.File]::ReadAllText($_tomlModule) }
else {
    [string](Invoke-RestMethod -Uri 'https://raw.githubusercontent.com/mios-developer/MiOS/main/automation/lib/MiOS.Toml.psm1' `
        -Headers @{ 'Cache-Control' = 'no-cache' } -ErrorAction Stop)
}
if ($Script:MiosTomlSource -notmatch '(?m)^function Get-MiosTomlValue\b') { throw 'The MiOS settings reader could not be fetched.' }
New-Module -Name 'MiOS.Toml' -ScriptBlock ([scriptblock]::Create($Script:MiosTomlSource)) | Import-Module -Force -DisableNameChecking -ErrorAction Stop
$script:_MiosTomlCache = @{}
function Resolve-MiosTomlLayers {
    if ($script:_MiosTomlCache.ContainsKey('_layers')) { return $script:_MiosTomlCache['_layers'] }
    # Never the checkout in C:\MiOS: every signed-in account can write there, and the layers below bound what an elevated
    # step opens. Get-MiOS.ps1 keeps the copies in usr\share\mios and etc\mios writable by administrators only.
    $layers = @()
    $sysDrive = if ($env:SystemDrive) { $env:SystemDrive } else { 'C:' }
    foreach ($p in @(
        (Join-Path $env:USERPROFILE '.config\mios\mios.toml'),
        (Join-Path $env:APPDATA 'MiOS\mios.toml'),
        (Join-Path $sysDrive 'etc\mios\mios.toml'),
        (Join-Path $sysDrive 'usr\share\mios\mios.toml'),
        'M:\etc\mios\mios.toml',
        'M:\usr\share\mios\mios.toml'
    )) {
        if ($p -and (Test-Path -LiteralPath $p)) {
            try {
                $_tier = $(if ($p -match '[\\/]usr[\\/]share[\\/]mios[\\/]') { 'vendor' } elseif ($p -match '[\\/]etc[\\/]mios[\\/]') { 'host' } else { 'user' })
                $layers += [pscustomobject]@{ Path = $p; Tier = $_tier; Text = [IO.File]::ReadAllText($p, (New-Object System.Text.UTF8Encoding($false))) }
            } catch {
                try {
                    $layers += [pscustomobject]@{ Path = $p; Tier = $_tier; Text = Get-Content -LiteralPath $p -Raw -Encoding UTF8 -ErrorAction Stop }
                } catch {}
            }
        }
    }
    $primaryVendor = Join-Path $sysDrive 'usr\share\mios\mios.toml'
    if (-not (Test-Path -LiteralPath $primaryVendor) -and -not (Test-Path -LiteralPath 'M:\usr\share\mios\mios.toml')) {
        try {
            $cb  = [int][double]::Parse((Get-Date -UFormat %s))
            $ref = if ($null -ne $MiosRef) { $MiosRef } else { 'main' }
            $url = "https://raw.githubusercontent.com/mios-dev/MiOS/$ref/usr/share/mios/mios.toml?cb=$cb"
            $layers += [pscustomobject]@{ Path = $url; Tier = 'vendor'; Text = (Invoke-RestMethod -Uri $url `
                -Headers @{ 'Cache-Control'='no-cache, no-store, max-age=0'; 'Pragma'='no-cache' } `
                -ErrorAction Stop) }
        } catch {}
    }
    $script:_MiosTomlCache['_layers'] = $layers
    return $layers
}
# Parsing lives in automation\lib\MiOS.Toml.psm1 (Get-MiosTomlValue / Resolve-MiosTomlText); only layer sourcing stays here.
Set-MiosTomlLayerProvider { Resolve-MiosTomlLayers }

function Get-MiosSsotPort {
    # [ports].<Key> through the layered Get-MiosTomlValue, or $null when no layer
    # carries a valid port. No vendor literal stands in for it: each caller leaves
    # that service out and says so by key (SearXNG: the one [ports].searxng).
    param([Parameter(Mandatory)][string]$Key)
    $port = Get-MiosTomlValue -Section 'ports' -Key $Key -Default 0
    if ($port -is [int] -and $port -ge 1 -and $port -le 65535) { return $port }
    return $null
}

function Resolve-MiosWslNetworkingMode {
    # [wsl2].networking_mode from the layered SSOT, the only source of the .wslconfig networkingMode. NAT (the default)
    # or mirrored, case-insensitive; anything else is NAT. Mirrored needs Windows 11 22H2 (build 22621): below it the
    # result is NAT. NAT is never upgraded to mirrored, whatever the Windows build.
    param([int]$WindowsBuild = [Environment]::OSVersion.Version.Build)
    $raw = ([string](Get-MiosTomlValue -Section 'wsl2' -Key 'networking_mode' -Default 'NAT')).Trim()
    if ($raw -ieq 'NAT') { return 'NAT' }
    if ($raw -ine 'mirrored') {
        Write-Host "  [!] WSL-NETWORKING-MODE-INVALID: mios.toml [wsl2].networking_mode '$raw' is neither NAT nor mirrored; using NAT." -ForegroundColor Yellow
        return 'NAT'
    }
    if ($WindowsBuild -lt 22621) {
        Write-Host "  [!] WSL-MIRRORED-UNSUPPORTED: mios.toml [wsl2].networking_mode is mirrored but Windows build $WindowsBuild is below 22621 (Windows 11 22H2); using NAT." -ForegroundColor Yellow
        return 'NAT'
    }
    return 'mirrored'
}

function Get-MiosWslExperimentalLines {
    # The .wslconfig [experimental] hostAddressLoopback line, managed from SSOT: written under mirrored networking (the
    # only mode that reads it), removed under NAT. Every other line and section is kept as it was.
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines, [Parameter(Mandatory)][string]$NetworkingMode,
        [bool]$HostAddressLoopback = $true)
    $mirrored = ($NetworkingMode -ieq 'mirrored')
    $out = New-Object System.Collections.Generic.List[string]
    $inside = $false; $placed = $false
    foreach ($line in @($Lines)) {
        if ($line -match '^\s*\[\s*experimental\s*\]\s*(?:[#;].*)?$') {
            $inside = $true; $out.Add($line)
            if ($mirrored -and -not $placed) { $out.Add('hostAddressLoopback=' + $HostAddressLoopback.ToString().ToLowerInvariant()); $placed = $true }
            continue
        }
        if ($line -match '^\s*\[') { $inside = $false }
        if ($inside -and $line -match '^\s*hostAddressLoopback\s*=') { continue }
        $out.Add($line)
    }
    if ($mirrored -and -not $placed) {
        $out.Add('[experimental]')
        $out.Add('hostAddressLoopback=' + $HostAddressLoopback.ToString().ToLowerInvariant())
    }
    return , $out.ToArray()
}

function Resolve-MiosLoginCredential {
    # Related auth keys are resolved within each layer before the next layer.
    # A missing credential is an error, never a built-in account password.
    foreach ($layer in @(Resolve-MiosTomlLayers)) {
        $hash = [string](Get-MiosTomlValue -Section 'auth' -Key 'password_hash' -Default '' -SourcePath $layer.Path)
        if ($hash) {
            if ($hash -notmatch '^\$6\$(?:rounds=[1-9][0-9]*\$)?[./A-Za-z0-9]{1,16}\$[./A-Za-z0-9]{86}$') {
                throw 'MiOS SSOT: auth.password_hash must be a sha512-crypt value.'
            }
            return @{ Hash = $hash; Plain = '' }
        }
        foreach ($key in @(@{ Section = 'auth'; Key = 'password' }, @{ Section = 'identity'; Key = 'default_password' })) {
            $plain = [string](Get-MiosTomlValue -Section $key.Section -Key $key.Key -Default '' -SourcePath $layer.Path)
            if ($plain) {
                if ($plain -match '[\x00-\x1F\x7F]') {
                    throw ('MiOS SSOT: {0}.{1} contains refused control characters.' -f $key.Section, $key.Key)
                }
                return @{ Hash = ''; Plain = $plain }
            }
        }
    }
    throw 'MiOS SSOT: no login credential in any mios.toml layer; set identity.default_password or auth.password_hash in the operator configuration.'
}

$script:MiosInstCols = Get-MiosTomlValue -Section 'terminal.install' -Key 'cols' -Default 80
$script:MiosInstRows = Get-MiosTomlValue -Section 'terminal.install' -Key 'rows' -Default 40
$script:MiosCols    = $script:MiosInstCols
$script:MiosRows    = $script:MiosInstRows
$script:MiosScroll  = Get-MiosTomlValue -Section 'terminal' -Key 'scrollback_rows' -Default 9000
$script:MiosAppCols = Get-MiosTomlValue -Section 'terminal' -Key 'cols' -Default 80
$script:MiosAppRows = Get-MiosTomlValue -Section 'terminal' -Key 'rows' -Default 20

$_resizeBefore = try { "$([Console]::WindowWidth)x$([Console]::WindowHeight) buf=$([Console]::BufferWidth)x$([Console]::BufferHeight)" } catch { 'unknown' }
$_resizeAfter  = 'unchanged'
$_resizeErr    = $null
try {
    $_curW = [Console]::WindowWidth
    if ($_curW -gt $script:MiosCols) {
        # Shrink window first (buffer can't be < window), then buffer.
        [Console]::SetWindowSize($script:MiosCols, $script:MiosRows)
        [Console]::SetBufferSize($script:MiosCols, $script:MiosScroll)
    } else {
        # Enlarge buffer first (window can't be > buffer), then window.
        [Console]::SetBufferSize($script:MiosCols, $script:MiosScroll)
        [Console]::SetWindowSize($script:MiosCols, $script:MiosRows)
    }
    $_resizeAfter = "$([Console]::WindowWidth)x$([Console]::WindowHeight) buf=$([Console]::BufferWidth)x$([Console]::BufferHeight)"
} catch {
    $_resizeErr = $_.Exception.Message
}
# Log to a deferred-flush variable; written to the unified log once the log
# file path is known (Write-Log isn't defined this early in load).
$script:_PendingResizeLog = "console resize: before=$_resizeBefore after=$_resizeAfter err=$_resizeErr"

$script:_PendingResizeLog += " center-skip=amsi-bait-removed"

# $BootstrapOnly is driven by the script parameter [switch]$BootstrapOnly (default $false).
# Explicit switches (-FullBuild, -DeployPipeline, -BuildOnly) guarantee $BootstrapOnly is $false.
if ($FullBuild -or $DeployPipeline -or $BuildOnly) {
    $BootstrapOnly = $false
}
$script:BootstrapOnly = [bool]$BootstrapOnly

# Acknowledgment banner. Inlined (script is irm-piped). Respects
# $env:MIOS_AGREEMENT_BANNER=quiet for unattended runs.
if ($env:MIOS_AGREEMENT_BANNER -notin @('quiet','silent','off','0','false','FALSE')) {
    [Console]::Error.WriteLine(@"
[mios] By invoking build-mios.ps1 you acknowledge AGREEMENTS.md
       (Apache-2.0 main + bundled-component licenses in LICENSES.md +
        attribution in usr/share/doc/mios/reference/credits.md). 'MiOS' is a research project
       (pronounced 'MyOS'; generative, seed-script-derived).
"@)
}

$script:IsAdmin = $false
try {
    $script:IsAdmin = ([Security.Principal.WindowsPrincipal]::new(
        [Security.Principal.WindowsIdentity]::GetCurrent()
    )).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
} catch { $script:IsAdmin = $false }

$MiosScope = if ($script:IsAdmin) { "AllUsers" } else { "CurrentUser" }

$MiosRepoUrl    = Get-MiosTomlValue -Section 'bootstrap' -Key 'mios_repo'       -Default 'https://github.com/mios-dev/MiOS.git'
$MiosBootstrapUrl = Get-MiosTomlValue -Section 'bootstrap' -Key 'bootstrap_repo' -Default 'https://github.com/mios-dev/mios-bootstrap.git'
$MiosRef          = Get-MiosTomlValue -Section 'bootstrap' -Key 'mios_ref'       -Default 'main'
$MiosBootstrapRef = Get-MiosTomlValue -Section 'bootstrap' -Key 'bootstrap_ref' -Default 'main'
# Raw-content tree bases + registry owner DERIVED from the repo URLs above so
# every download/login site sources the owner/name from one SSOT place
# (github.com host -> raw.githubusercontent.com, drop .git, append the ref).
$MiosRawBase      = (($MiosRepoUrl      -replace '^https://github\.com/', 'https://raw.githubusercontent.com/' -replace '\.git$', '') + "/$MiosRef")
$MiosBootstrapRaw = (($MiosBootstrapUrl -replace '^https://github\.com/', 'https://raw.githubusercontent.com/' -replace '\.git$', '') + "/$MiosBootstrapRef")
$MiosRepoOwner    = (($MiosRepoUrl -replace '^https://github\.com/', '') -split '/')[0]   # ghcr.io / GitHub owner namespace
# Release number: VERSION beside this script, else $MiosRawBase/VERSION (irm | iex
# has no PSScriptRoot), else [meta].mios_version, else 'unknown'. Never a literal.
$_v = ''
foreach ($_vroot in @($PSScriptRoot, $MiosRawBase)) {
    if ($_v -or -not $_vroot) { continue }
    try { $_v = if ($_vroot -match '^[A-Za-z]:|^[\\/]') { [IO.File]::ReadAllText((Join-Path $_vroot 'VERSION')) } else { [string](Invoke-WebRequest -Uri "$_vroot/VERSION" -UseBasicParsing -TimeoutSec 15 -ErrorAction Stop).Content } } catch { $_v = '' }
    $_v = ([string]$_v).Trim(); if ($_v -notmatch '^v?\d+(\.\d+)+') { $_v = '' }
}
if (-not $_v) { $_v = Get-MiosTomlValue -Section 'meta' -Key 'mios_version' -Default '' }
if (-not $_v) { $_v = 'unknown' }
$MiosVersion    = if ($_v -match '^v') { $_v } else { "v$_v" }
# Podman machine name. Backed by WSL distro `podman-MiOS-DEV` once `podman
# machine init` runs. Locked per memory feedback_mios_distro_name_locked.md
# (renaming breaks podman's distro discovery), so the TOML key carries
# vendor default 'MiOS-DEV' and operators rarely override.
$DevDistro      = Get-MiosTomlValue -Section 'bootstrap' -Key 'dev_distro'     -Default 'MiOS-DEV'
$BuilderDistro    = $DevDistro
$LegacyDevName    = "MiOS-BUILDER"
$MiosWslDistro    = "MiOS"
$LegacyDistro     = "podman-machine-default"
$MachineImage = $env:MIOS_MACHINE_IMAGE
if ($MachineImage -and $MachineImage -notmatch '^(docker|https?|file)://' -and $MachineImage -match '^[a-z0-9.-]+\.[a-z]{2,}/') {
    # Operator passed a bare OCI ref via env -- auto-prefix `docker://`.
    $MachineImage = "docker://$MachineImage"
}

if ($script:IsAdmin) {
    # AllUsers (machine-wide native Windows app layout). Top-level
    # C:\MiOS as requested -- treats MiOS as a first-class Windows
    # application rather than a hidden Program Files entry.
    $MiosInstallDir   = Join-Path ${env:SystemDrive} "MiOS"             # C:\MiOS
    $MiosProgramData  = Join-Path ${env:ProgramData}  "MiOS"            # C:\ProgramData\MiOS
    $MiosRepoDir      = Join-Path ${env:SystemDrive} "MiOS"             # C:\MiOS (sub-repo nested at root)
    $MiosBootstrapShadow = Join-Path ${env:SystemDrive} 'mios-bootstrap' # C:\mios-bootstrap (sub-repo nested at root)
    $MiosBinDir       = Join-Path $MiosInstallDir   "bin"               # entry-point scripts + oh-my-posh
    $MiosShareDir     = Join-Path $MiosInstallDir   "share"             # mios-bootstrap etc/usr trees
    $MiosIconsDir     = Join-Path $MiosInstallDir   "icons"             # per-verb .ico files
    $MiosThemesDir    = Join-Path $MiosInstallDir   "themes"            # mios.omp.json + future themes
    $MiosFontsDir     = Join-Path $MiosInstallDir   "fonts"             # local copy of installed fonts
    $MiosDistroDir    = Join-Path $MiosProgramData  "distros"           # multi-GB WSL2 artifacts
    $MiosImagesDir    = Join-Path $MiosProgramData  "images"            # qcow2 / vhdx / iso outputs
    $MiosMachineCfg   = Join-Path $MiosProgramData  "config"            # global non-secret install.env
    $StartMenuDir     = Join-Path ${env:ProgramData} "Microsoft\Windows\Start Menu\Programs\MiOS"
    $UninstallRegKey  = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\MiOS"
} else {
    # CurrentUser fallback (no write access to C:\). Mirrors the admin
    # layout under %LOCALAPPDATA%\MiOS so paths inside the install
    # root stay relative-stable (bin/, icons/, themes/, ...).
    $MiosInstallDir   = Join-Path ${env:LOCALAPPDATA} "MiOS"
    $MiosProgramData  = Join-Path $MiosInstallDir    "machine-state"
    $MiosRepoDir      = Join-Path $MiosInstallDir    "repo"
    $MiosBootstrapShadow = Join-Path $MiosRepoDir    'mios-bootstrap'
    $MiosBinDir       = Join-Path $MiosInstallDir    "bin"
    $MiosShareDir     = Join-Path $MiosInstallDir    "share"
    $MiosIconsDir     = Join-Path $MiosInstallDir    "icons"
    $MiosThemesDir    = Join-Path $MiosInstallDir    "themes"
    $MiosFontsDir     = Join-Path $MiosInstallDir    "fonts"
    $MiosDistroDir    = Join-Path $MiosInstallDir    "distros"
    $MiosImagesDir    = Join-Path $MiosInstallDir    "images"
    $MiosMachineCfg   = Join-Path $MiosInstallDir    "config"
    $StartMenuDir     = Join-Path ${env:APPDATA}     "Microsoft\Windows\Start Menu\Programs\MiOS"
    $UninstallRegKey  = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MiOS"
}

$script:MiosInstallDir     = $MiosInstallDir
$script:MiosProgramData    = $MiosProgramData
$script:MiosRepoDir        = $MiosRepoDir
$script:MiosNativeCatalogInstalled = $false   # set once Phase 3 has built the native catalog in this process
$script:MiosBootstrapShadow = $MiosBootstrapShadow
$script:MiosBinDir         = $MiosBinDir
$script:MiosShareDir       = $MiosShareDir
$script:MiosIconsDir       = $MiosIconsDir
$script:MiosThemesDir      = $MiosThemesDir
$script:MiosFontsDir       = $MiosFontsDir
$script:MiosDistroDir      = $MiosDistroDir
$script:MiosImagesDir      = $MiosImagesDir
$script:MiosMachineCfg     = $MiosMachineCfg

$_miosDataLetter = if ($env:MIOS_DATA_DISK_LETTER) { $env:MIOS_DATA_DISK_LETTER } else { $null }
if ($_miosDataLetter -and $_miosDataLetter -ne (${env:SystemDrive}.TrimEnd(':'))) {
    try {
        $_miosVol = Get-Volume -DriveLetter $_miosDataLetter -ErrorAction SilentlyContinue
        if ($_miosVol -and $_miosVol.FileSystemLabel -eq 'MIOS-DEV') {
            $_miosNewRoot = Join-Path "${_miosDataLetter}:\" 'MiOS'
            if (-not (Test-Path $_miosNewRoot)) { New-Item -ItemType Directory -Path $_miosNewRoot -Force | Out-Null }
            # Update-MiosInstallPaths is defined below; do an inline
            # equivalent here so the redirect lands BEFORE Phase 0 runs.
            $script:MiosInstallDir      = $_miosNewRoot
            $script:MiosBinDir          = Join-Path $_miosNewRoot 'bin'
            $script:MiosShareDir        = Join-Path $_miosNewRoot 'share'
            $script:MiosIconsDir        = Join-Path $_miosNewRoot 'icons'
            $script:MiosThemesDir       = Join-Path $_miosNewRoot 'themes'
            $script:MiosFontsDir        = Join-Path $_miosNewRoot 'fonts'
            $script:MiosProgramData     = Join-Path $_miosNewRoot 'machine-state'
            $script:MiosDistroDir       = Join-Path $script:MiosProgramData 'distros'
            $script:MiosImagesDir       = Join-Path $script:MiosProgramData 'images'
            $script:MiosMachineCfg      = Join-Path $script:MiosProgramData 'config'
            $script:MiosRepoDir         = "${_miosDataLetter}:\"
            $script:MiosBootstrapShadow = Join-Path $_miosNewRoot 'bootstrap-shadow'
            # Mirror the locals so any later code that still reads $MiosInstallDir
            # (without $script: prefix) gets the same redirect.
            $MiosInstallDir      = $script:MiosInstallDir
            $MiosBinDir          = $script:MiosBinDir
            $MiosShareDir        = $script:MiosShareDir
            $MiosIconsDir        = $script:MiosIconsDir
            $MiosThemesDir       = $script:MiosThemesDir
            $MiosFontsDir        = $script:MiosFontsDir
            $MiosProgramData     = $script:MiosProgramData
            $MiosDistroDir       = $script:MiosDistroDir
            $MiosImagesDir       = $script:MiosImagesDir
            $MiosMachineCfg      = $script:MiosMachineCfg
            $MiosRepoDir         = $script:MiosRepoDir
            $MiosBootstrapShadow = $script:MiosBootstrapShadow
            Write-Host "  [+] Explicit MIOS_DATA_DISK_LETTER $_miosDataLetter detected -- install paths redirected to ${_miosDataLetter}:\" -ForegroundColor Green
        }
    } catch {}
}

$MiosDataDir      = if ($script:MiosInstallDir) { $script:MiosInstallDir } else { Join-Path ${env:SystemDrive} 'MiOS' }
$MiosLogDir       = Join-Path $MiosDataDir 'logs'
$MiosConfigDir    = Join-Path $MiosDataDir 'config'   # was %APPDATA%\MiOS
# Make the log dir bulletproof: ensure it exists the moment it's derived
# (well before $LogFile is first written by [IO.File]::AppendAllText), so a
# non-admin run never trips over a missing root.
$null = New-Item -ItemType Directory -Path $MiosLogDir -Force -ErrorAction SilentlyContinue

function Resolve-MiosInstallRoot {
    param([string]$Default = $script:MiosInstallDir)
    if ($env:MIOS_DATA_DISK_LETTER -and $env:MIOS_DATA_DISK_LETTER -ne (${env:SystemDrive}.TrimEnd(':'))) {
        $letter = $env:MIOS_DATA_DISK_LETTER
        $vol = Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue
        if ($vol -and $vol.FileSystemLabel -eq 'MIOS-DEV') {
            return Join-Path "${letter}:\" 'MiOS'
        }
    }
    return $Default
}

function Update-MiosInstallPaths {
    param([Parameter(Mandatory)] [string] $NewRoot)
    $script:MiosInstallDir  = $NewRoot
    $script:MiosBinDir      = Join-Path $NewRoot 'bin'
    $script:MiosShareDir    = Join-Path $NewRoot 'share'
    $script:MiosIconsDir    = Join-Path $NewRoot 'icons'
    $script:MiosThemesDir   = Join-Path $NewRoot 'themes'
    $script:MiosFontsDir    = Join-Path $NewRoot 'fonts'
    # State + artifacts also move onto the data disk.
    $script:MiosProgramData = Join-Path $NewRoot 'machine-state'
    # MiosRepoDir = data-disk root (M:\) when we're running on the
    # MIOS-DEV partition; legacy NewRoot\repo otherwise. Both repos
    # overlay to this path; mios.git's .git lives here, mios-bootstrap.git's
    # .git lives in $MiosBootstrapShadow.
    $_qualifier = (Split-Path $NewRoot -Qualifier)         # 'M:'
    $_drive     = if ($_qualifier) { "$_qualifier\" } else { $null }   # 'M:\'
    $_onDataDisk = $false
    if ($_drive) {
        try {
            $_vol = Get-Volume -DriveLetter $_qualifier.TrimEnd(':') -ErrorAction SilentlyContinue
            if ($_vol -and $_vol.FileSystemLabel -eq 'MIOS-DEV') {
                $_onDataDisk = $true
            }
        } catch {}
    }
    if ($_onDataDisk) {
        $script:MiosRepoDir         = $_drive                                  # 'M:\'
        $script:MiosBootstrapShadow = Join-Path $NewRoot 'bootstrap-shadow'    # 'M:\MiOS\bootstrap-shadow'
    } else {
        $script:MiosRepoDir         = $NewRoot
        $script:MiosBootstrapShadow = Join-Path (Split-Path $NewRoot -Parent) 'mios-bootstrap'
    }
    $script:MiosDistroDir   = Join-Path $NewRoot 'distros'
    $script:MiosImagesDir   = Join-Path $NewRoot 'images'
    $script:MiosMachineCfg  = Join-Path $NewRoot 'config'
    $script:MiosLogDir      = Join-Path $NewRoot 'logs'
    # NOTE: $LogFile (the unified install log opened at script init)
    # stays on its boot-time path because file handles are already
    # open. Long-term logs from CLI verbs (mios-pull, mios-update,
    # etc.) write to the redirected $MiosLogDir.
}

function Invoke-MigrateLegacyInstallRoot {
    param([string]$LegacyRoot)
    if (-not $LegacyRoot) { return }
    if ($LegacyRoot -ieq $script:MiosInstallDir) { return }
    if (-not (Test-Path $LegacyRoot)) { return }

    # Default no-op. The MIOS_SKIP_LEGACY_MIGRATE alias remains
    # recognized for backward compat; it's now redundant.
    if ($env:MIOS_FORCE_LEGACY_MIGRATE -notin @('1','true','TRUE','yes')) {
        Log-Ok "Legacy migration is no-op by default. C:\\MiOS (dev working tree) and M:\\MiOS\\ (bootstrap install root) coexist; neither overwrites the other. Set MIOS_FORCE_LEGACY_MIGRATE=1 only for explicit cleanup of stale plain-dir leftovers."
        return
    }

    # -- Force path: explicit operator opt-in for cleanup of stale dirs --
    # Refuses to operate on git working trees -- those are sacrosanct.
    if (Test-Path (Join-Path $LegacyRoot '.git')) {
        Log-Warn "$LegacyRoot is a git working tree. Migration refuses to /MOVE git working trees (use a manual git remote workflow instead). Aborting even with MIOS_FORCE_LEGACY_MIGRATE=1."
        return
    }

    Log-Warn "MIOS_FORCE_LEGACY_MIGRATE=1 -- proceeding with destructive robocopy /MOVE from $LegacyRoot to $($script:MiosInstallDir) (non-git leftover dirs only)"
    Set-Step "Migrating legacy install $LegacyRoot -> $($script:MiosInstallDir) ..."
    $InstallDir = $script:MiosInstallDir
    if (-not (Test-Path $InstallDir)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }

    $rcArgs = @(
        $LegacyRoot, $InstallDir,
        '/MOVE',           # delete source files after copy
        '/E',              # include all subdirs incl. empty
        '/XO', '/XN', '/XC', # skip if dest exists (older / newer / same-size-different)
        '/NFL', '/NDL', '/NJH', '/NJS',  # quiet output
        '/R:1', '/W:1'     # 1 retry, 1s wait
    )
    & robocopy.exe @rcArgs 2>&1 | ForEach-Object { Write-Log "migrate: $_" }
    $rc = $LASTEXITCODE
    if ($rc -ge 8) {
        Log-Warn "robocopy returned $rc on legacy migration (>= 8 = real error). Some files may remain at $LegacyRoot."
    }

    if (Test-Path $LegacyRoot) {
        $remaining = @(Get-ChildItem -Path $LegacyRoot -Recurse -Force -File -ErrorAction SilentlyContinue)
        if ($remaining.Count -eq 0) {
            try {
                Remove-Item $LegacyRoot -Recurse -Force -ErrorAction SilentlyContinue
                Log-Ok "Migrated and removed legacy install root: $LegacyRoot"
            } catch {
                Log-Warn "Could not remove now-empty $LegacyRoot : $_"
            }
        } else {
            Log-Warn "Migration kept $($remaining.Count) file(s) at $LegacyRoot (already-present at destination); review manually."
        }
    } else {
        Log-Ok "Legacy install root $LegacyRoot fully migrated"
    }
}


function Test-DashboardCanRedraw {
    try {
        if ([Console]::IsOutputRedirected) { return $false }
        $origTop  = [Console]::CursorTop
        $origLeft = [Console]::CursorLeft
        # Move to col 0 of the SAME row -- a no-op if positioning works,
        # detectable as a failure if it doesn't.
        [Console]::SetCursorPosition(0, $origTop)
        $afterLeft = [Console]::CursorLeft
        # Restore.
        [Console]::SetCursorPosition($origLeft, $origTop)
        return ($afterLeft -eq 0)
    } catch { return $false }
}

function Try-ResizeConsole {
    # Best-effort: set the host window to ~100x40 (slightly larger than
    # the 80-col dashboard frame so there's breathing room for log
    # spillover). Silently skipped if the host doesn't allow resize
    # (e.g. embedded terminals, SSH sessions, fixed-size kiosks).
    param([int]$Cols = 100, [int]$Rows = 40)
    try {
        $sz  = New-Object Management.Automation.Host.Size $Cols, $Rows
        $buf = New-Object Management.Automation.Host.Size $Cols, 3000
        # BufferSize must be >= WindowSize on both axes; set buf first.
        $Host.UI.RawUI.BufferSize = $buf
        $Host.UI.RawUI.WindowSize = $sz
    } catch {
        # Some hosts throw "WindowSize cannot exceed BufferSize" if
        # buffer wasn't accepted. Try the inverse order as a fallback.
        try {
            $Host.UI.RawUI.WindowSize = New-Object Management.Automation.Host.Size $Cols, $Rows
        } catch {}
    }
}

$null = New-Item -ItemType Directory -Path $MiosLogDir -Force -ErrorAction SilentlyContinue
$LogStamp       = [datetime]::Now.ToString("yyyyMMdd-HHmmss")
$LogFile        = Join-Path $MiosLogDir "mios-install-$LogStamp.log"
$BuildDetailLog = Join-Path $MiosLogDir "mios-build-$LogStamp.log"
[Environment]::SetEnvironmentVariable("MIOS_UNIFIED_LOG", $LogFile)
[Environment]::SetEnvironmentVariable("MIOS_BUILD_LOG",   $BuildDetailLog)

# Initialize the unified log with a session header so post-mortem readers
# can identify the run boundary the same way Start-Transcript used to.
try {
    $scriptCommit = "(unknown)"
    try {
        $scriptDir = if ($PSCommandPath) { Split-Path $PSCommandPath -Parent }
                     elseif ($MyInvocation.MyCommand.Path) { Split-Path $MyInvocation.MyCommand.Path -Parent }
                     else { $null }
        if ($scriptDir -and (Test-Path (Join-Path $scriptDir '.git'))) {
            $sha = & git -C $scriptDir rev-parse --short HEAD 2>$null
            if ($LASTEXITCODE -eq 0 -and $sha) { $scriptCommit = "$sha" }
        }
    } catch {}
    $script:BuildMiosCommit = $scriptCommit
    [System.IO.File]::AppendAllText(
        $LogFile,
        ("=" * 78 + "`n" +
         "MiOS install session  start=$LogStamp  pid=$PID  user=$env:USERNAME  host=$env:COMPUTERNAME`n" +
         "                     build-mios.ps1 commit=$scriptCommit  version=$MiosVersion`n" +
         "=" * 78 + "`n"),
        [Text.Encoding]::UTF8)
    # Flush the deferred console-resize diagnostic captured at line ~70
    # (before $LogFile was known, before Write-Log existed). This makes
    # it visible in the unified log so we can tell post-mortem whether
    # the SetWindowSize(80,30) call actually took.
    if ($script:_PendingResizeLog) {
        [System.IO.File]::AppendAllText(
            $LogFile,
            ("[" + (Get-Date -Format 'HH:mm:ss.fff') + "][INFO] " + $script:_PendingResizeLog + "`n"),
            [Text.Encoding]::UTF8)
    }
} catch {}

# Dashboard mode is set after $script:DashRow is captured below in MAIN
# (initial render + Test-DashboardCanRedraw probe). Default to 'log'
# so any pre-MAIN Write-Log calls don't try to render-over a frame
# that doesn't exist yet.
$script:DashboardMode = 'log'

function Write-Log {
    param([string]$M, [string]$L = "INFO")
    $ts = [datetime]::Now.ToString("HH:mm:ss.fff")
    $line = "[$ts][$L] $M"
    # Append to the unified log directly. No transcript -> dashboard
    # frames cannot leak in. This is THE single canonical counting
    # system for the run; every event flows through here.
    try { [System.IO.File]::AppendAllText($LogFile, ($line + "`n"), [Text.Encoding]::UTF8) } catch {}
    if ($L -in @('WARN','ERROR')) {
        $color = if ($L -eq 'ERROR') { 'Red' } else { 'Yellow' }
        Write-Host $line -ForegroundColor $color
    }
    if ($L -eq "ERROR") { $script:ErrCount++ }
    if ($L -eq "WARN")  { $script:WarnCount++ }
}

function Start-MiosBuildMonitor {
    if ($env:MIOS_NO_MONITOR -in @('1','true','yes','on') -or
        $env:MIOS_HEADLESS -in @('1','true','yes','on')) { return }
    $bin = (Get-MiosInstalledLayout).NativeBin
    # Both arrive with the same native install. The first install has neither yet: it goes on without a monitor.
    $missing = @('mios-mon.exe', 'mios-launch.exe') | ForEach-Object { Join-Path $bin $_ } |
        Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
    if ($missing) {
        if ($script:MiosMonitorNoted) { return }
        $script:MiosMonitorNoted = $true
        $log = @($env:MIOS_BUILD_LOG, $env:MIOS_UNIFIED_LOG) | Where-Object { $_ } | Select-Object -First 1
        $where = if ($log) { " The build log is $log." } else { '' }
        Write-Warning "MiOS monitor is not installed yet ($missing).$where"
        return
    }
    # The launcher resolves the layered SSOT, opens the window and prints its own errors. Never wait for it:
    # -Wait would also wait for the window it opened.
    try { Start-Process -FilePath (Join-Path $bin 'mios-launch.exe') -ArgumentList '--build-monitor' -ErrorAction Stop }
    catch { Write-Warning "MiOS monitor did not start: $($_.Exception.Message)" }
}


Start-MiosBuildMonitor

function Initialize-MiosGlobals {
    $script:MiosFrameW     = [int](Get-MiosTomlValue -Section 'terminal' -Key 'frame_width'     -Default 80)
    $script:MiosFrameH     = [int](Get-MiosTomlValue -Section 'terminal' -Key 'frame_height'    -Default 19)
    $script:MiosRightMgn   = [int](Get-MiosTomlValue -Section 'terminal' -Key 'right_margin'    -Default 0)
    if ($script:MiosFrameW   -lt 20) { $script:MiosFrameW   = 79 }
    if ($script:MiosFrameH   -lt 5)  { $script:MiosFrameH   = 19 }
    if ($script:MiosRightMgn -lt 0)  { $script:MiosRightMgn = 1  }
    # -- [theme.font] -- font + cell metrics ------------------
    $script:MiosFontFamily = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'family'      -Default 'GeistMono Nerd Font Mono')
    $script:MiosFontSize   = [int]   (Get-MiosTomlValue -Section 'theme.font' -Key 'size'        -Default 12)
    $script:MiosFontWeight = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'weight'      -Default 'normal')
    $script:MiosCellW      = [int]   (Get-MiosTomlValue -Section 'theme.font' -Key 'cell_w_px'   -Default 10)
    $script:MiosCellH      = [int]   (Get-MiosTomlValue -Section 'theme.font' -Key 'cell_h_px'   -Default 20)
    $script:MiosChromeW    = [int]   (Get-MiosTomlValue -Section 'theme.font' -Key 'chrome_w_px' -Default 20)
    $script:MiosChromeH    = [int]   (Get-MiosTomlValue -Section 'theme.font' -Key 'chrome_h_px' -Default 12)
    # -- [theme.terminal] -- WT profile names -----------------
    $script:MiosSchemeName     = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'scheme_name'         -Default 'MiOS')
    $script:MiosProfileName    = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'profile_name'        -Default 'MiOS-WIN')
    $script:MiosDevProfileName = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'dev_profile_name'    -Default 'MiOS-DEV')
    $script:MiosHubTargetProf  = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'hub_target_profile'  -Default 'MiOS-DEV')
    $script:MiosSummonKeys     = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'summon_keys'         -Default 'win+space')
    $script:MiosSummonWindow   = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'summon_window_name'  -Default 'MiOS-DEV')
    # -- [apps] -- shortcut / AumID names ---------------------
    $script:MiosAumid          = [string](Get-MiosTomlValue -Section 'apps' -Key 'aumid'             -Default 'MiOS.Workstation')
    $script:MiosStartMenuFold  = [string](Get-MiosTomlValue -Section 'apps' -Key 'start_menu_folder' -Default 'MiOS')
    $script:MiosHubLnkName     = [string](Get-MiosTomlValue -Section 'apps' -Key 'hub_shortcut_name' -Default 'MiOS')
    # -- [branding] -- taglines + dashboard frame chars -------
    $script:MiosTagline        = [string](Get-MiosTomlValue -Section 'branding' -Key 'tagline'      -Default 'My Personal Operating System')
    $script:MiosTaglineLong    = [string](Get-MiosTomlValue -Section 'branding' -Key 'tagline_long' -Default 'My Personal Operating System  --  Immutable Fedora AI Workstation')
    $script:MiosTaglineApp     = [string](Get-MiosTomlValue -Section 'branding' -Key 'tagline_app'  -Default $script:MiosTagline)
    $script:MiosFrameChars     = [string](Get-MiosTomlValue -Section 'branding.dashboard' -Key 'frame_chars' -Default "$([char]0x256D)$([char]0x2500)$([char]0x256E)$([char]0x2502)$([char]0x2570)$([char]0x256F)")
    if ($script:MiosFrameChars.Length -lt 6) { $script:MiosFrameChars = "$([char]0x256D)$([char]0x2500)$([char]0x256E)$([char]0x2502)$([char]0x2570)$([char]0x256F)" }
}
Initialize-MiosGlobals

# UNIFIED width formula -- ONE function used by every framed surface
# in build-mios.ps1 (load-time + post-resize Show-Dashboard +
# install-complete banner) AND Show-MiosDashboard (Get-MiOS.ps1) AND
# mios-dashboard.sh (Linux).  WIDTH = min(WindowWidth - right_margin,
# frame_width) sourced from the [terminal] section loaded above.
function Get-MiosFrameWidth {
    $width = 80
    try {
        if ([Console]::WindowWidth -gt 0) {
            $width = [Console]::WindowWidth
        }
    } catch {}
    [math]::Max(60, [math]::Min(($width - $script:MiosRightMgn), $script:MiosFrameW))
}
$script:DW = Get-MiosFrameWidth
$_phaseFallbackBootstrap = @(
    "Hardware + Prerequisites",
    "Detecting environment",
    "Directories and repos",
    "MiOS-DEV distro",
    "WSL2 configuration",
    "App registration"
)
$_phaseFallbackFull = @(
    "Hardware + Prerequisites",
    "Detecting environment",
    "Directories and repos",
    "MiOS-DEV distro",
    "WSL2 configuration",
    "Verifying build context",
    "Identity",
    "Writing identity",
    "App registration",
    "Building OCI image",
    "Exporting WSL2 image",
    "Registering 'MiOS' WSL2",
    "Building disk images",
    "Deploying Hyper-V VM"
)
$_phaseSection = if ($BootstrapOnly) { 'install_phases.bootstrap' } else { 'install_phases.full' }
$_phaseFallback = if ($BootstrapOnly) { $_phaseFallbackBootstrap } else { $_phaseFallbackFull }
$script:PhaseNames = @(Get-MiosTomlValue -Section $_phaseSection -Key 'names' -Default $_phaseFallback)
if (-not $script:PhaseNames -or $script:PhaseNames.Count -eq 0) { $script:PhaseNames = $_phaseFallback }
# AppRegPhaseId is the 0-based index of "App registration" within the
# active PhaseNames array. Resolved by name search so reordering doesn't
# break the post-phase-N callers.
$script:AppRegPhaseId = [array]::IndexOf([string[]]$script:PhaseNames, 'App registration')
if ($script:AppRegPhaseId -lt 0) {
    $script:AppRegPhaseId = if ($BootstrapOnly) { 5 } else { 8 }
}
$script:TotalPhases = $script:PhaseNames.Count
# PhStat size tracks the active PhaseNames so the dashboard's status
# row never indexes past the array. 0=pending, 1=running, 2=ok,
# 3=warn, 4=fail (see Set-Step / End-Phase).
$script:PhStat = @(0) * $script:TotalPhases
$script:PhStart       = @{}
$script:PhEnd         = @{}
$script:CurPhase      = -1
$script:CurStep       = "Starting..."
$script:ErrCount      = 0
$script:WarnCount     = 0
$script:ScriptStart   = [datetime]::Now
$script:DashRow       = 0
$script:DashHeight    = 0
$script:DashLastHeight = 0
$script:DashLastWidth = 0
$script:FinalRc       = 0
$script:BuildSubTotal = if ($BootstrapOnly) { 0 } else { 48 }
$script:BuildSubDone  = 0
$script:BuildSubStep  = ""
$script:GhcrToken     = ""
# Live build tracking -- updated each loop tick; shown in debug row
$script:DebugLine     = ""
$script:LineCount     = 0
$script:HWInfo        = ""   # set after Get-Hardware; shown in dashboard info row
$script:IdentInfo     = ""   # set after phase 6 identity; User/Host/Base/Model row
# Shared state between main thread and background spinner runspace.
# SpinnerRow = -1 means unknown (spinner write suppressed until first render).
$script:DashSync = [hashtable]::Synchronized(@{
    Running    = $true
    Rendering  = $false   # set by the main thread around Show-Dashboard's
                          # buffer writes so the background heartbeat skips
                          # its spinner stamp during render -- prevents the
                          # spinner from bleeding into separator rows when
                          # the row count changes between renders.
    SpinnerRow = -1
    SpinnerCol = 2        # "| X" -- spinner is the first char inside the row body
})
$script:BgPs = $null
$script:BgRs = $null

# -- Dashboard functions -------------------------------------------------------
function fmtSpan([timespan]$s) {
    if ($s.TotalHours -ge 1) { return "{0}:{1:D2}:{2:D2}" -f [int]$s.TotalHours,$s.Minutes,$s.Seconds }
    return "{0:D2}:{1:D2}" -f [int]$s.TotalMinutes,$s.Seconds
}

function Update-BuildSubPhase([string]$line) {
    # Strip BuildKit "#N 0.123 " prefix
    $stripped = ($line -replace '^\s*#\d+\s+[\d.]+\s+', '').TrimStart()
    $script:LineCount++

    if ($stripped -match '\+-\s*STEP\s+(\d+)/(\d+)\s*:\s*(\S+)') {
        # Step start marker: "+- STEP NN/TT : scriptname.sh"
        $script:BuildSubTotal = [int]$Matches[2]
        $script:BuildSubStep  = $Matches[3] -replace '\.sh$', ''
        $script:BuildSubDone  = [math]::Max(0, [int]$Matches[1] - 1)
        $script:CurStep       = "Step $($Matches[1])/$($Matches[2]) -- $($script:BuildSubStep)"
        $script:DebugLine     = $stripped
    } elseif ($stripped -match '\+--\s+\[') {
        # Step end marker
        $script:BuildSubDone = [math]::Min($script:BuildSubDone + 1, $script:BuildSubTotal)
        $script:DebugLine    = $stripped
    } elseif (-not [string]::IsNullOrWhiteSpace($stripped)) {
        $c = ($stripped -replace '\s+', ' ').Trim()
        if ($c.Length -gt 120) { $c = $c.Substring(0, 117) + '...' }
        $script:CurStep   = $c
        $script:DebugLine = $c
    }
}

function Show-Dashboard {
    param([switch]$Force)
    # Linear-log mode: SetCursorPosition is a no-op or the host doesn't
    # support repaint -- attempting to render the framed dashboard just
    # stacks frames downward forever (one per Set-Step / phase tick).
    # Bail entirely; Start-Phase / End-Phase / Set-Step emit their own
    # one-line log messages in this mode (see those functions below).
    if ($script:DashboardMode -eq 'log') { return }

    if (-not $Force) {
        $nowMs = [Environment]::TickCount
        if ($script:DashLastRenderMs -and ($nowMs - $script:DashLastRenderMs) -lt 100) {
            return
        }
        $script:DashLastRenderMs = $nowMs
    } else {
        $script:DashLastRenderMs = [Environment]::TickCount
    }
    try {
    $winW = try { [Console]::WindowWidth  } catch { 80 }
    $bufW = try { [Console]::BufferWidth  } catch { $winW }
    $bufH = try { [Console]::BufferHeight } catch { 9999 }
    $winW = [math]::Min($winW, [math]::Min($bufW, 80))
    $w    = [math]::Max(40, [math]::Min(80, $winW - 1))
    $in = $w - 4   # inner content width: "| " + content + " |"
    # Box-drawing frame chars to match the MiOS terminal's
    # Show-MiosDashboard styling (oh-my-posh framing). $sepTop and
    # $sepBot are the rounded top/bottom corners; $sepD is the
    # divider between sections; sides use thin |.
    $sepTop = ([char]0x256D + (([char]0x2500).ToString() * ($w - 2)) + [char]0x256E).PadRight($winW)
    $sepBot = ([char]0x2570 + (([char]0x2500).ToString() * ($w - 2)) + [char]0x256F).PadRight($winW)
    $sepD   = ([char]0x251C + (([char]0x2500).ToString() * ($w - 2)) + [char]0x2524).PadRight($winW)
    $sepE   = $sepTop   # legacy alias -- header uses top corner the first time

    # -- Row helper -- script block closes over $in/$winW from caller scope -----
    $mkRow = {
        param([string]$c)
        ([char]0x2502 + " " + $c.PadRight($in) + " " + [char]0x2502).PadRight($winW)
    }

    # -- State -----------------------------------------------------------------
    $phDone = [int]($script:PhStat | Where-Object { $_ -ge 2 } | Measure-Object).Count
    $phFail = [int]($script:PhStat | Where-Object { $_ -eq 3 } | Measure-Object).Count
    $elapsed   = [datetime]::Now - $script:ScriptStart
    $elStr     = fmtSpan $elapsed
    $statusStr = if ($phFail -gt 0) { "FAILED" } `
                 elseif ($script:CurPhase -ge 0 -and $script:CurPhase -lt $script:PhStat.Count -and $script:PhStat[$script:CurPhase] -eq 1) { "RUNNING" } `
                 else { "IDLE" }
    $curName   = if ($script:CurPhase -ge 0 -and $script:CurPhase -lt $script:PhaseNames.Count) { [string]$script:PhaseNames[$script:CurPhase] } else { "Initializing" }

    # Spinner -- 500ms tick; visible on slow/remote consoles, animates even when
    # build output is silent.
    $spinChar = @('|','/','-',[char]92)[[int]($elapsed.TotalMilliseconds / 500) % 4]

    $step = (([string]$script:CurStep) -replace '\s+', ' ').Trim()
    $stepMax = [math]::Max(3, $in - 8)
    if ($step.Length -gt $stepMax) { $step = $step.Substring(0, $stepMax - 3) + "..." }

    # -- Single unified progress bar (phases + build steps = one global count) -
    $stDone  = [math]::Max(0, $script:BuildSubDone)
    $stTotal = [math]::Max(1, $script:BuildSubTotal)
    $glDone  = $phDone + $stDone
    $glTotal = $script:TotalPhases + $stTotal
    $barW    = [math]::Max(4, $in - 24)
    $glPct = 0; if ($glTotal -gt 0) { $glPct = [int](($glDone / $glTotal) * 100) }
    $glFRaw = 0; if ($glTotal -gt 0) { $glFRaw = [int](($glDone / $glTotal) * $barW) }
    $glF     = [math]::Max(0, $glFRaw)
    if ($glF -gt 0) { $glFill = ("=" * ($glF - 1)) + ">" } else { $glFill = "" }
    $glFill  = $glFill.PadRight($barW)
    $glBarL  = "[{0}] {1,3}%  {2}/{3}" -f $glFill,$glPct,$glDone,$glTotal

    $nameW = [math]::Max(8, $in - 16)
    $tableFmt = "{0,2} {1,-6} {2,-${nameW}} {3,5}"

    # -- Assemble rows ---------------------------------------------------------
    $rows = [System.Collections.Generic.List[string]]::new()

    # Header -- gap computed so total row width = $w, then padded to $winW
    $rows.Add($sepE)
    $commitTag = if ($script:BuildMiosCommit -and $script:BuildMiosCommit -ne '(unknown)') {
        " (commit $($script:BuildMiosCommit))"
    } else { '' }
    $title = " 'MiOS' $MiosVersion$commitTag  --  Build Dashboard"
    $right = "[ $elStr ] "
    $gap   = [math]::Max(0, $in - $title.Length - $right.Length)
    $hdr   = [char]0x2502 + " $title" + (" " * $gap) + "$right " + [char]0x2502
    $rows.Add($hdr.PadRight($winW))
    $rows.Add($sepD)

    # Hardware info row (populated after Get-Hardware; blank during early phases)
    if ($script:HWInfo) {
        $hw = ([string]$script:HWInfo)
        if ($hw.Length -gt $in) { $hw = $hw.Substring(0,$in-3)+"..." }
        $rows.Add((& $mkRow $hw))
    }

    # Identity row (populated after phase 6; blank before)
    if ($script:IdentInfo) {
        $id = ([string]$script:IdentInfo)
        if ($id.Length -gt $in) { $id = $id.Substring(0,$in-3)+"..." }
        $rows.Add((& $mkRow $id))
    }

    if ($script:HWInfo -or $script:IdentInfo) { $rows.Add($sepD) }

    $phIdx  = [math]::Min([math]::Max(0, $script:CurPhase), $script:PhStat.Count - 1)
    $phTag = switch ([int]$script:PhStat[$phIdx]) {
        1 { "[>>]" } 2 { "[OK]" } 3 { "[XX]" } 4 { "[!!]" } default { "[ ]" }
    }
    # Now-line: phase name + live operation stream + spinner. No
    # numeric counters here -- those live in the bar below.
    $opRowIdx = $rows.Count
    $nowLine  = "$spinChar  $phTag $curName -- $step"
    if ($nowLine.Length -gt $in) { $nowLine = $nowLine.Substring(0, $in - 3) + "..." }
    $rows.Add((& $mkRow $nowLine))
    $rows.Add($sepD)

    # The single global counter -- bar + percent + N/M of the unified
    # phase+substep total. This is THE counter; nothing else displays
    # progress numerically.
    $rows.Add((& $mkRow $glBarL))
    $rows.Add($sepD)

    # Side notes (not counters): error/warning tally + status. Errors
    # are not progress, so they get their own one-line row separate from
    # the counter row above. "Lines" was meaningless to operators and
    # was contributing to the visual noise -- dropped.
    $rows.Add((& $mkRow "Errors:$($script:ErrCount)  Warnings:$($script:WarnCount)  Status:$statusStr"))
    $rows.Add($sepD)

    # Phase table -- header, divider, and data rows ALL go through the
    # single $tableFmt printf template so the right border lands at
    # the same column on every row. Status tags are padded to 6 chars
    # to align under the "[Stat]" header column.
    $rows.Add((& $mkRow ($tableFmt -f " #", "[Stat]", "Phase Name", " Time")))
    $rows.Add((& $mkRow ($tableFmt -f "--", "------", ("-" * $nameW), "-----")))
    for ($i = 0; $i -lt $script:TotalPhases; $i++) {
        $st = switch ([int]$script:PhStat[$i]) {
            0 { "[ ]"  } 1 { "[>>]" } 2 { "[OK]" } 3 { "[XX]" } 4 { "[!!]" } default { "[??]" }
        }
        $nm = [string]$script:PhaseNames[$i]
        if ($nm.Length -gt $nameW) { $nm = $nm.Substring(0,$nameW-3)+"..." }
        $t = ""
        if ($null -ne $script:PhStart[$i]) {
            try {
                $ps = [datetime]$script:PhStart[$i]
                $pe = if ($null -ne $script:PhEnd[$i]) { [datetime]$script:PhEnd[$i] } else { [datetime]::Now }
                $t  = fmtSpan ($pe - $ps)
            } catch { $t = "--:--" }
        }
        $rows.Add((& $mkRow ($tableFmt -f $i, $st, $nm, $t)))
    }
    $rows.Add($sepD)

    # Log footer -- unified log only ($BuildDetailLog is merged in at exit)
    $logLeaf = try { Split-Path $LogFile -Leaf } catch { "?" }
    $rows.Add((& $mkRow "Log: $logLeaf"))
    $rows.Add($sepBot)

    # -- Render at fixed position; full-width overwrite eliminates bleed --------
    $dashStart = [math]::Min($script:DashRow, [math]::Max(0, $bufH - $rows.Count - 2))
    # Lock out the background heartbeat for the duration of the buffer
    # writes so the spinner can't stamp a "/" or "-" into a separator
    # row mid-render. The heartbeat sees Rendering=$true on its next
    # 120 ms tick and skips its [Console]::Write.
    $script:DashSync.Rendering = $true
    try {
        $script:DashSync.SpinnerRow = $dashStart + $opRowIdx
        for ($i = 0; $i -lt $rows.Count; $i++) {
            $tgtRow = $dashStart + $i
            if ($tgtRow -lt 0 -or $tgtRow -ge $bufH) { continue }
            [Console]::SetCursorPosition(0, $tgtRow)
            [Console]::Write($rows[$i])
        }
        if ($script:DashLastHeight -gt $rows.Count) {
            $blank = (' ' * $winW)
            $extra = $script:DashLastHeight - $rows.Count
            for ($k = 0; $k -lt $extra; $k++) {
                $blankRow = $dashStart + $rows.Count + $k
                if ($blankRow -lt 0 -or $blankRow -ge $bufH) { continue }
                [Console]::SetCursorPosition(0, $blankRow)
                [Console]::Write($blank)
            }
        }
        $script:DashHeight     = $rows.Count
        $script:DashLastHeight = $rows.Count
        $script:DashLastWidth  = $winW
        [Console]::SetCursorPosition(0, [math]::Min($dashStart + $script:DashHeight, $bufH - 1))
    } finally {
        $script:DashSync.Rendering = $false
    }

    } catch {
        Write-Host "[$([datetime]::Now.ToString('HH:mm:ss.fff'))][WARN] dashboard render error: $_ -- falling back to linear log mode"
        $script:DashboardMode = 'log'
    }
}

function Start-Phase([int]$i) {
    $script:CurPhase   = $i
    $script:PhStat[$i] = 1
    $script:PhStart[$i] = [datetime]::Now
    $script:CurStep    = $script:PhaseNames[$i]
    Write-Log "START phase $i : $($script:PhaseNames[$i])"
    if ($script:DashboardMode -eq 'log') {
        $ts = [datetime]::Now.ToString("HH:mm:ss")
        Write-Host ""
        # In bootstrap-only mode, phases 6-13 never run; report just the
        # phase number + name without a misleading X/13 ratio.
        $phaseTag = if ($BootstrapOnly) { "Phase $i" } else { "Phase $i/$($script:TotalPhases - 1)" }
        Write-Host "[$ts] >> $phaseTag -- $($script:PhaseNames[$i])" -ForegroundColor Cyan
    } else {
        Show-Dashboard -Force
    }
}

function End-Phase([int]$i, [switch]$Fail, [switch]$Warn) {
    $script:PhStat[$i] = if ($Fail) { 3 } elseif ($Warn) { 4 } else { 2 }
    $script:PhEnd[$i]  = [datetime]::Now
    $spanStr = try {
        if ($null -ne $script:PhStart[$i]) { fmtSpan ([datetime]$script:PhEnd[$i] - [datetime]$script:PhStart[$i]) } else { "--:--" }
    } catch { "--:--" }
    $tag     = if ($Fail) { "FAIL" } elseif ($Warn) { "WARN" } else { "OK  " }
    $lvl     = if ($Fail) { "ERROR" } else { "INFO" }
    Write-Log "$tag  phase $i : $($script:PhaseNames[$i]) ($spanStr)" $lvl
    if ($script:DashboardMode -eq 'log') {
        $ts = [datetime]::Now.ToString("HH:mm:ss")
        $color = if ($Fail) { 'Red' } elseif ($Warn) { 'Yellow' } else { 'Green' }
        $mark  = if ($Fail) { 'XX' } elseif ($Warn) { '!!' } else { 'OK' }
        Write-Host "[$ts] [$mark] Phase $i ($spanStr)  $($script:PhaseNames[$i])" -ForegroundColor $color
        # Inline progress bar after every phase transition. Operator
        # sees how far into the build they are without having to count.
        Show-MiosProgressBar
    } else {
        Show-Dashboard -Force
    }
}

function Show-MiosProgressBar {
    if (-not $script:PhStat) { return }
    $done = [int]($script:PhStat | Where-Object { $_ -ge 2 } | Measure-Object).Count
    $total = [int]$script:TotalPhases
    if ($total -le 0) { return }
    $pct = [int](($done / $total) * 100)
    $barW = 50
    $filled = [int](($done / $total) * $barW)
    if ($filled -lt 0) { $filled = 0 }
    if ($filled -gt $barW) { $filled = $barW }
    $bar = ((([char]0x2588).ToString()) * $filled) + ((([char]0x2591).ToString()) * ($barW - $filled))
    Write-Host "  [$bar] $done/$total ($pct%)" -ForegroundColor Cyan
}

# Throttle Set-Step prints in log mode -- the build pipeline calls
# Set-Step on every line of native output, which would flood the log.
# Print at most once per 2 seconds OR on a substantially-changed step.
$script:LastStepLogTime = [datetime]::MinValue
$script:LastStepLogText = ""
function _TruncToWidth {
    # Shorten a string to fit within $maxW visible chars. Long Windows
    # paths like "C:\Users\Administrator\AppData\Local\MiOS\repo\..."
    # get middle-elided to keep both ends visible:
    #   "C:\...\MiOS\repo\subdir\file.ext"
    # Falls back to simple tail truncation with "..." for non-paths.
    param([string]$S, [int]$MaxW = 78)
    if ($S.Length -le $MaxW) { return $S }
    # Path-aware: middle-elide if the string contains backslashes.
    if ($S -match '\\' -and $S.Length -gt 30) {
        $left  = $S.Substring(0, [int]($MaxW * 0.4))
        $right = $S.Substring($S.Length - [int]($MaxW * 0.5))
        $cand  = "$left$([char]0x2026)$right"
        if ($cand.Length -le $MaxW) { return $cand }
    }
    return $S.Substring(0, $MaxW - 1) + [char]0x2026
}

function Set-Step([string]$T) {
    $script:CurStep = $T
    Write-Log "step: $T"
    if ($script:DashboardMode -eq 'log') {
        # Skip console echo for WARN:/FAIL: -- Write-Log already
        # mirrored those.
        if ($T -match '^(WARN|FAIL):') { return }
        $now = [datetime]::Now
        $clean = ($T -replace '\s+', ' ').Trim()
        $secsSince = ($now - $script:LastStepLogTime).TotalSeconds
        $isFirst   = ($script:LastStepLogTime -eq [datetime]::MinValue)
        if ($isFirst -or $secsSince -ge 2 -or $clean -ne $script:LastStepLogText) {
            $ts = $now.ToString("HH:mm:ss")
            # Truncate long paths so the line fits in the 80-col window
            # without wrapping. "  [HH:MM:SS]  " prefix is 14 chars,
            # leaving 66 chars for content in a 80-col terminal.
            $maxContent = $script:DW - 14
            $clean = _TruncToWidth -S $clean -MaxW $maxContent
            Write-Host "  [$ts]  $clean" -ForegroundColor DarkGray
            $script:LastStepLogTime = $now
            $script:LastStepLogText = $clean
        }
    } else {
        Show-Dashboard
    }
}

function Log-Ok([string]$T)   { Write-Log $T;          Set-Step $T }
function Log-Info([string]$T) { Write-Log $T;          Set-Step $T }
function Log-Warn([string]$T) { Write-Log $T "WARN";  Set-Step "WARN: $T" }
function Log-Fail([string]$T) { Write-Log $T "ERROR"; Set-Step "FAIL: $T" }

# -- Utility helpers -----------------------------------------------------------
function ConvertTo-WslPath([string]$P) {
    $P = $P -replace '\\','/'
    if ($P -match '^([A-Za-z]):(.*)') { return "/mnt/$($Matches[1].ToLower())$($Matches[2])" }
    return $P
}

function Move-BelowDash {
    try {
        $targetRow = [math]::Min($script:DashRow + $script:DashHeight, [Console]::BufferHeight - 1)
        [Console]::SetCursorPosition(0, $targetRow)
    } catch {}
}

function Repair-WslConfig {
    $wslCfg = Join-Path $env:USERPROFILE ".wslconfig"
    $bootSectionKeys = @('systemd', 'command', 'enabled', 'appendWindowsPath',
                         'default', 'options', 'mountFsTab',
                         'generateHosts', 'generateResolvConf', 'hostname')
    # networkingMode comes from SSOT [wsl2].networking_mode only (never upgraded to mirrored by Windows build), and
    # filtering stays on: firewall=false bypasses the Hyper-V firewall policy altogether.
    $targetNetMode = Resolve-MiosWslNetworkingMode
    $loopback = [bool](Get-MiosTomlValue -Section 'wsl2' -Key 'host_address_loopback' -Default $true)
    $fwall = Get-MiosTomlValue -Section 'wsl2' -Key 'firewall' -Default $true
    if ($fwall -isnot [bool] -or -not $fwall) { throw 'mios.toml [wsl2].firewall=false disables the required inbound security policy; enable it before continuing.' }

    $exists = Test-Path -LiteralPath $wslCfg
    $lines = if ($exists) { @(Get-Content -LiteralPath $wslCfg) } else { @() }
    $inWsl2 = $false
    $hasWsl2 = $false
    $hasNetMode = $false
    $hasFirewall = $false
    $newLines = [System.Collections.Generic.List[string]]::new()
    $scrubbed = 0

    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        if ($line -match '^\s*\[wsl2\]\s*$') {
            $inWsl2 = $true
            $hasWsl2 = $true
            $newLines.Add($line)
            continue
        }
        if ($line -match '^\s*\[') {
            if ($inWsl2) {
                if (-not $hasNetMode) { $newLines.Add("networkingMode=$targetNetMode"); $hasNetMode = $true }
                if (-not $hasFirewall) { $newLines.Add('firewall=true'); $hasFirewall = $true }
            }
            $inWsl2 = $false
            $newLines.Add($line)
            continue
        }
        if ($inWsl2) {
            if ($line -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') {
                $key = $Matches[1]
                $val = $Matches[2].Trim()
                if ($bootSectionKeys -contains $key) {
                    Write-Log "wslconfig-repair: dropped misplaced '$key=' line from [wsl2] (belongs in /etc/wsl.conf, not .wslconfig)" "WARN"
                    $scrubbed++
                    continue
                }
                if ($key -ieq 'networkingMode') {
                    if ($hasNetMode) { continue }
                    $hasNetMode = $true
                    if ($val -cne $targetNetMode) {
                        Write-Log "wslconfig-repair: networkingMode=$val set to $targetNetMode from mios.toml [wsl2].networking_mode" "INFO"
                    }
                    $newLines.Add("networkingMode=$targetNetMode")
                    continue
                }
                if ($key -ieq 'firewall') {
                    if ($hasFirewall) { continue }
                    $hasFirewall = $true
                    $newLines.Add('firewall=true')
                    continue
                }
                # Preserve user-configured memory, processors, swap, etc.
            }
        }
        $newLines.Add($line)
    }

    if ($inWsl2) {
        if (-not $hasNetMode) { $newLines.Add("networkingMode=$targetNetMode") }
        if (-not $hasFirewall) { $newLines.Add('firewall=true') }
    } elseif (-not $hasWsl2) {
        $newLines.Add("[wsl2]")
        $newLines.Add("networkingMode=$targetNetMode")
        $newLines.Add('firewall=true')
    }
    $final = Get-MiosWslExperimentalLines -Lines $newLines.ToArray() -NetworkingMode $targetNetMode -HostAddressLoopback $loopback
    if ($exists -and $scrubbed -eq 0 -and (($final -join "`n") -ceq ($lines -join "`n"))) { return }

    [System.IO.File]::WriteAllLines($wslCfg, $final, (New-Object System.Text.UTF8Encoding($false)))
    if (-not $exists) {
        Log-Ok ".wslconfig: initialized with [wsl2] networkingMode=$targetNetMode firewall=true (BOM-free UTF-8)"
    } else {
        Log-Ok ".wslconfig: repaired ($scrubbed misplaced keys dropped, networkingMode=$targetNetMode, firewall=true, BOM-free UTF-8)"
    }
}

function Invoke-NativeQuiet {
    param([scriptblock]$Cmd)
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        & $Cmd 2>&1 | Out-Null
        $LASTEXITCODE
    }
}


function Read-Line([string]$Prompt, [string]$Default = "") {
    Move-BelowDash
    Write-Host "  $Prompt" -NoNewline -ForegroundColor White
    if ($Default) { Write-Host " [$Default]" -NoNewline -ForegroundColor DarkGray }
    Write-Host ": " -NoNewline
    if ($Unattended) { Write-Host $Default -ForegroundColor DarkGray; return $Default }
    $v = Read-Host
    if ([string]::IsNullOrWhiteSpace($v)) { return $Default } else { return $v }
}


function Resolve-MiosTomlAiDefaults([string]$RepoDir) {
    return @{
        Model              = [string](Get-MiosTomlValue -Section 'ai' -Key 'model' -Default 'qwen3.5:2b')
        EmbedModel         = [string](Get-MiosTomlValue -Section 'ai' -Key 'embed_model' -Default 'nomic-embed-text')
        BakeModels         = [string](Get-MiosTomlValue -Section 'ai' -Key 'bake_models' -Default 'qwen3.5:2b,nomic-embed-text')
        LlamacppBakeModels = [string](Get-MiosTomlValue -Section 'llamacpp' -Key 'bake_models' -Default 'granite-4.1-8b.gguf=unsloth/granite-4.1-8b-GGUF:granite-4.1-8b-Q4_K_M.gguf,lfm2-700m.gguf=LiquidAI/LFM2-700M-GGUF:LFM2-700M-Q4_K_M.gguf,embeddinggemma-300m-qat-q8_0.gguf=ggml-org/embeddinggemma-300m-qat-q8_0-GGUF:embeddinggemma-300m-qat-Q8_0.gguf')
        SglangBakeModel    = [string](Get-MiosTomlValue -Section 'ai.sglang' -Key 'bake_model' -Default '')
    }
}

function New-SeededConfiguratorHtml {
    param([string]$HtmlPath, [string]$TomlPath)
    if (-not (Test-Path -LiteralPath $HtmlPath -PathType Leaf) -or
        -not (Test-Path -LiteralPath $TomlPath -PathType Leaf)) { return $HtmlPath }
    try {
        $htmlText = [IO.File]::ReadAllText($HtmlPath)
        $tomlText = [IO.File]::ReadAllText($TomlPath, (New-Object System.Text.UTF8Encoding($false)))
        $json = ConvertTo-Json -InputObject $tomlText -Compress
        $json = $json.Replace('<', '\u003c')
        $seedTag = "<script>window.MIOS_BOOTSTRAP_TOML = $json;</script>`n"
        $headEnd = $htmlText.LastIndexOf('</head>', [StringComparison]::OrdinalIgnoreCase)
        if ($headEnd -lt 0) { return $HtmlPath }
        $target = Join-Path $env:TEMP ('mios-configurator-seeded-' + [guid]::NewGuid().ToString('N') + '.html')
        [IO.File]::WriteAllText($target, $htmlText.Insert($headEnd, $seedTag), (New-Object System.Text.UTF8Encoding($false)))
        return $target
    } catch {
        Log-Warn "Could not stage actual mios.toml into standalone configurator: $($_.Exception.Message)"
        return $HtmlPath
    }
}

function Open-Configurator([string]$RepoDir) {
    if ($Unattended) { return }
    if ($env:MIOS_NO_CONFIGURATOR -eq "1") { return }

    $resp = Read-Line "Open MiOS configurator (Epiphany on MiOS-DEV via WSLg)?" "y"
    if ($resp -notmatch '^(y|yes|true|1)$') { return }

    $candidates = @(
        (Join-Path $RepoDir "mios\usr\share\mios\configurator\mios.html"),
        (Join-Path $MiosShareDir "system\usr\share\mios\configurator\mios.html"),
        (Join-Path $MiosShareDir "bootstrap\usr\share\mios\configurator\mios.html")
    )
    $html = $null
    foreach ($c in $candidates) { if (Test-Path $c) { $html = $c; break } }
    if (-not $html) {
        Write-Log "Configurator HTML not found locally -- skipping GUI step" "WARN"
        return
    }

    if (Open-ConfiguratorInDev -RepoDir $RepoDir -Html $html) { return }
    Log-Warn "MiOS-DEV / Epiphany unavailable -- falling back to Windows default browser"
    Open-ConfiguratorOnWindows -RepoDir $RepoDir -Html $html
}

function Open-ConfiguratorInDev([string]$RepoDir, [string]$Html) {
    # Probe MiOS-DEV (canonical name then legacy fallback)
    $wslDistro = $null
    foreach ($candidate in @("podman-$DevDistro", $DevDistro, "podman-$LegacyDevName")) {
        $probe = (& wsl.exe -d $candidate --exec bash -c "echo ok" 2>$null) -join ""
        if ($probe.Trim() -eq "ok") { $wslDistro = $candidate; break }
    }
    if (-not $wslDistro) { return $false }

    # The configurator opens as the MiOS login (Get-MiosLinuxLogin), never a uid literal or a fallback name.
    try { $devUser = Get-MiosLinuxLogin $wslDistro }
    catch {
        Log-Warn "MiOS-DEV has no usable login for [identity].username; the configurator opens on Windows instead"
        return $false
    }

    # Convert C:\path\mios.html -> /mnt/c/path/mios.html
    $drive    = $Html.Substring(0,1).ToLower()
    $htmlWsl  = "/mnt/$drive" + ($Html.Substring(2) -replace '\\','/')

    # Resolve the seed mios.toml the configurator should pre-load. Pick
    # the highest-precedence existing layer; the bash side will copy it
    # into the dev VM's ~/Downloads/mios.toml as the working file.
    $sources = @(
        (Join-Path $env:USERPROFILE '.config\mios\mios.toml'),
        (Join-Path $env:APPDATA "MiOS\mios.toml"),
        'M:\usr\share\mios\mios.toml',
        (Join-Path $RepoDir "usr\share\mios\mios.toml"),
        'C:\MiOS\usr\share\mios\mios.toml',
        (Join-Path $RepoDir "mios\usr\share\mios\mios.toml")
    )
    $seedToml = $null
    foreach ($s in $sources) { if (Test-Path $s) { $seedToml = $s; break } }
    $seedTomlWsl = ""
    if ($seedToml) {
        $sd = $seedToml.Substring(0,1).ToLower()
        $seedTomlWsl = "/mnt/$sd" + ($seedToml.Substring(2) -replace '\\','/')
    }
    $html = New-SeededConfiguratorHtml -HtmlPath $html -TomlPath $seedToml
    $htmlDrive = $html.Substring(0,1).ToLower()
    $htmlWsl = "/mnt/$htmlDrive" + ($html.Substring(2) -replace '\\','/')

    Write-Host ""
    Write-Host "  Launching Epiphany on $wslDistro (user: $devUser) ..." -ForegroundColor Cyan
    Write-Host "  Configurator URL:    file://~/Downloads/mios-configurator.html" -ForegroundColor Gray
    Write-Host "  Working mios.toml:   /home/$devUser/Downloads/mios.toml" -ForegroundColor Gray
    Write-Host "  WSLg routes the Epiphany window to the Windows desktop." -ForegroundColor Gray
    Write-Host ""

    $bashScript = @'
#!/usr/bin/env bash
# Generated by build-mios.ps1 / Open-ConfiguratorInDev.
set -euo pipefail
SRC_HTML="${1:?html path required}"
SEED_TOML="${2:-}"
USER_NAME="${3:-user}"
USER_HOME="$(getent passwd "$USER_NAME" | cut -d: -f6)"
DL_DIR="$USER_HOME/Downloads"

sudo -u "$USER_NAME" install -d -m 0755 "$DL_DIR"

if [[ -n "$SEED_TOML" && -r "$SEED_TOML" ]]; then
    sudo -u "$USER_NAME" install -m 0644 "$SEED_TOML" "$DL_DIR/mios.toml"
elif [[ ! -f "$DL_DIR/mios.toml" ]]; then
    sudo -u "$USER_NAME" touch "$DL_DIR/mios.toml"
fi

# Copy the HTML configurator into ~/Downloads where Epiphany's flatpak
# sandbox can read it via the home-portal default exposure.
sudo -u "$USER_NAME" install -m 0644 "$SRC_HTML" "$DL_DIR/mios-configurator.html"

# Ensure flathub remote + Epiphany flatpak are present (system-wide install).
flatpak remote-add --system --if-not-exists flathub \
    https://dl.flathub.org/repo/flathub.flatpakrepo 2>/dev/null || true
if ! flatpak list --system --app --columns=application 2>/dev/null | grep -qx org.gnome.Epiphany; then
    echo "[configurator] installing org.gnome.Epiphany flatpak (one-time, ~250 MB)..."
    flatpak install --system --noninteractive --assumeyes --or-update flathub org.gnome.Epiphany \
        2>&1 | grep -E '^(Installing|Updating|Already|Error|Warning)' || true
fi

# Resolve the WSLg display sockets for the regular user. WSLg sets
# WAYLAND_DISPLAY=wayland-0 + DISPLAY=:0 in $HOME/.profile, but a
# sudo invocation strips those -- pull them from /run/user/1000.
RT="/run/user/$(id -u "$USER_NAME")"
[[ -d "$RT" ]] || RT="/tmp/runtime-$USER_NAME"
sudo -u "$USER_NAME" mkdir -p "$RT"

# Launch Epiphany detached. Browsers refuse to run as root, so we drop
# to the regular user. The flatpak run wrapper picks up the seat's
# Wayland socket via XDG_RUNTIME_DIR.
sudo -u "$USER_NAME" \
    XDG_RUNTIME_DIR="$RT" \
    DISPLAY=":0" \
    WAYLAND_DISPLAY="wayland-0" \
    PULSE_SERVER="unix:$RT/pulse/native" \
    flatpak run org.gnome.Epiphany \
        "file://$DL_DIR/mios-configurator.html" >/dev/null 2>&1 &
disown
echo "[configurator] Epiphany launched -- window should appear on the Windows desktop"
echo "[configurator] save target: $DL_DIR/mios.toml"
'@

    # PowerShell @'...'@ here-strings produce CRLF line endings on
    # Windows. The bash shebang then becomes "#!/usr/bin/env bash\r"
    # and `env` errors with "bash\r: No such file or directory".
    # Strip CR before base64-encoding so the script lands clean inside
    # the WSL distro.
    $bashScript = $bashScript -replace "`r`n", "`n" -replace "`r", "`n"
    $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($bashScript))
    $stage = "set -e; echo '$b64' | base64 -d > /tmp/launch-config.sh && chmod +x /tmp/launch-config.sh; " +
             "/tmp/launch-config.sh '$htmlWsl' '$seedTomlWsl' '$devUser'"
    & wsl.exe -d $wslDistro --exec bash -c $stage 2>&1 | ForEach-Object { Write-Log "configurator: $_" }
    if ($LASTEXITCODE -ne 0) { Log-Warn "Epiphany launch returned rc=$LASTEXITCODE -- falling back"; return $false }

    Write-Host ""
    Write-Host "  In Epiphany on the Windows desktop:" -ForegroundColor Cyan
    Write-Host "    1. Click 'Open a file' -> ~/Downloads/mios.toml" -ForegroundColor Gray
    Write-Host "    2. Change what you want" -ForegroundColor Gray
    Write-Host "    3. Click 'Save' -- the file overwrites ~/Downloads/mios.toml" -ForegroundColor Gray
    Write-Host ""
    $null = Read-Host "  Press Enter when finished editing in Epiphany"

    $tomlContent = (& wsl.exe -d $wslDistro --user $devUser --exec cat "/home/$devUser/Downloads/mios.toml" 2>$null) -join "`n"
    if ([string]::IsNullOrWhiteSpace($tomlContent)) {
        Log-Warn "No saved mios.toml found at /home/$devUser/Downloads/ -- continuing with vendor default"
        return $true
    }

    $userLayer = Join-Path $env:USERPROFILE '.config\mios\mios.toml'
    $userDir   = Split-Path -Parent $userLayer
    if (-not (Test-Path $userDir)) { New-Item -ItemType Directory -Path $userDir -Force | Out-Null }
    [System.IO.File]::WriteAllText($userLayer, $tomlContent, [Text.UTF8Encoding]::new($false))

    Log-Ok "Saved mios.toml -> $userLayer"
    return $true
}

function Open-ConfiguratorOnWindows([string]$RepoDir, [string]$Html) {
    $stagingDir = Join-Path $env:TEMP "mios-configurator"
    if (-not (Test-Path $stagingDir)) { New-Item -ItemType Directory -Path $stagingDir -Force | Out-Null }
    $stamp   = [datetime]::Now.ToString("yyyyMMdd-HHmmss")
    $staging = Join-Path $stagingDir "mios-$stamp.toml"
    $sources = @(
        (Join-Path $env:USERPROFILE '.config\mios\mios.toml'),
        (Join-Path $env:APPDATA "MiOS\mios.toml"),
        'M:\usr\share\mios\mios.toml',
        (Join-Path $RepoDir "usr\share\mios\mios.toml"),
        'C:\MiOS\usr\share\mios\mios.toml',
        (Join-Path $RepoDir "mios\usr\share\mios\mios.toml")
    )
    $src = $null
    foreach ($s in $sources) { if (Test-Path $s) { $src = $s; break } }
    if ($src) { Copy-Item -Path $src -Destination $staging -Force }
    else      { New-Item -ItemType File -Path $staging -Force | Out-Null }

    $seededHtml = New-SeededConfiguratorHtml -HtmlPath $Html -TomlPath $staging
    $stagingForUrl = ($staging -replace '\\', '/' -replace ' ', '%20')
    $url = "file:///$($seededHtml -replace '\\', '/' -replace ' ', '%20')?suggested_path=$stagingForUrl"
    Write-Host ""
    Write-Host "  Opening configurator: $url" -ForegroundColor Cyan
    Write-Host "  Staging file:         $staging" -ForegroundColor Cyan
    Write-Host ""
    try { Start-Process $url -ErrorAction Stop }
    catch { Log-Warn "Browser launch failed: $($_.Exception.Message). Open manually: $url" }
    $null = Read-Host "  Press Enter when finished editing in the browser"

    if ((Test-Path $staging) -and ((Get-Item $staging).Length -gt 0)) {
        $userLayer = Join-Path $env:USERPROFILE '.config\mios\mios.toml'
        $userDir   = Split-Path -Parent $userLayer
        if (-not (Test-Path $userDir)) { New-Item -ItemType Directory -Path $userDir -Force | Out-Null }
        Copy-Item -Path $staging -Destination $userLayer -Force
        Log-Ok "Staged $staging -> $userLayer"
    }
}


function Get-PasswordHash([string]$Plain) {
    if ([string]::IsNullOrEmpty($Plain) -or $Plain -match '[\x00-\x1F\x7F]') {
        throw 'MiOS SSOT: identity.default_password is missing or contains refused control characters.'
    }
    # OpenSSL creates its own random salt. The credential crosses only stdin;
    # it is never an argument, encoded shell program, environment value or log.
    $savedOutputEncoding = $OutputEncoding
    $OutputEncoding = New-Object System.Text.UTF8Encoding($false)
    try {
        foreach ($d in @(@($BuilderDistro, $LegacyDistro) | Where-Object { $_ } | Select-Object -Unique)) {
            try {
                $h = ($Plain | & wsl.exe -d $d --exec openssl passwd -6 -stdin 2>$null) -join ''
                if ($LASTEXITCODE -eq 0 -and $h -match '^\$6\$[./A-Za-z0-9]{1,16}\$[./A-Za-z0-9]{86}$') { return $h.Trim() }
            } catch {}
        }
        # The existing MiOS-DEV machine is the remaining supported provider.
        # Do not pull or provision an unrelated image to invent a credential.
        if ($BuilderDistro) {
            try {
                $h = ($Plain | & podman machine ssh $BuilderDistro -- openssl passwd -6 -stdin 2>$null) -join ''
                if ($LASTEXITCODE -eq 0 -and $h -match '^\$6\$[./A-Za-z0-9]{1,16}\$[./A-Za-z0-9]{86}$') { return $h.Trim() }
            } catch {}
        }
    } finally {
        $OutputEncoding = $savedOutputEncoding
    }
    throw 'Cannot generate sha512-crypt hash from the existing MiOS-DEV OpenSSL provider; no credential was substituted.'
}

function Get-MiosCpuMinimum {
    param([int]$AvailableCpus = [Environment]::ProcessorCount)
    $raw = Get-MiosTomlValue -Section 'bootstrap.dev_vm' -Key 'minimum_cpus' -Default 4
    $minimum = 0
    if (-not [int]::TryParse([string]$raw, [ref]$minimum) -or $minimum -lt 4) {
        throw 'bootstrap.dev_vm.minimum_cpus must be an integer of at least four.'
    }
    if ($AvailableCpus -lt $minimum) {
        throw "MiOS requires at least $minimum CPUs; only $AvailableCpus are available."
    }
    return $minimum
}

function Resolve-MiosCpuAllocation {
    param([int]$AvailableCpus, [int]$ReservedCpus = 0, [int]$RequestedCpus = 0)
    $minimum = Get-MiosCpuMinimum -AvailableCpus $AvailableCpus
    if ($RequestedCpus -ne 0) {
        if ($RequestedCpus -lt $minimum) {
            throw "MiOS CPU allocation $RequestedCpus is below the required minimum $minimum."
        }
        return $RequestedCpus
    }
    return [math]::Max($minimum, $AvailableCpus - [math]::Max(0, $ReservedCpus))
}

function Get-Hardware {
    $hostRamGB = try { [math]::Round((Get-CimInstance Win32_PhysicalMemory|Measure-Object Capacity -Sum).Sum/1GB) } catch { 16 }
    # OS-reported RAM (bytes) -- this is what podman validates against; may be less than nominal GB count
    $osTotalRamMB = try { [math]::Floor((Get-CimInstance Win32_ComputerSystem -EA Stop).TotalPhysicalMemory / 1MB) } catch { $hostRamGB * 1024 }
    $hostCpus = [Environment]::ProcessorCount

    # GPU surface: enumerate every non-Microsoft-Basic display adapter.
    # The dev VM (WSL2) automatically gets host-GPU access via /dev/dxg
    # (WSLg) for compute; this enumeration drives base-image selection
    # and is reflected in the dispatched manifest.
    $allGpus = try {
        Get-CimInstance Win32_VideoController -EA Stop |
            Where-Object { $_.Name -notmatch "Microsoft Basic|Microsoft Hyper-V Video|Remote Display" }
    } catch { @() }
    $gpu       = $allGpus | Select-Object -First 1
    $gpuName   = if ($gpu) { $gpu.Name } else { "Unknown" }
    $gpuNames  = ($allGpus | ForEach-Object { $_.Name }) -join ', '
    $hasNvidia = $gpuNames -match "NVIDIA|GeForce|Quadro|RTX|GTX|Tesla"
    $hasAmd    = $gpuNames -match "AMD|Radeon|RX |R[5-9] |Vega|Navi"
    $hasIntel  = $gpuNames -match "Intel|Iris|UHD Graphics|HD Graphics"
    # Base image variants resolve through mios.toml [image].base_nvidia /
    # base_no_nvidia (SSOT). Operators can swap upstreams (ucore-minimal,
    # fedora-bootc, etc.) via mios.html without touching code.
    $_baseNvidia   = Get-MiosTomlValue -Section 'image' -Key 'base_nvidia'    -Default 'ghcr.io/ublue-os/ucore-hci:stable-nvidia'
    $_baseNoNvidia = Get-MiosTomlValue -Section 'image' -Key 'base_no_nvidia' -Default 'ghcr.io/ublue-os/ucore-hci:stable'
    $baseImage     = if ($hasNvidia) { $_baseNvidia } else { $_baseNoNvidia }
    # AI model auto-pick by host RAM. Thresholds + model IDs from mios.toml
    # [ai.host_thresholds] (NEW). Operators tune the cutoffs or swap to a
    # different family (mistral / llama / etc.) via mios.html.
    $_aiBig    = Get-MiosTomlValue -Section 'ai.host_thresholds' -Key 'big_ram_gb'        -Default 32
    $_aiMid    = Get-MiosTomlValue -Section 'ai.host_thresholds' -Key 'mid_ram_gb'        -Default 12
    $_aiBigM   = Get-MiosTomlValue -Section 'ai.host_thresholds' -Key 'big_ram_model'     -Default 'qwen3.5:14b'
    $_aiMidM   = Get-MiosTomlValue -Section 'ai.host_thresholds' -Key 'mid_ram_model'     -Default 'qwen3.5:2b'
    $_aiSmallM = Get-MiosTomlValue -Section 'ai.host_thresholds' -Key 'small_ram_model'   -Default 'phi4-mini:3.8b-q4_K_M'
    $aiModel   = if ($hostRamGB -ge $_aiBig) { $_aiBigM } elseif ($hostRamGB -ge $_aiMid) { $_aiMidM } else { $_aiSmallM }

    # Free space on the data disk (M:\ if provisioned, else C:\). The
    # dev VM's VHDX lives on M:\ when Initialize-MiosDataDisk has run.
    $diskLetter = if ($env:MIOS_DATA_DISK_LETTER) { $env:MIOS_DATA_DISK_LETTER } else { 'M' }
    $diskFreeGB = try { [math]::Floor((Get-PSDrive $diskLetter -EA Stop).Free/1GB) } catch {
        try { [math]::Floor((Get-PSDrive C -EA Stop).Free/1GB) } catch { 200 }
    }

    # Read host_reserve policy from env (synthesized from
    # mios.toml by tools/lib/userenv.sh); fall back to sane defaults.
    $cpuReservePct = if ($env:MIOS_DEV_VM_CPU_RESERVE_PCT)    { [int]$env:MIOS_DEV_VM_CPU_RESERVE_PCT }    else { 15 }
    $cpuReserveMin = if ($env:MIOS_DEV_VM_CPU_RESERVE_MIN)    { [int]$env:MIOS_DEV_VM_CPU_RESERVE_MIN }    else { 2 }
    $memReservePct = if ($env:MIOS_DEV_VM_MEMORY_RESERVE_PCT) { [int]$env:MIOS_DEV_VM_MEMORY_RESERVE_PCT } else { Get-MiosTomlValue -Section 'bootstrap.dev_vm.host_reserve' -Key 'memory_pct' -Default 50 }
    $memReserveGB  = if ($env:MIOS_DEV_VM_MEMORY_RESERVE_GB)  { [int]$env:MIOS_DEV_VM_MEMORY_RESERVE_GB }  else { Get-MiosTomlValue -Section 'bootstrap.dev_vm.host_reserve' -Key 'memory_gb'  -Default 8 }
    $memReservePct = [math]::Min(95, [math]::Max(0, $memReservePct))
    $memReserveGB  = [math]::Max(0, $memReserveGB)
    $diskReserveGB = if ($env:MIOS_DEV_VM_DISK_RESERVE_GB)    { [int]$env:MIOS_DEV_VM_DISK_RESERVE_GB }    else { 32 }

    # Compute maximalist dev-VM allocation = host - reserve.
    $reservedCpus = [math]::Max($cpuReserveMin, [math]::Floor($hostCpus * $cpuReservePct / 100))
    $devCpus = Resolve-MiosCpuAllocation -AvailableCpus $hostCpus -ReservedCpus $reservedCpus
    $reservedRamGB = [math]::Max($memReserveGB, [math]::Floor($hostRamGB * $memReservePct / 100))
    $devRamGB = [math]::Max(4, $hostRamGB - $reservedRamGB)
    $devDiskGB = [math]::Max(80, $diskFreeGB - $diskReserveGB)

    # Apply explicit pin overrides from mios.toml [bootstrap.dev_vm].*
    # (set to "max" or empty/unset to use the computed maximalist value).
    if ($env:MIOS_DEV_VM_CPUS      -and $env:MIOS_DEV_VM_CPUS      -notmatch '^(max|0|)$') { $devCpus   = [int]$env:MIOS_DEV_VM_CPUS      }
    if ($env:MIOS_DEV_VM_MEMORY_MB -and $env:MIOS_DEV_VM_MEMORY_MB -notmatch '^(max|0|)$') { $devRamGB  = [math]::Max(4, [math]::Floor([int]$env:MIOS_DEV_VM_MEMORY_MB / 1024)) }
    if ($env:MIOS_DEV_VM_DISK_GB   -and $env:MIOS_DEV_VM_DISK_GB   -notmatch '^(max|0|)$') { $devDiskGB = [int]$env:MIOS_DEV_VM_DISK_GB   }

    $devCpus = Resolve-MiosCpuAllocation -AvailableCpus $hostCpus -RequestedCpus $devCpus

    Write-Log "Get-Hardware: host=${hostCpus}c/${hostRamGB}GB/${diskFreeGB}GB  reserve=${reservedCpus}c/${reservedRamGB}GB/${diskReserveGB}GB  dev-vm=${devCpus}c/${devRamGB}GB/${devDiskGB}GB  gpu=[$gpuNames]"

    return @{
        # Host-detected (informational)
        HostRamGB    = $hostRamGB
        HostCpus     = $hostCpus
        OsTotalRamMB = $osTotalRamMB
        AllGpus      = $allGpus
        GpuNames     = $gpuNames
        GpuName      = $gpuName
        HasNvidia    = $hasNvidia
        HasAmd       = $hasAmd
        HasIntel     = $hasIntel
        # Dispatched dev-VM allocation (maximalist - host_reserve)
        Cpus         = $devCpus
        RamGB        = $devRamGB
        DiskGB       = $devDiskGB
        # Image / model selection
        BaseImage    = $baseImage
        AiModel      = $aiModel
    }
}

function Find-ActiveDistro {
    # Check legacy WSL distros ('MiOS' already applied via bootc switch, has /Justfile)
    foreach ($d in @($BuilderDistro, $LegacyDistro)) {
        try {
            $r = (& wsl.exe -d $d --exec bash -c "test -f /Justfile && echo ready" 2>$null) -join ""
            if ($r.Trim() -eq "ready") { return $d }
        } catch {}
    }
    # Check if BuilderDistro is a running Podman machine (machine-os: no /Justfile but can still build)
    try {
        $ml = (& podman machine ls --format "{{.Name}} {{.Running}}" 2>$null) |
              Where-Object { $_ -match "(?i)^$([regex]::Escape($BuilderDistro))\s+true" }
        if ($ml) { return $BuilderDistro }
    } catch {}
    return $null
}


function Initialize-MiosDataDisk {
    <#
    .SYNOPSIS
        Shrink C: by exactly $ShrinkMB and create a dedicated MiOS-DEV partition
        in the freed space. Redirect podman-machine storage onto that partition
        so MiOS-DEV's VHDX (which internally hosts the ext4 root) lives on the
        new drive end-to-end.

    .NOTES
        WSL2 STORES DISTROS AS VHDX FILES. The VHDX format requires a Windows-
        accessible host filesystem (NTFS or ReFS) -- a raw ext4 host partition
        cannot host a VHDX. The new partition is therefore formatted NTFS, and
        MiOS-DEV's Linux root inside the VHDX *is* ext4 (mkfs'd by WSL2 at first
        boot). Result: the operator's "ext partition for MiOS-DEV" requirement
        is satisfied at the WSL/Linux layer, with the host wrapper as the thin
        NTFS shell that WSL2 strictly requires.

        Idempotent: a partition labeled $VolumeLabel on $DriveLetter is treated
        as already-initialized and the function returns without shrinking again.
    #>
    param(
        [int]$ShrinkMB     = $(Get-MiosTomlValue -Section 'bootstrap.host_storage' -Key 'shrink_mb' -Default 262656),
        [string]$DriveLetter = $(Get-MiosTomlValue -Section 'bootstrap.host_storage' -Key 'drive_letter' -Default 'M'),
        [string]$VolumeLabel = $(Get-MiosTomlValue -Section 'bootstrap.host_storage' -Key 'volume_label' -Default 'MIOS-DEV')
    )

    # Step description from mios.toml [messages.steps].disk_sizing_template
    # (SSOT). {placeholder} substitution at render time.
    Set-Step ((Get-MiosTomlValue -Section 'messages.steps' -Key 'disk_sizing_template' -Default 'Sizing MiOS data disk ({mb} MB on {drive}:)...') -replace '\{mb\}', $ShrinkMB -replace '\{drive\}', $DriveLetter)

    # 0. Single converged root on system drive? Skip partitioning.
    $sysLetter = if ($env:SystemDrive) { $env:SystemDrive.TrimEnd(':') } else { 'C' }
    if ($DriveLetter -eq $sysLetter) {
        Log-Ok "Using system drive ${sysLetter}:\ as MiOS root (converged single root; no partitioning required)."
        return "${sysLetter}:\"
    }

    # Already-initialized dedicated volume? Skip.
    $existing = Get-Volume -DriveLetter $DriveLetter -ErrorAction SilentlyContinue
    if ($existing -and $existing.FileSystemLabel -eq $VolumeLabel) {
        $_sgb = [math]::Round($existing.Size/1GB,1)
        Log-Ok ((Get-MiosTomlValue -Section 'messages.steps' -Key 'disk_already_template' -Default 'MiOS data disk already on {drive}: ({size_gb} GB, NTFS)') -replace '\{drive\}', $DriveLetter -replace '\{size_gb\}', $_sgb)
        return "${DriveLetter}:\"
    }
    if ($existing) {
        throw "Drive ${DriveLetter}: already exists with label '$($existing.FileSystemLabel)' -- pass a different -DriveLetter or remove the volume manually"
    }

    # 1. Locate C: partition + its disk
    $sysLetter = ([Environment]::GetEnvironmentVariable('SystemDrive')).TrimEnd(':')
    $cPart = Get-Partition -DriveLetter $sysLetter
    $supported = Get-PartitionSupportedSize -DriveLetter $sysLetter
    $shrinkBytes = [int64]$ShrinkMB * 1MB
    $newCSize = $cPart.Size - $shrinkBytes

    if ($shrinkBytes -gt ($cPart.Size - $supported.SizeMin)) {
        throw "Cannot shrink ${sysLetter}: by $ShrinkMB MB. Min partition size is $([math]::Round($supported.SizeMin/1GB,1)) GB; current $([math]::Round($cPart.Size/1GB,1)) GB; max shrinkable $([math]::Round(($cPart.Size-$supported.SizeMin)/1GB,1)) GB. Free space on ${sysLetter}: or move pagefile/hibernation file to allow more shrink."
    }

    # 2. Free space on disk after shrink (for new partition placement)
    $disk = Get-Disk -Number $cPart.DiskNumber
    if ($disk.PartitionStyle -ne 'GPT' -and $disk.PartitionStyle -ne 'MBR') {
        throw "Disk $($disk.Number) has unsupported partition style '$($disk.PartitionStyle)'"
    }

    # 3. Shrink C:
    Set-Step "Shrinking ${sysLetter}: $([math]::Round($cPart.Size/1GB,1))GB -> $([math]::Round($newCSize/1GB,1))GB ..."
    Resize-Partition -DriveLetter $sysLetter -Size $newCSize -ErrorAction Stop
    Log-Ok "${sysLetter}: shrunk by $ShrinkMB MB"

    # 4. Create new partition in freed space, exact size match
    Set-Step "Creating $VolumeLabel partition (${ShrinkMB}MB) on disk $($disk.Number)..."
    $newPart = New-Partition -DiskNumber $disk.Number -Size $shrinkBytes -DriveLetter $DriveLetter -ErrorAction Stop

    # 5. Format NTFS (host wrapper -- VHDX inside carries ext4)
    Format-Volume -DriveLetter $DriveLetter -FileSystem NTFS -NewFileSystemLabel $VolumeLabel `
        -AllocationUnitSize 4096 -Confirm:$false -Force | Out-Null
    Log-Ok "${DriveLetter}: created (${ShrinkMB}MB NTFS, label=$VolumeLabel) -- VHDX inside hosts ext4"

    return "${DriveLetter}:\"
}

function Set-PodmanMachineStorageOn {
    <#
    .SYNOPSIS
        Symlink ALL candidate podman-machine storage paths to
        $DataRoot\podman\machine BEFORE `podman machine init` runs,
        so MiOS-DEV's VHDX is created on the data disk from the start
        (no post-hoc move dance, no risk of leaving 100s of GBs of
        machine state on C:\).

    .NOTES
        Symlinks (mklink /D), NOT junctions (mklink /J). Verified
        empirically against podman 5.8.2 + WSL provider:

            /J -> `podman machine ls` FAILS with
                  "mkdir <path>: Cannot create a file when that file
                   already exists" (Go's os.Mkdir doesn't fall through
                  on EEXIST when the path is a junction)
            /D -> `podman machine ls` works, `init` works, files land
                  on the symlink target

        Idempotent: an existing correct symlink is left alone; an
        existing legacy junction is replaced.

        Covers all three default machineDir locations podman has used
        across versions:
          * %LOCALAPPDATA%\containers\podman\machine  (Windows-style)
          * %USERPROFILE%\.local\share\containers\podman\machine
            (Linux/XDG-style -- this is what podman 5.8.2 ACTUALLY
            uses on Windows; the reason the old single-path
            %LOCALAPPDATA% link did nothing useful)
          * %PROGRAMDATA%\containers\podman\machine  (machine-wide
            install fallback)

        Get-MiOS.ps1's Set-PodmanMachineStorageOnM does the same work
        before this function runs; this is a defensive idempotent
        re-run in case the operator launched build-mios.ps1
        directly.
    #>
    param([Parameter(Mandatory)][string]$DataRoot)

    $targetDir = Join-Path $DataRoot 'podman\machine'
    if (-not (Test-Path $targetDir)) {
        New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
    }

    $candidates = @(
        (Join-Path $env:LOCALAPPDATA 'containers\podman\machine'),
        (Join-Path $env:USERPROFILE  '.local\share\containers\podman\machine'),
        (Join-Path $env:PROGRAMDATA  'containers\podman\machine')
    )

    foreach ($defaultDir in $candidates) {
        if (-not $defaultDir -or $defaultDir -ieq $targetDir) { continue }
        if (Test-Path $defaultDir) {
            $item = Get-Item $defaultDir -Force -ErrorAction SilentlyContinue
            if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                $current   = ($item.Target -join '').TrimStart('\??\')
                $isSymlink = $item.LinkType -eq 'SymbolicLink'
                if ($current -ieq $targetDir -and $isSymlink) {
                    Log-Ok "podman-machine storage already symlinked -> $targetDir ($defaultDir)"
                    continue
                }
                # Wrong target OR right target wrong link type (legacy
                # junction). Remove + relink as symlink below.
                if ($current -ieq $targetDir -and -not $isSymlink) {
                    Log-Warn "$defaultDir is a JUNCTION (legacy) -- recreating as symlink so podman 5.8.2 stops failing on os.Mkdir"
                }
                cmd /c "rmdir `"$defaultDir`"" 2>$null | Out-Null
            } else {
                # Real directory -- move children to target then remove.
                Set-Step "Migrating existing podman-machine state to $targetDir ..."
                Get-ChildItem $defaultDir -Force -ErrorAction SilentlyContinue |
                    Move-Item -Destination $targetDir -Force -ErrorAction SilentlyContinue
                Remove-Item $defaultDir -Force -Recurse -ErrorAction SilentlyContinue
            }
        } else {
            $parent = Split-Path $defaultDir -Parent
            if (-not (Test-Path $parent)) {
                New-Item -ItemType Directory -Path $parent -Force | Out-Null
            }
        }

        # Create the symlink (mklink /D, NOT /J -- see .NOTES above).
        $rc = (cmd /c "mklink /D `"$defaultDir`" `"$targetDir`"" 2>&1)
        if ($LASTEXITCODE -eq 0) {
            Log-Ok "podman-machine storage symlinked $defaultDir -> $targetDir"
        } else {
            Log-Warn "mklink /D $defaultDir -> $targetDir failed: $rc"
        }
    }
}

function Assert-MiosPodmanInitSupport {
    # `podman machine init --update-connection` exists from Podman 6.0. An older client would fail only after the machine-os
    # image is staged, so refuse first, with the installed version, the required one and the remedy.
    param([Parameter(Mandatory)][string]$RequiredTag)
    # Resolve once and run exactly that command; name it, so a stale podman earlier on PATH than the machine install shows.
    $version = 'an unknown Podman client'
    $where = 'no podman on PATH'
    $help = ''
    try {
        $cmd = Get-Command podman -ErrorAction Stop | Select-Object -First 1
        $where = if ($cmd.CommandType -eq 'Application') { [string]$cmd.Source } else { "$($cmd.CommandType) $($cmd.Name)" }
        $version = (((& $cmd --version 2>&1) | Out-String).Trim())
        $help = ((& $cmd machine init --help 2>&1) | Out-String)
    } catch { $version = "no usable Podman client ($($_.Exception.Message))" }
    if ($help -match '(?m)^\s*(?:-\w,\s*)?--update-connection\b') { return }
    $message = "Installed '$version' ($where) has no 'podman machine init --update-connection'; MiOS-DEV needs Podman $RequiredTag or newer " +
        "(machine-os $RequiredTag). Remedy: re-run the MiOS installer and approve its UAC prompt; its elevated preparation installs the " +
        "pinned, verified Podman MSI from [bootstrap.prereqs]. No machine or connection was created."
    Log-Fail $message
    throw $message
}

function Get-PodmanMachineOsImage {
    [CmdletBinding()]
    param(
        # Default Repo + Tag resolve through mios.toml [image].machine_os_repo
        # / .machine_os_tag (SSOT). Hardcoded fallbacks below are vendor
        # defaults only -- operators bump the tag (6.0 -> 6.1) via mios.html.
        [string]$Repo = (Get-MiosTomlValue -Section 'image' -Key 'machine_os_repo' -Default 'quay.io/podman/machine-os'),
        [string]$Tag  = (Get-MiosTomlValue -Section 'image' -Key 'machine_os_tag'  -Default '6.2'),
        [string]$Architecture = 'x86_64',
        [string]$DiskType = 'wsl',
        [Parameter(Mandatory)] [string]$CacheDir
    )

    if (-not (Test-Path $CacheDir)) {
        New-Item -ItemType Directory -Path $CacheDir -Force | Out-Null
    }

    $slash    = $Repo.IndexOf('/')
    $registry = $Repo.Substring(0, $slash)
    $name     = $Repo.Substring($slash + 1)
    $base     = "https://$registry/v2/$name"

    Set-Step "Resolving $Repo`:$Tag (OCI index)"
    $idxResp = Invoke-WebRequest -UseBasicParsing -Uri "$base/manifests/$Tag" `
        -Headers @{ 'Accept' = 'application/vnd.oci.image.index.v1+json' } `
        -ErrorAction Stop
    $idxJson = if ($idxResp.Content -is [byte[]]) {
        [System.Text.Encoding]::UTF8.GetString($idxResp.Content)
    } else { [string]$idxResp.Content }
    $index = $idxJson | ConvertFrom-Json
    if ($index.mediaType -notlike '*image.index*' -and $index.mediaType -notlike '*manifest.list*') {
        throw "Expected OCI image index at $Repo`:$Tag, got mediaType=$($index.mediaType)"
    }

    # -- Step 2: pick the platform manifest ----------------------------
    $pm = $index.manifests | Where-Object {
        $_.platform.architecture -eq $Architecture -and
        $_.annotations.disktype -eq $DiskType
    } | Select-Object -First 1
    if (-not $pm) {
        $available = ($index.manifests |
            ForEach-Object { "$($_.platform.architecture)/$($_.annotations.disktype)" }) -join ', '
        throw "No platform manifest for $Architecture/$DiskType in $Repo`:$Tag (available: $available)"
    }

    # -- Step 3: platform manifest -> single layer ---------------------
    # Same byte[]-vs-string trap as Step 1 -- decode explicitly.
    $pmResp = Invoke-WebRequest -UseBasicParsing -Uri "$base/manifests/$($pm.digest)" `
        -Headers @{ 'Accept' = 'application/vnd.oci.image.manifest.v1+json' } `
        -ErrorAction Stop
    $pmJson = if ($pmResp.Content -is [byte[]]) {
        [System.Text.Encoding]::UTF8.GetString($pmResp.Content)
    } else { [string]$pmResp.Content }
    $manifest = $pmJson | ConvertFrom-Json
    $layer = $manifest.layers | Select-Object -First 1
    if (-not $layer) {
        throw "Platform manifest $($pm.digest) has no layers"
    }

    $title = $layer.annotations.'org.opencontainers.image.title'
    if (-not $title) { $title = "$Architecture-$DiskType-$Tag.tar.zst" }
    $localPath      = Join-Path $CacheDir $title
    $expectedDigest = ($layer.digest -replace '^sha256:', '').ToLower()

    # -- Step 4: cache-hit short-circuit -------------------------------
    if (Test-Path $localPath) {
        $existingHash = (Get-FileHash -Path $localPath -Algorithm SHA256).Hash.ToLower()
        if ($existingHash -eq $expectedDigest) {
            Log-Ok "Reusing cached machine-os layer: $localPath"
            return $localPath
        }
        Log-Warn "Cached machine-os layer hash mismatch -- re-downloading"
        Remove-Item $localPath -Force -ErrorAction SilentlyContinue
    }

    # -- Step 5: streamed download via System.Net.Http (no RAM buffer) -
    $sizeMB  = [math]::Round($layer.size / 1MB, 1)
    Log-Ok "Downloading machine-os layer ($sizeMB MB) -> $localPath"
    $blobUrl = "$base/blobs/$($layer.digest)"
    $tmpPath = "$localPath.tmp"

    Add-Type -AssemblyName System.Net.Http -ErrorAction SilentlyContinue
    $client = [System.Net.Http.HttpClient]::new()
    $client.Timeout = [System.TimeSpan]::FromMinutes(30)
    try {
        $req  = [System.Net.Http.HttpRequestMessage]::new('Get', $blobUrl)
        $resp = $client.SendAsync(
            $req,
            [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead
        ).GetAwaiter().GetResult()
        if (-not $resp.IsSuccessStatusCode) {
            throw "HTTP $([int]$resp.StatusCode) fetching $blobUrl"
        }
        $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
        $file   = [System.IO.File]::Create($tmpPath)
        try {
            $buf       = [byte[]]::new(1048576)  # 1 MiB chunks
            $total     = 0L
            $lastTickMB = -16L
            while (($n = $stream.Read($buf, 0, $buf.Length)) -gt 0) {
                $file.Write($buf, 0, $n)
                $total += $n
                $totalMB = [int]($total / 1MB)
                if ($totalMB - $lastTickMB -ge 16) {
                    Set-Step "Downloading machine-os layer: $totalMB / $sizeMB MB"
                    Show-Dashboard
                    $lastTickMB = $totalMB
                }
            }
        } finally {
            $file.Dispose()
            $stream.Dispose()
        }
    } finally {
        $client.Dispose()
    }

    # -- Step 6: SHA256 verify -----------------------------------------
    Set-Step "Verifying machine-os layer SHA256"
    $actualHash = (Get-FileHash -Path $tmpPath -Algorithm SHA256).Hash.ToLower()
    if ($actualHash -ne $expectedDigest) {
        Remove-Item $tmpPath -Force -ErrorAction SilentlyContinue
        throw "machine-os layer SHA256 mismatch: expected $expectedDigest, got $actualHash"
    }

    Move-Item -Path $tmpPath -Destination $localPath -Force
    Log-Ok "machine-os layer staged: $localPath"
    return $localPath
}

function Move-PodmanWslDistroToM {
    param(
        [Parameter(Mandatory)] [string] $DistroName,
        # Default uses $script:MiosDistroDir which already centralizes
        # the distro-storage root across admin/user/data-disk modes
        # (set in build-mios.ps1's "Paths & constants" block + updated
        # by Update-MiosInstallPaths when M:\ comes online).
        [string] $TargetRoot = $(if ($script:MiosDistroDir) { $script:MiosDistroDir } else { 'M:\MiOS\distros' })
    )
    # podman prefixes its WSL distros with `podman-`. Resolve the actual
    # registered name (callers pass either form -- `MiOS-DEV` or
    # `podman-MiOS-DEV`). WSL distro names are case-sensitive in the
    # registry; iterate Lxss/ subkeys and match.
    $candidates = @($DistroName, "podman-$DistroName")
    $lxssRoot   = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
    if (-not (Test-Path $lxssRoot)) {
        Log-Warn "Move-PodmanWslDistroToM: WSL Lxss registry key missing -- skipping migration"
        return
    }
    $matched = $null
    foreach ($sub in (Get-ChildItem $lxssRoot -ErrorAction SilentlyContinue)) {
        $props = Get-ItemProperty $sub.PSPath -ErrorAction SilentlyContinue
        if (-not $props) { continue }
        $dn = $props.DistributionName
        if (-not $dn) { continue }
        if ($candidates -contains $dn) {
            $matched = [pscustomobject]@{
                DistributionName = $dn
                BasePath         = $props.BasePath
                RegPath          = $sub.PSPath
            }
            break
        }
    }
    if (-not $matched) {
        Log-Warn "Move-PodmanWslDistroToM: distro $DistroName not registered -- nothing to migrate"
        return
    }
    $current = ($matched.BasePath -replace '^\\\\\?\\','').TrimEnd('\')
    if ($current -match '^[Mm]:\\') {
        Log-Ok "podman-WSL distro $($matched.DistributionName) already on M:\ ($current) -- no migration needed"
        return
    }
    # Migrate.
    Set-Step "Migrating $($matched.DistributionName) WSL distro from $current onto M:\..."
    if (-not (Test-Path $TargetRoot)) {
        New-Item -ItemType Directory -Path $TargetRoot -Force -ErrorAction Stop | Out-Null
    }
    $newPath = Join-Path $TargetRoot $matched.DistributionName
    if (Test-Path $newPath) {
        # Stale dir from a previous failed migration -- safe to wipe
        # because the registered distro still points at $current.
        Log-Warn "Removing stale $newPath before re-import"
        Remove-Item -LiteralPath $newPath -Recurse -Force -ErrorAction SilentlyContinue
    }
    & wsl.exe --shutdown 2>&1 | ForEach-Object { Write-Log "wsl-shutdown: $_" }
    $tmpTar = Join-Path $env:TEMP "mios-podman-migrate-$([guid]::NewGuid().ToString('N').Substring(0,8)).tar"
    try {
        Log-Ok "Exporting $($matched.DistributionName) -> $tmpTar"
        & wsl.exe --export $matched.DistributionName $tmpTar 2>&1 | ForEach-Object { Write-Log "wsl-export: $_" }
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tmpTar)) {
            Log-Warn "wsl --export $($matched.DistributionName) failed -- aborting M:\ migration"
            return
        }
        & wsl.exe --unregister $matched.DistributionName 2>&1 | ForEach-Object { Write-Log "wsl-unregister: $_" }
        Log-Ok "Re-importing $($matched.DistributionName) at $newPath"
        & wsl.exe --import $matched.DistributionName $newPath $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import-M: $_" }
        if ($LASTEXITCODE -eq 0) {
            Log-Ok "podman-WSL distro $($matched.DistributionName) is now on M:\ ($newPath)"
        } else {
            Log-Warn "wsl --import to M:\ failed; falling back to original location"
            & wsl.exe --import $matched.DistributionName $current $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import-fallback: $_" }
        }
    } finally {
        if (Test-Path $tmpTar) { Remove-Item $tmpTar -Force -ErrorAction SilentlyContinue }
    }
}

function New-BuilderDistro([hashtable]$HW) {
    Set-Step "Initializing $DevDistro ($($HW.Cpus) CPUs / $($HW.RamGB)GB / $($HW.DiskGB)GB disk)"
    if ((Test-Path 'M:\') -and -not $env:XDG_DATA_HOME) {
        $miosPodmanRoot = 'M:\podman'
        if (-not (Test-Path $miosPodmanRoot)) {
            New-Item -ItemType Directory -Path $miosPodmanRoot -Force | Out-Null
        }
        $env:XDG_DATA_HOME = $miosPodmanRoot
        Log-Ok "podman-machine state redirected to M:\podman (XDG_DATA_HOME)"
    }
    $ramMB = [math]::Max(4096, [math]::Min($HW.OsTotalRamMB - 512, $HW.RamGB * 1024))

    # Data disk + podman storage redirection happened earlier
    # (between Phase 1 and Phase 2). By the
    # time we reach Phase 3 the partition is provisioned and
    # CONTAINERS_STORAGE_CONF / podman.connections already point at
    # the data disk. $HW.DiskGB has also been clamped there.
    $diskGB = $HW.DiskGB

    $_tomlBase   = Get-MiosTomlValue -Section 'bootstrap.dev_vm' -Key 'base_image' -Default 'quay.io/podman/machine-os:6.2'
    if ($_tomlBase -match '^(.+):([^:]+)$') {
        $_tomlRepo = $Matches[1]; $_tomlTag = $Matches[2]
    } else {
        $_tomlRepo = $_tomlBase;  $_tomlTag = '6.2'
    }
    $machineTag = if ($env:MIOS_MACHINE_TAG) { $env:MIOS_MACHINE_TAG } else { $_tomlTag }
    $machineRepo = $_tomlRepo
    if ($MachineImage -match '^docker://(.+)$') {
        $ref = $matches[1]
        if ($ref -match '^(.+):([^:]+)$') {
            $machineRepo = $matches[1]
            $machineTag  = $matches[2]
        } elseif ($ref -match '^[^/]+/[^/]+/[^/]+$') {
            $machineRepo = $ref
        }
        $MachineImage = $null  # force re-resolution below
    }
    if ($machineRepo -eq 'quay.io/podman/machine-os' -and $machineTag -eq 'latest') {
        $podmanVersion = (& podman --version 2>$null) -join ' '
        if ($podmanVersion -match '(\d+)\.(\d+)') {
            $machineTag = "$($Matches[1]).$($Matches[2])"
            Log-Warn "machine-os has no latest tag; using installed Podman version tag $machineTag"
        } else {
            throw "machine-os:latest is unavailable and the installed Podman version could not be resolved"
        }
    }
    # Before any machine-os download or init: a client that cannot take the init flags below stops here, so no machine or
    # connection is ever half-created.
    Assert-MiosPodmanInitSupport -RequiredTag $machineTag
    if (-not $MachineImage) {
        $machineCacheDir = Join-Path $script:MiosInstallDir 'machine-os'
        $MachineImage = $null
        $lastErr      = $null
        $delays       = @(Get-MiosTomlValue -Section 'network.retry' -Key 'delays_seconds' -Default @(0, 5, 15, 30))
        for ($i = 0; $i -lt $delays.Count; $i++) {
            if ($delays[$i] -gt 0) {
                Set-Step "Retry $i/$($delays.Count - 1) for $machineRepo`:$machineTag in $($delays[$i])s..."
                Start-Sleep -Seconds $delays[$i]
            }
            try {
                $MachineImage = Get-PodmanMachineOsImage `
                    -Repo $machineRepo `
                    -Tag  $machineTag `
                    -CacheDir $machineCacheDir
                break  # success
            } catch {
                $lastErr = $_
                $msg     = "$_"
                # 502/503/504/timeout = retryable. Anything else (404,
                # 401, parse error) = permanent, break out.
                if ($msg -notmatch '\b(50[234]|timed out|timeout|connection reset|connection refused|RemoteIO|temporarily)\b') {
                    Log-Warn "Pre-stage of $machineRepo`:$machineTag hit non-retryable error: $msg"
                    break
                }
                Log-Warn "Pre-stage attempt $($i+1) failed (retryable): $msg"
            }
        }
        if (-not $MachineImage) {
            Log-Warn "Pre-stage of $machineRepo`:$machineTag failed after retries: $lastErr"
            Log-Warn "Will let podman attempt its own pull (likely fails on this client if quay.io is still down)."
        }
    }

    $initSw = [System.Diagnostics.Stopwatch]::StartNew()
    $initOut = [System.Collections.Generic.List[string]]::new()
    if ($MachineImage) {
        Log-Ok "Provisioning MiOS-DEV from machine image: $MachineImage"
    } else {
        Log-Ok "Provisioning MiOS-DEV using podman's bundled default machine image"
    }
    $initArgs = @(
        'machine', 'init', $BuilderDistro,
        '--cpus',      $HW.Cpus,
        '--memory',    $ramMB,
        '--disk-size', $diskGB,
        '--rootful',
        '--update-connection',
        '--now'
    )
    if ($MachineImage) {
        $initArgs += @('--image', $MachineImage)
    }
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        & podman @initArgs 2>&1 | ForEach-Object {
            Write-Log "podman-init: $_"
            $initOut.Add([string]$_) | Out-Null
            if ($initSw.ElapsedMilliseconds -ge 150) {
                $clean = ($_ -replace '\x1b\[[0-9;]*[mGKHFJ]','').Trim()
                if ($clean) { $script:CurStep = $clean.Substring(0,[math]::Min($clean.Length,80)) }
                Show-Dashboard
                $initSw.Restart()
            }
        }
    }
    $initRc      = $LASTEXITCODE
    $initJoined  = ($initOut -join " ")

    if ($initRc -ne 0 -and $MachineImage `
            -and $initJoined -match '(?i)failed to pull|cannot find the path specified') {
        Log-Warn "podman machine init failed to pull $MachineImage on this client."
        Log-Warn "Falling back to podman's bundled default machine-os image."
        Log-Warn "To get the pinned image, upgrade your podman client: winget upgrade Podman.Podman"

        # Strip --image from the arg list and retry.
        $fallbackArgs = @($initArgs | Where-Object { $_ -ne '--image' -and $_ -ne $MachineImage })
        $fallbackOut = [System.Collections.Generic.List[string]]::new()
        & {
            $ErrorActionPreference = 'Continue'
            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                $PSNativeCommandUseErrorActionPreference = $false
            }
            & podman @fallbackArgs 2>&1 | ForEach-Object {
                Write-Log "podman-init-fallback: $_"
                $fallbackOut.Add([string]$_) | Out-Null
                $clean = ($_ -replace '\x1b\[[0-9;]*[mGKHFJ]','').Trim()
                if ($clean) { $script:CurStep = $clean.Substring(0,[math]::Min($clean.Length,80)) }
                Show-Dashboard
            }
        }
        $initRc = $LASTEXITCODE
        $initJoined = (($initOut + $fallbackOut) -join " ")
        if ($initRc -eq 0) {
            Log-Ok "$BuilderDistro initialized via bundled-default fallback"
        }
    }

    if ($initRc -ne 0) {
        if ($initJoined -match '(?i)already exists|vm.*already exists') {
            Log-Warn "podman machine init: $BuilderDistro already exists -- starting instead"
            $startOut = [System.Collections.Generic.List[string]]::new()
            & {
                $ErrorActionPreference = 'Continue'
                if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                    $PSNativeCommandUseErrorActionPreference = $false
                }
                & podman machine start $BuilderDistro 2>&1 | ForEach-Object {
                    Write-Log "podman-recover-start: $_"
                    $startOut.Add([string]$_) | Out-Null
                }
            }
            $startJoined = ($startOut -join " ")
            if ($startJoined -match '(?i)already running') {
                Log-Ok "$BuilderDistro is already running"
            } elseif ($LASTEXITCODE -eq 0) {
                Log-Ok "$BuilderDistro started"
            } else { throw "Existing builder start failed (exit $LASTEXITCODE); preserving machine registration, distribution and storage. $startJoined" }
        } else {
            throw "podman machine init failed (exit $initRc): $(($initOut | Select-Object -Last 3) -join ' / ')"
        }
    }
    $null = Invoke-NativeQuiet { podman machine set --default $BuilderDistro }
    Log-Ok "$DevDistro ready as default Podman machine"

    if ((Test-Path 'M:\') -and ($env:MIOS_FORCE_VHDX_MIGRATE -in @('1','true','TRUE','yes'))) {
        try {
            Move-PodmanWslDistroToM -DistroName $BuilderDistro
        } catch {
            Log-Warn "podman-WSL distro M:\ migration: $_"
        }
    } else {
        Log-Ok "podman-WSL distro $BuilderDistro left in-place (junction redirect handles M:\ placement; set MIOS_FORCE_VHDX_MIGRATE=1 to force export-unregister-import)"
    }

    # Rootful machine-os distros are not accessible via wsl.exe or podman machine ssh.
    # Build runs from the Windows Podman client via the machine's API -- no exec needed.
    # Just verify the API is up (it should be immediately after --now).
    Set-Step "Verifying $DevDistro Podman API..."
    $deadline = (Get-Date).AddSeconds(90)
    $apiOk = $false
    $lastState = ''
    while ((Get-Date) -lt $deadline) {
        try {
            $stateOut = & podman machine inspect $BuilderDistro --format '{{.State}}' 2>$null
            $lastState = ($stateOut | Select-Object -First 1) -as [string]
            if ($lastState) { $lastState = $lastState.Trim() }
        } catch { $lastState = '' }
        if ($lastState -eq 'running') { $apiOk = $true; break }
        Start-Sleep -Seconds 2
    }
    if (-not $apiOk) {
        throw "$BuilderDistro not in running state after 90 s (last seen: '$lastState') -- check: podman machine ls"
    }
    Log-Ok "$DevDistro Podman API ready"
    # Overlay seed is invoked once at end of Phase 3 (covers both the
    # newly-created path and the already-running path); see the call
    # site directly above End-Phase 3 in the main flow.
}

function Invoke-MiosOverlaySeed {
    if ($env:MIOS_FORCE_LEGACY_PACKAGES_MD -ne '1') {
        return
    }
    Log-Warn "MIOS_FORCE_LEGACY_PACKAGES_MD=1 -- running deprecated mios.toml overlay seed (you are off the canonical path)"
    Set-Step "Seeding MiOS package overlay onto $DevDistro (LEGACY)..."
    # Updated path: check mios.toml instead of PACKAGES.md.
    $tomlPath = Join-Path $MiosRepoDir "mios.toml"
    if (-not (Test-Path $tomlPath)) {
        $tomlPath = Join-Path $MiosRepoDir "usr\share\mios\mios.toml"
    }
    if (-not (Test-Path $tomlPath)) {
        Log-Warn "mios.toml not found in either canonical location -- legacy overlay seed skipped"
        return
    }
    $wslDistro = "podman-$DevDistro"

    # Confirm the distro is reachable via wsl.exe (rootful machines on
    # newer Podman builds register as podman-<Name>; older builds may
    # register without prefix -- try both).
    $sshOk = $false
    foreach ($candidate in @($wslDistro, $DevDistro)) {
        $probe = (& wsl.exe -d $candidate --exec bash -c "echo ok" 2>$null) -join ""
        if ($probe.Trim() -eq "ok") { $wslDistro = $candidate; $sshOk = $true; break }
    }
    if (-not $sshOk) {
        Log-Warn "Cannot wsl.exe into $DevDistro -- overlay seed deferred to first manual run"
        return
    }

    # Stage the highest-precedence mios.toml + the overlay installer inside
    # the distro's /tmp. Using `wsl --exec cp` from the Windows path avoids
    # podman-machine-cp's rootful permission quirks.
    # The bash overlay reads [packages.dev_overlay].sections from mios.toml.
    $drive = $tomlPath.Substring(0,1).ToLower()
    $tomlWslPath = "/mnt/$drive" + ($tomlPath.Substring(2) -replace '\\','/')

    $overlayScript = @'
#!/usr/bin/env bash
# mios-overlay.sh -- live system overlay seeder for MiOS-DEV.
# Generated by build-mios.ps1 / Invoke-MiosOverlaySeed.
set -uo pipefail

SENTINEL="/var/lib/mios/.overlay-seeded"
SRC_TOML="${SRC_TOML:-/tmp/mios.toml}"
LOG_DIR="/tmp/mios-overlay-logs"
mkdir -p "$LOG_DIR" && chmod 0777 "$LOG_DIR"

# Skip if already seeded and mios.toml is older than the sentinel.
if [[ -f "$SENTINEL" && "$SENTINEL" -nt "$SRC_TOML" ]]; then
    echo "[mios-overlay] sentinel newer than mios.toml -> skip"
    exit 0
fi

# Normalize CRLF (OneDrive-synced source).
TOML_LF="/tmp/mios.lf.toml"
tr -d '\r' < "$SRC_TOML" > "$TOML_LF"

DEFAULT_SECTIONS=(
    base security utils build-toolchain containers
    cockpit storage virt
    gpu-mesa gpu-nvidia gpu-amd-compute gpu-intel-compute
    gnome-flatpak-runtime
    ai sbom-tools self-build network-discovery updater
    cockpit-plugins-build k3s-selinux-build uki
)

# Naive TOML scrape: pull the array under [packages.dev_overlay].sections
# (or [packages].dev_overlay.sections inline form). Tolerates the
# single-line + multi-line array shapes the configurator emits.
parse_sections_from_toml() {
    [[ -r "$TOML_LF" ]] || return 1
    awk '
        /^\[packages\.dev_overlay\][[:space:]]*$/ { in_block=1; next }
        in_block && /^\[/                        { in_block=0; next }
        in_block && /^[[:space:]]*sections[[:space:]]*=/ {
            sub(/^[^=]*=[[:space:]]*/, "", $0); collecting=1
        }
        collecting {
            print
            if ($0 ~ /\]/) { collecting=0 }
        }
    ' "$TOML_LF" \
        | tr -d '[]\n' \
        | tr ',' '\n' \
        | sed -E 's/^[[:space:]]*"?([^"#]*)"?[[:space:]]*$/\1/' \
        | sed '/^$/d'
}

mapfile -t SECTIONS < <(parse_sections_from_toml || true)
SECTIONS_SOURCE="mios.toml [packages.dev_overlay]"
if (( ${#SECTIONS[@]} == 0 )); then
    SECTIONS=("${DEFAULT_SECTIONS[@]}")
    SECTIONS_SOURCE="hardcoded minimal default"
fi
echo "[mios-overlay] sections (${#SECTIONS[@]}, from ${SECTIONS_SOURCE}): ${SECTIONS[*]}"

get_pkgs() {
    local category="$1"
    awk -v section="packages.${category}" '
        /^\[/ {
            in_section = 0
            collecting = 0
            line = $0
            sub(/^\[/, "", line); sub(/\][[:space:]]*$/, "", line)
            gsub(/[[:space:]]/, "", line)
            if (line == section) in_section = 1
            next
        }
        in_section && /^[[:space:]]*pkgs[[:space:]]*=/ {
            sub(/^[^=]*=[[:space:]]*/, "", $0)
            collecting = 1
        }
        collecting {
            print
            if ($0 ~ /\][[:space:]]*$/) { collecting = 0 }
        }
    ' "$TOML_LF" \
        | tr -d '[]' \
        | tr ',' '\n' \
        | sed -E "s/[[:space:]]*\"([^\"]*)\"[[:space:]]*\$/\\1/" \
        | sed '/^[[:space:]]*$/d' \
        | sed -E 's/[[:space:]]*#.*$//'
}

# Add Fedora-version-pinned RPMFusion (free + nonfree).
fedver=$(rpm -E %fedora 2>/dev/null || echo 43)
sudo env SYSTEMD_OFFLINE=1 dnf5 install -y --skip-unavailable \
    "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-${fedver}.noarch.rpm" \
    "https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-${fedver}.noarch.rpm" \
    >"$LOG_DIR/00-rpmfusion.log" 2>&1 || true

ALWAYS_SKIP_RE='^(kernel|boot|moby|bloat|critical)$'

install_section() {
    local sec="$1"
    [[ "$sec" =~ $ALWAYS_SKIP_RE ]] && { echo "[mios-overlay] SKIP $sec (always-skipped)"; return; }
    local pkgs
    pkgs=$(get_pkgs "$sec" | tr '\n' ' ')
    [[ -z "${pkgs// }" ]] && { echo "[mios-overlay] EMPTY $sec"; return; }
    echo "[mios-overlay] INSTALL $sec"
    # shellcheck disable=SC2086
    sudo env SYSTEMD_OFFLINE=1 dnf5 install -y --skip-unavailable --skip-broken --allowerasing \
        $pkgs >"$LOG_DIR/$sec.log" 2>&1
    # RPM scriptlet presets must operate on unit files without contacting the
    # WSL machine's transitional systemd bus (SYSTEMD_OFFLINE survives sudo).
}

# Foundation (repos must be first), then user-selected sections.
install_section repos
for sec in "${SECTIONS[@]}"; do
    [[ "$sec" == "repos" ]] && continue
    install_section "$sec"
done

# Critical safe-subset (skip kernel-core/gdm/libvirt on WSL).
echo "[mios-overlay] INSTALL critical (WSL-safe subset)"
sudo env SYSTEMD_OFFLINE=1 dnf5 install -y --skip-unavailable --skip-broken --allowerasing \
    bootc chrony cockpit firewalld NetworkManager pipewire tuned \
    >"$LOG_DIR/critical.log" 2>&1 || true

sudo install -d -m 0755 /var/lib/mios
sudo touch "$SENTINEL"

sudo install -d -m 0755 /usr/local/bin
sudo install -m 0755 /tmp/mios-overlay.sh /usr/local/bin/mios-dev-seed

# Drop a profile.d hint so `wsl -d podman-MiOS-DEV` greets the operator
# with the dev-VM context. Quiet for non-interactive shells.
sudo tee /etc/profile.d/mios-dev-motd.sh >/dev/null <<'PROFILE'
# MiOS-DEV operator hint -- only on interactive shells.
if [[ -n "${PS1-}" && -t 1 ]]; then
    pkgs=$(rpm -qa | wc -l 2>/dev/null || echo ?)
    echo "MiOS-DEV (Podman-WSL2 dev VM, $pkgs pkgs)  --  refresh: sudo mios-dev-seed"
fi
PROFILE
sudo chmod 0644 /etc/profile.d/mios-dev-motd.sh

echo "[mios-overlay] done -- $(rpm -qa | wc -l) packages installed"
echo "[mios-overlay] manual refresh: sudo mios-dev-seed"
'@

    $overlayScript = $overlayScript -replace "`r`n", "`n" -replace "`r", "`n"
    $b64Script = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($overlayScript))
    $stage = "set -e; sudo install -d -m 0777 /tmp; " +
             "echo '$b64Script' | base64 -d > /tmp/mios-overlay.sh && chmod +x /tmp/mios-overlay.sh; " +
             "cp '$tomlWslPath' /tmp/mios.toml; " +
             "/tmp/mios-overlay.sh"
    & wsl.exe -d $wslDistro --exec bash -c $stage 2>&1 | ForEach-Object { Write-Log "overlay-seed: $_" }
    $seedRc = $LASTEXITCODE
    # A non-zero exit is a failure: the package layer MiOS-DEV builds with is incomplete, whatever a rerun might do.
    if ($seedRc -ne 0) {
        Log-Fail "MiOS package overlay failed (rc=$seedRc) in $DevDistro; see the overlay-seed lines above."
        throw "MiOS package overlay failed (rc=$seedRc)"
    }
    Log-Ok "MiOS package overlay seeded into $DevDistro"
}

function Invoke-MiosQuadletOverlay {
    # Two stages of one seed script. checkout makes / a mios.git checkout and starts nothing (no daemon-reload, no
    # .wants link, no render, no sentinel). realize runs once the native catalog has installed the Quadlet renderer:
    # it renders, then enables and starts units, and writes the sentinel last.
    param([Parameter(Mandatory = $true)][ValidateSet('checkout', 'realize')][string]$Stage)
    if ($env:MIOS_SKIP_DEV_QUADLETS -in @('1','true','TRUE','yes')) {
        Log-Warn "MIOS_SKIP_DEV_QUADLETS set -- Quadlet overlay ($Stage) skipped"
        return
    }

    if ($Stage -eq 'checkout') { Set-Step "Checking out mios.git at / in $DevDistro (nothing is started yet)..." }
    else { Set-Step "Rendering and starting MiOS Quadlets + systemd units in $DevDistro..." }

    # Per the directive "M:\ IS git", mios.git is overlaid AT
    # $MiosRepoDir root, not at $MiosRepoDir\mios subdir.
    $miosRoot = $MiosRepoDir
    if (-not (Test-Path (Join-Path $miosRoot "Containerfile"))) {
        Log-Warn "mios.git overlay missing at $miosRoot (no Containerfile) -- Quadlet overlay skipped"
        return
    }
    function _ProbeWslAlive {
        param([string]$Distro, [int]$TimeoutMs = 8000)
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName  = 'wsl.exe'
        $psi.Arguments = "-d $Distro --exec bash -c `"echo ok`""
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError  = $true
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow  = $true
        try {
            $proc = [System.Diagnostics.Process]::Start($psi)
        } catch { return $false }
        if (-not $proc.WaitForExit($TimeoutMs)) {
            try { $proc.Kill() } catch {}
            return $false
        }
        $stdout = $proc.StandardOutput.ReadToEnd().Trim()
        return ($stdout -eq 'ok')
    }
    $wslDistro = "podman-$DevDistro"
    $sshOk = $false
    foreach ($candidate in @($wslDistro, $DevDistro)) {
        if (_ProbeWslAlive -Distro $candidate -TimeoutMs 8000) {
            $wslDistro = $candidate; $sshOk = $true; break
        }
    }
    if (-not $sshOk) {
        # After the checkout, skipping the render would leave unrendered Quadlets for the next guest boot to start.
        if ($Stage -eq 'realize') { Log-Fail "wsl.exe probe into $DevDistro timed out at 8s; the checked-out Quadlets are not rendered"; throw "Quadlet overlay (realize) cannot reach $DevDistro" }
        Log-Warn "wsl.exe probe into $DevDistro timed out at 8s -- install-time Quadlet overlay skipped."
        Log-Warn "  The mios-build-driver / bootc switch path still delivers the SAME Quadlets via the OCI image,"
        Log-Warn "  so MiOS-DEV will reach full-parity (MiOS-DEV == MiOS) after the build phase regardless."
        return
    }

    # Convert C:\path\to\mios -> /mnt/c/path/to/mios for the WSL side.
    # Trim trailing backslash so M:\ -> /mnt/m (no trailing slash, which
    # would produce /mnt/m/ and break sentinel comparisons in the seed
    # script that compare against $1).
    $miosRootTrimmed = $miosRoot.TrimEnd('\')
    $drive = $miosRootTrimmed.Substring(0,1).ToLower()
    $miosRootWsl = if ($miosRootTrimmed.Length -le 2) {
        "/mnt/$drive"     # bare drive root e.g. M:\ -> /mnt/m
    } else {
        "/mnt/$drive" + ($miosRootTrimmed.Substring(2) -replace '\\','/')
    }

    $enableAi     = if ($env:MIOS_DEV_ENABLE_AI     -in @('1','true','TRUE','yes')) { '1' } else { '0' }
    $enableRunner = if ($env:MIOS_DEV_ENABLE_RUNNER -in @('1','true','TRUE','yes')) { '1' } else { '0' }

    $overlayScript = @'
#!/usr/bin/env bash
# mios-quadlet-overlay.sh -- mirror MiOS FHS overlay into MiOS-DEV.
# Generated by build-mios.ps1 / Invoke-MiosQuadletOverlay.
set -uo pipefail

# >>> overlay-stage-gate
SRC="${1:?source mios.git path required}"
SENTINEL="/var/lib/mios/.quadlet-overlay-seeded"
STAGE1_MARKER="/run/mios/quadlet-stage1"
OVERLAY_STAGE="${mios_overlay_stage:-}"
case "$OVERLAY_STAGE" in
    checkout|realize) ;;
    *) echo "[quadlet-overlay] ERROR: mios_overlay_stage must be checkout or realize (got '$OVERLAY_STAGE')"; exit 2 ;;
esac

# The sentinel is the only gate, for both stages: realize writes it last, so a run that stopped anywhere repeats.
# Skip if sentinel is newer than the source mios.git's Containerfile
# (cheap proxy for "has the source tree changed since last overlay").
if [[ -f "$SENTINEL" && "$SENTINEL" -nt "$SRC/Containerfile" ]]; then
    echo "[quadlet-overlay] sentinel newer than mios.git -> skip ($OVERLAY_STAGE)"
    exit 0
fi
# <<< overlay-stage-gate

mios_resolve_ns() {
    SYSTEMD_PID=$(pidof systemd 2>/dev/null | tr ' ' '\n' | head -1) || SYSTEMD_PID=""
    if [[ -n "$SYSTEMD_PID" ]]; then
        NS="sudo nsenter -t $SYSTEMD_PID -a"
        echo "[quadlet-overlay] entering systemd ns (PID $SYSTEMD_PID) for systemctl calls"
    else
        NS="sudo"
        echo "[quadlet-overlay] WARN: systemd PID not found -- systemctl calls may fail"
    fi
}

mios_sync_env() {
    if [[ -x /usr/libexec/mios/system-sync-env.sh ]]; then
        echo "[quadlet-overlay] generating /etc/mios/install.env via mios-sync-env"
        sudo /usr/libexec/mios/system-sync-env.sh 2>&1 | sed 's/^/[quadlet-overlay]   /' || \
            echo "[quadlet-overlay] WARN: mios-sync-env exited non-zero (install.env may be stale)"
    fi
    return 0
}

# >>> overlay-stage-checkout
# Stage 1 (checkout). It reloads, links, renders and starts nothing: Podman's Quadlet generator turns every
# checked-out .container into a unit at the next daemon-reload or guest boot, and most are WantedBy=multi-user.target.
if [[ "$OVERLAY_STAGE" == checkout ]]; then
echo "[quadlet-overlay] making / a git working tree of mios.git ($SRC) ..."

ORIGIN_URL="${MIOS_GIT_ORIGIN:-https://github.com/mios-dev/MiOS.git}"
ORIGIN_BRANCH="${MIOS_GIT_BRANCH:-main}"
CACHE_DIR="${MIOS_GIT_CACHE:-/var/lib/mios/git/mios.git}"

sudo mkdir -p "$(dirname "$CACHE_DIR")"

# Mark `/` AND the cache as safe git directories -- root-owned `.git`
# triggers "dubious ownership" rejection when non-root users later
# inspect state (`git -C / log`, dashboard's git panel, etc.).
sudo git config --system --add safe.directory / 2>/dev/null || \
    sudo git config --global --add safe.directory /
sudo git config --system --add safe.directory "$CACHE_DIR" 2>/dev/null || \
    sudo git config --global --add safe.directory "$CACHE_DIR"

# -- Phase A: ensure native bare-clone cache exists + is fresh ----------------
cache_state=missing
if [[ -d "$CACHE_DIR/objects" ]]; then
    cache_state=present
fi

if [[ "$cache_state" = present ]]; then
    echo "[overlay] refreshing native cache: $CACHE_DIR (origin=$ORIGIN_URL)"
    if ! timeout 60 sudo git -C "$CACHE_DIR" fetch --depth=1 origin "$ORIGIN_BRANCH" 2>&1 | tail -3; then
        echo "[overlay] WARN: cache fetch failed (or timed out) -- proceeding with stale cache"
    fi
else
    # Cold cache. Try direct origin clone first (network-only path; pure
    # ext4 destination, no DrvFs round-trips). Both probe + clone are
    # bounded by `timeout` so a hung DNS / unreachable proxy can't stall
    # the whole bootstrap; the /mnt/m fallback below is the offline path.
    cache_populated=0
    if timeout 10 git ls-remote --exit-code --heads "$ORIGIN_URL" "$ORIGIN_BRANCH" >/dev/null 2>&1; then
        echo "[overlay] populating native cache via direct clone of $ORIGIN_URL"
        if timeout 120 sudo git clone --bare --depth=1 --branch="$ORIGIN_BRANCH" "$ORIGIN_URL" "$CACHE_DIR" 2>&1 | tail -3; then
            cache_populated=1
        else
            echo "[overlay] WARN: direct clone failed (or timed out at 2 min); falling back to $SRC bootstrap"
        fi
    else
        echo "[overlay] origin $ORIGIN_URL unreachable (probe timed out); falling back to $SRC bootstrap"
    fi

    # Fallback: bootstrap from the operator-side mios.git checkout (one-shot
    # DrvFs read; cache then operates on native ext4 forever after).
    if [[ $cache_populated -eq 0 ]] && [[ -d "$SRC/.git" ]]; then
        echo "[overlay] bootstrap-cloning native cache from $SRC (one-shot)"
        if sudo git clone --bare --depth=1 --branch="$ORIGIN_BRANCH" "$SRC" "$CACHE_DIR" 2>&1 | tail -3; then
            sudo git -C "$CACHE_DIR" remote set-url origin "$ORIGIN_URL"
            cache_populated=1
        fi
    fi

    if [[ $cache_populated -eq 0 ]]; then
        echo "[overlay] FATAL: no source for mios.git cache (origin unreachable AND $SRC/.git missing)"
        exit 1
    fi
fi

# Preserve locally edited deployed files. The verified image pipeline performs
# the whole-system update; this optional live overlay must never discard them.
# A modified root (an earlier realize renders tracked files in place) skips only the checkout; the rest of this
# stage and the realize stage still run.
ROOT_PRESERVED=0
if sudo git -C / rev-parse --verify HEAD >/dev/null 2>&1; then
    if ! root_changes=$(sudo git -C / status --porcelain --untracked-files=no 2>&1); then
        echo "[overlay] ERROR: cannot inspect existing root checkout" >&2
        exit 1
    fi
    if [[ -n "$root_changes" ]]; then
        echo "[overlay] preserving modified root overlay; full image build remains required"
        ROOT_PRESERVED=1
    fi
fi

# >>> mios-root-checkout (exercised by tests/test_build_quadlet_overlay.ps1)
# machine-os ships these paths and mios.git tracks them. MiOS owns them (MiOS-DEV == MiOS: identity, time sync, the
# bound-image store, the WSL boot/user/automount config), so each one git would refuse to overwrite is backed up, moved
# aside and replaced by the checkout. os-release and the rpc_pipefs unit stay rpm-owned: `rpm -V` reports them and a
# dnf update could rewrite them; MiOS-DEV is replaced through machine-os, never dnf-updated. Any other path refuses.
mios_root_overlap=(etc/chrony.conf etc/wsl.conf usr/lib/os-release
    usr/lib/systemd/system/var-lib-nfs-rpc_pipefs.mount usr/share/containers/storage.conf)

# 0 when a container store under root $1 already holds images or layers: they would then mount under MiOS's
# storage.conf (overlay metacopy=on,userxattr) instead of the trusted.* xattrs they were written with.
mios_store_has_content() {
    local base="${1%/}" store first
    for store in "$base/var/lib/containers/storage" "$base"/home/*/.local/share/containers/storage "$base/root/.local/share/containers/storage"; do
        [[ -d "$store" ]] || continue
        # Layers are 64-hex directories; `l` (short links) and dotfiles such as .has-mount-program are bookkeeping.
        first=$(find "$store/overlay" -mindepth 1 -maxdepth 1 -type d -regextype posix-extended -regex '.*/[0-9a-f]{64}' -print -quit 2>/dev/null)
        [[ -n "$first" ]] && return 0
        if [[ -s "$store/overlay-images/images.json" && "$(tr -d '[:space:]' < "$store/overlay-images/images.json")" != "[]" ]]; then
            return 0
        fi
    done
    if [[ -z "$base" ]] && command -v podman >/dev/null 2>&1; then
        [[ -n "$(timeout 30 podman images -q 2>/dev/null)" ]] && return 0
    fi
    return 1
}

# Puts every path in "$@" back from backup $2 under root $1; a path that exists again keeps its original in the backup.
mios_root_restore() {
    local base="$1" backup="$2" p
    shift 2
    for p in "$@"; do
        if [[ -e "$base/$p" || -L "$base/$p" ]]; then
            echo "[overlay] WARN: $p exists again; its original stays at $backup/files/$p"
        else
            sudo mkdir -p "$(dirname "$base/$p")" && sudo mv "$backup/files/$p" "$base/$p" && echo "[overlay] restored $p"
        fi
    done
}

# Checks out $2 (FETCH_HEAD) into root $1, or fast-forwards an existing checkout. It fails closed: a path off the
# known list, or a populated container store, refuses with nothing moved; a failed checkout restores what it moved.
mios_root_checkout() {
    local root="$1" ref="$2" base="${1%/}" p k known rc stamp backup meta
    local -a conflicts=() unknown=() moved=()
    local -A tracked=()
    if ! sudo git -C "$root" rev-parse --verify -q "$ref^{commit}" >/dev/null; then
        echo "[overlay] ERROR: $ref is not a commit in $root; nothing was moved"
        return 6
    fi
    # Exactly what git would refuse: paths the target tracks that exist on disk and are not tracked yet.
    while IFS= read -r -d '' p; do tracked["$p"]=1; done < <(sudo git -C "$root" ls-files -z 2>/dev/null)
    while IFS= read -r -d '' p; do
        [[ -n "${tracked[$p]:-}" ]] && continue
        if [[ -e "$base/$p" || -L "$base/$p" ]]; then conflicts+=("$p"); fi
    done < <(sudo git -C "$root" ls-tree -r -z --name-only "$ref")
    for p in "${conflicts[@]}"; do
        known=0
        for k in "${mios_root_overlap[@]}"; do if [[ "$p" == "$k" ]]; then known=1; break; fi; done
        (( known )) || unknown+=("$p")
    done
    if (( ${#unknown[@]} )); then
        echo "[overlay] ERROR: the checkout would overwrite files that are not on the known machine-os overlap list; nothing was moved:"
        printf '[overlay]   %s\n' "${unknown[@]}"
        echo "[overlay] REMEDY: ${MIOS_BUILDER_DISTRO:-MiOS-DEV} holds files from an earlier incomplete overlay; re-provision it (podman machine rm ${MIOS_BUILDER_DISTRO:-MiOS-DEV}, then re-run the installer)"
        return 4
    fi
    for p in "${conflicts[@]}"; do
        if [[ "$p" == usr/share/containers/storage.conf ]] && mios_store_has_content "$root"; then
            echo "[overlay] ERROR: the container store already holds images or layers; MiOS's storage.conf (overlay metacopy=on,userxattr) would change how they mount. Nothing was moved."
            return 5
        fi
    done
    if (( ${#conflicts[@]} )); then
        stamp=$(date -u +%Y%m%dT%H%M%SZ)
        backup="$base/var/lib/mios/overlay-backup/$stamp-$$"
        if ! sudo install -d -m 0700 "$backup/files"; then
            echo "[overlay] ERROR: cannot create the private backup $backup; nothing was moved"
            return 6
        fi
        for p in "${conflicts[@]}"; do
            meta="$(sudo stat -c '%U:%G %a %s' "$base/$p") $(sudo sha256sum "$base/$p" | cut -d' ' -f1)"
            if sudo mkdir -p "$backup/files/$(dirname "$p")" && sudo mv "$base/$p" "$backup/files/$p"; then
                moved+=("$p")
                printf '%s %s\n' "$meta" "$p" | sudo tee -a "$backup/MANIFEST" >/dev/null
                echo "[overlay] moved machine-os $p aside to $backup ($meta)"
            else
                echo "[overlay] ERROR: cannot move $p aside; restoring"
                mios_root_restore "$base" "$backup" "${moved[@]}"
                return 6
            fi
        done
    fi
    if sudo git -C "$root" rev-parse --verify -q HEAD >/dev/null; then
        sudo git -C "$root" merge --ff-only "$ref"
        rc=$?
    else
        echo "[overlay] $root has no checkout yet; checking out $ref"
        sudo git -C "$root" checkout --detach "$ref"
        rc=$?
    fi
    if (( rc != 0 )); then
        echo "[overlay] ERROR: checkout of $ref into $root failed (rc=$rc)"
        if (( ${#moved[@]} )); then mios_root_restore "$base" "$backup" "${moved[@]}"; fi
        return "$rc"
    fi
    return 0
}
# <<< mios-root-checkout

if (( ! ROOT_PRESERVED )); then
# -- Phase B: ensure / is a git working tree pointing at the native cache -----
echo "[overlay] making / a git working tree of mios.git ($CACHE_DIR)"
sudo git -C / init -b "$ORIGIN_BRANCH" 2>&1 | head -1 || true
sudo git -C / config --bool core.fileMode false
sudo git -C / config --bool core.autocrlf false
sudo git -C / config --bool core.symlinks true
sudo git -C / remote remove origin 2>/dev/null || true
sudo git -C / remote add origin "$CACHE_DIR"

# -- Phase C: fast-forward an existing clean root; preserve all local edits -----
echo "[overlay] git -C / fetch origin $ORIGIN_BRANCH (from native cache) ..."
fetch_out=$(sudo git -C / fetch --depth=1 origin "$ORIGIN_BRANCH" 2>&1)
fetch_rc=$?
echo "$fetch_out" | tail -3
if [[ $fetch_rc -ne 0 ]]; then
    echo "[overlay] ERROR: git fetch failed (rc=$fetch_rc)"
fi
if [[ $fetch_rc -ne 0 ]]; then exit "$fetch_rc"; fi
# A root left at "git init, no HEAD" by an earlier failed run resumes here: nothing is tracked, so the guard above
# had nothing to preserve, and the checkout picks up where it stopped.
mios_root_checkout / FETCH_HEAD || exit $?
fi

count=$(sudo git -C / ls-tree -r --name-only HEAD 2>/dev/null | wc -l)
echo "[quadlet-overlay] / now contains $count tracked mios.git files"
echo "[quadlet-overlay] / HEAD: $(sudo git -C / rev-parse --short HEAD 2>/dev/null)"

# Restore the executable bit on MiOS scripts. mios.git is authored on Windows
# where git core.filemode is off, so the checkout to / lands libexec/bin scripts
# as 0644 -- systemd ExecStart then 203/EXECs "Permission denied" (
# hermes-agent + cdi-detect + every firstboot failed this way). chmod +x the
# script trees; data files (py/json/yaml/md) stay untouched.
echo "[quadlet-overlay] restoring +x on MiOS scripts (Windows git checkout drops it)"
sudo chmod -R +x /usr/libexec/mios/ 2>/dev/null || true
sudo find /usr/lib/mios -type f \( -name "*.sh" -o -name "mios-*" \) ! -name "*.py" ! -name "*.json" ! -name "*.yaml" ! -name "*.md" -exec chmod +x {} + 2>/dev/null || true
sudo find /usr/bin /usr/local/bin -maxdepth 1 -name "mios-*" -type f -exec chmod +x {} + 2>/dev/null || true

# Sanity: the smoke test expects /usr/share/mios. If git reset
# succeeded but the dir isn't there, surface that loudly so we
# don't silently ship a half-applied overlay.
if [[ ! -d /usr/share/mios ]]; then
    echo "[quadlet-overlay] ERROR: /usr/share/mios still missing after git reset"
    echo "[quadlet-overlay]   tracked usr/share/mios entries in HEAD:"
    sudo git -C / ls-tree -r --name-only HEAD 2>/dev/null | grep '^usr/share/mios/' | head -5 || true
    echo "[quadlet-overlay]   filesystem state of /usr/share:"
    ls -ld /usr/share/mios 2>&1 || true
    ls -la /usr/share/ 2>&1 | head -10 || true
fi

sudo ln -sf usr/share/mios/mios.toml             /mios.toml             2>/dev/null || true
sudo ln -sf usr/share/mios/configurator/mios.html /configurator.html  2>/dev/null || true
echo "[quadlet-overlay] root symlinks: /mios.toml, /configurator.html"

if [[ -r /tools/lib/userenv.sh ]]; then
    sudo install -D -m 0755 /tools/lib/userenv.sh /usr/lib/mios/userenv.sh \
        && echo "[quadlet-overlay] deployed env-bridge resolver -> /usr/lib/mios/userenv.sh"
fi
mios_sync_env

mios_resolve_ns
echo "[quadlet-overlay] realizing sysusers / tmpfiles (the realize stage reloads systemd, after the render) ..."
$NS systemd-sysusers 2>&1 | tail -3 || true
$NS systemd-tmpfiles --create 2>&1 | tail -3 || true
sudo mkdir -p "$(dirname "$STAGE1_MARKER")" && sudo touch "$STAGE1_MARKER"
echo "[quadlet-overlay] checkout stage done: nothing was reloaded, linked, rendered or started"
exit 0
fi
# <<< overlay-stage-checkout

# >>> overlay-stage-realize
# Stage 2 (realize), after the native catalog installed the renderer. Every step must exit 0: the ERR trap names the
# failed line and command, and the sentinel, written last, is never reached.
set -eE
trap '_mios_rc=$?; if (( BASH_SUBSHELL == 0 )); then echo "[quadlet-overlay] ERROR: realize stopped at line $LINENO (exit $_mios_rc): $BASH_COMMAND; the overlay is not sealed and the next run repeats this stage"; exit 7; fi' ERR

if [[ -e "$STAGE1_MARKER" ]]; then
    echo "[quadlet-overlay] realize: the checkout stage ran in this guest boot"
else
    echo "[quadlet-overlay] WARN: $STAGE1_MARKER is missing: the guest restarted after the checkout stage; units generated from unrendered Quadlets are stopped before the render"
fi

# Render failure is fatal (exit 3, thrown by the caller): a unit started with an unrendered ${MIOS_*} reads it literally (task_3426).
RENDERER=/usr/libexec/mios/mios-render-quadlets
RENDERER_TARGET=$(readlink -f "$RENDERER" 2>/dev/null) || RENDERER_TARGET=""
echo "[quadlet-overlay] renderer: $RENDERER -> ${RENDERER_TARGET:-missing}"
if [[ "$RENDERER_TARGET" != /usr/bin/mios-render-quadlets || ! -x "$RENDERER_TARGET" ]]; then
    echo "[quadlet-overlay] ERROR: $RENDERER must resolve to the native /usr/bin/mios-render-quadlets from the catalog; nothing was rendered or started"
    exit 3
fi

mios_sync_env
mios_resolve_ns

# >>> quadlet-unit-cycle
# A guest boot or daemon-reload since the checkout stage lets the Quadlet generator make units from unrendered
# sources, which then hold literal ${MIOS_*} values. Those units are stopped before the render and started after it.
STOPPED_UNITS=()
# $1 = "system" or a user manager's UID; prints the systemctl command line for that manager.
mios_unit_ctl() {
    local name
    if [[ "$1" == system ]]; then echo "$NS systemctl"; return 0; fi
    name=$(getent passwd "$1" | cut -d: -f1) || return 1
    [[ -n "$name" ]] || return 1
    echo "$NS runuser -u $name -- env XDG_RUNTIME_DIR=/run/user/$1 systemctl --user"
}
# $1 = manager; prints "unit source" for each active, activating or failed unit generated from a Quadlet source
# (/usr/share/containers/systemd, its users/ and the /etc copies), plus mios-ai-firstboot.service.
mios_quadlet_units_running() {
    local ctl listing u src
    ctl=$(mios_unit_ctl "$1") || return 1
    listing=$($ctl list-units --all --plain --no-legend --type=service --state=active,activating,failed) || return 1
    while read -r u _; do
        [[ -n "$u" ]] || continue
        src=$($ctl show -p SourcePath --value "$u") || return 1
        case "$src" in
            /usr/share/containers/systemd/*|/etc/containers/systemd/*) echo "$u $src" ;;
            *) if [[ "$u" == mios-ai-firstboot.service ]]; then echo "$u ${src:-unit-file}"; fi ;;
        esac
    done <<< "$listing"
    return 0
}
# $1 = manager, $2 = required|optional (a user manager that cannot be listed is reported, not fatal).
mios_stop_unrendered() {
    local manager="$1" ctl found u src
    if ! ctl=$(mios_unit_ctl "$manager") || ! found=$(mios_quadlet_units_running "$manager"); then
        if [[ "$2" == optional ]]; then
            echo "[quadlet-overlay] WARN: cannot list the units of user manager $manager; its Quadlet units were not checked"
            return 0
        fi
        echo "[quadlet-overlay] ERROR: cannot list the units of the $manager manager"
        return 1
    fi
    while read -r u src; do
        [[ -n "$u" ]] || continue
        echo "[quadlet-overlay] stopping $u ($manager manager, from $src) before the render"
        $ctl stop "$u" || { echo "[quadlet-overlay] ERROR: cannot stop $u"; return 1; }
        STOPPED_UNITS+=("$manager $u")
    done <<< "$found"
    return 0
}
mios_restart_stopped() {
    local entry manager u ctl
    for entry in "${STOPPED_UNITS[@]}"; do
        manager="${entry%% *}"; u="${entry#* }"
        ctl=$(mios_unit_ctl "$manager")
        if [[ "$manager" != system ]]; then $ctl daemon-reload; fi
        echo "[quadlet-overlay] starting $u ($manager manager) again, now rendered"
        $ctl start --no-block "$u"
    done
    return 0
}
# <<< quadlet-unit-cycle

mios_stop_unrendered system required
for _uid in $($NS systemctl list-units --plain --no-legend --state=active 'user@*.service' 2>/dev/null | sed -n 's/^user@\([0-9][0-9]*\)\.service.*/\1/p'); do
    mios_stop_unrendered "$_uid" optional
done

[[ -x /automation/34-render-quadlets.sh ]] || { echo "[quadlet-overlay] ERROR: /automation/34-render-quadlets.sh not found"; exit 3; }
echo "[quadlet-overlay] rendering Quadlet \${MIOS_*} placeholders via automation/34-render-quadlets.sh"
sudo /automation/34-render-quadlets.sh 2>&1 | sed 's/^/[quadlet-overlay]   /' || \
    { echo "[quadlet-overlay] ERROR: 34-render-quadlets.sh failed; no unit was started"; exit 3; }

echo "[quadlet-overlay] realizing sysusers / tmpfiles / daemon-reload ..."
$NS systemd-sysusers 2>&1 | tail -3 || true
$NS systemd-tmpfiles --create 2>&1 | tail -3 || true
# This reload runs the Quadlet generator on the rendered sources; a failed reload would keep the unrendered units.
$NS systemctl daemon-reload 2>&1 | tail -3
mios_restart_stopped

echo "[quadlet-overlay] setting wsl.conf [boot].systemd=true + [user].default=<the [identity].username login>"
if ! grep -q '^\[boot\]' /etc/wsl.conf 2>/dev/null; then
    printf '\n[boot]\nsystemd=true\n' | sudo tee -a /etc/wsl.conf >/dev/null
    echo "[quadlet-overlay] /etc/wsl.conf: appended [boot] systemd=true"
elif ! grep -qE '^[[:space:]]*systemd[[:space:]]*=[[:space:]]*true[[:space:]]*$' /etc/wsl.conf 2>/dev/null; then
    if grep -qE '^[[:space:]]*systemd[[:space:]]*=' /etc/wsl.conf 2>/dev/null; then
        sudo sed -i 's|^[[:space:]]*systemd[[:space:]]*=.*|systemd=true|' /etc/wsl.conf
        echo "[quadlet-overlay] /etc/wsl.conf: rewrote systemd=<other> to systemd=true under [boot]"
    else
        sudo sed -i '/^\[boot\]/a systemd=true' /etc/wsl.conf
        echo "[quadlet-overlay] /etc/wsl.conf: inserted systemd=true under existing [boot]"
    fi
else
    echo "[quadlet-overlay] /etc/wsl.conf: [boot] systemd=true already set"
fi
# The default login is the vendor/host [identity].username through MiOS's identity guard (no literal name).
mios_login=$(python3 -c "import sys,pwd; sys.path.insert(0,'/usr/lib/mios'); import mios_toml as m; n=str((m.base_view().get('identity') or {}).get('username') or '').strip(); p={e.pw_name: e for e in pwd.getpwall()}.get(n); print(n) if p and p.pw_uid != 0 and p.pw_uid >= m._uid_min() and not p.pw_shell.endswith(('nologin', 'false')) else sys.exit('MiOS identity: the vendor/host [identity].username %r is not a login account here (missing, root, a system uid below UID_MIN, or no login shell)' % n)") || mios_login=""
if [ -n "$mios_login" ]; then
    if ! grep -q '^\[user\]' /etc/wsl.conf 2>/dev/null; then
        printf '\n[user]\ndefault=%s\n' "$mios_login" | sudo tee -a /etc/wsl.conf >/dev/null
        echo "[quadlet-overlay] /etc/wsl.conf: appended [user] default=$mios_login"
    elif ! grep -qE '^[[:space:]]*default[[:space:]]*=' /etc/wsl.conf 2>/dev/null; then
        sudo sed -i "/^\[user\]/a default=$mios_login" /etc/wsl.conf
        echo "[quadlet-overlay] /etc/wsl.conf: inserted default=$mios_login under existing [user]"
    else
        # Fill only: an existing default is never rewritten here, so mios.git's tracked etc/wsl.conf stays clean (R5).
        echo "[quadlet-overlay] /etc/wsl.conf: [user] default already set; left as it is"
    fi
else
    echo "[quadlet-overlay] WARN: no usable MiOS login for [identity].username; wsl.conf [user].default left as it is"
fi

# The login (uid 1000): MiOS groups, container ID ranges and linger. "mios" is the system account sysusers made.
sudo env MIOS_LIVE_APPLY=1 bash /automation/11-user.sh 2>&1 | sed 's/^/[quadlet-overlay]   /' \
    || echo "[quadlet-overlay] WARN: automation/11-user.sh failed"

if [[ -d /var/lib/flatpak/exports/share/applications ]]; then
    for _df in /var/lib/flatpak/exports/share/applications/*.desktop; do
        [[ -f "$_df" ]] || continue
        _base=$(basename "$_df")
        if [[ ! -e "/usr/share/applications/$_base" ]]; then
            if sudo ln -sf "$_df" "/usr/share/applications/$_base" 2>/dev/null; then
                echo "[quadlet-overlay]   linked flatpak desktop: $_base"
            else
                echo "[quadlet-overlay]   WARN: could not link flatpak desktop: $_base"
            fi
        fi
    done
    sudo update-desktop-database /usr/share/applications/ 2>/dev/null || true
fi

# Enabled only now, after the render: both start at the next guest boot.
sudo install -d -m 0755 /usr/lib/systemd/system/multi-user.target.wants 2>/dev/null || true
sudo ln -sf ../mios-ai-firstboot.service /usr/lib/systemd/system/multi-user.target.wants/mios-ai-firstboot.service 2>/dev/null \
    && echo "[quadlet-overlay] mios-ai-firstboot enabled via .wants symlink (runs on first boot)" \
    || echo "[quadlet-overlay] WARN: could not symlink mios-ai-firstboot.service"

sudo install -d -m 0755 /etc/systemd/user/default.target.wants 2>/dev/null || true
sudo ln -sf /usr/lib/systemd/user/mios-launcher.service /etc/systemd/user/default.target.wants/mios-launcher.service 2>/dev/null \
    && echo "[quadlet-overlay] mios-launcher (OS-control broker) enabled via global user .wants symlink" \
    || echo "[quadlet-overlay] WARN: could not symlink mios-launcher.service"

NATIVE_SET=(cockpit.socket mios-cdi-detect.service nvidia-cdi-refresh.path)

QUADLET_AUTOSTART=( __MIOS_QUADLET_AUTOSTART__ )
QUADLET_OPTIN=( __MIOS_QUADLET_OPTIN__ )

# Daemon-reload so the Quadlet generator regenerates units from the
# latest .container files in /etc/containers/systemd/ +
# /usr/share/containers/systemd/ -- the bootc-deployed root may
# carry newer ones than the live systemd state.
$NS systemctl daemon-reload 2>&1 | grep -vE 'created symlink' || true

# Belt-and-suspenders reload, then enable each unit DIRECTLY. The previous
# `list-unit-files | grep` gate gave a FALSE "not present" for units checked out
# in this same overlay pass (mios-ai-firstboot.service was on disk +
# /usr/lib/systemd/system writable, but the gate skipped it so the AI never
# auto-provisioned). enable is the authoritative existence check.
$NS systemctl daemon-reload 2>/dev/null || true
for svc in "${NATIVE_SET[@]}"; do
    # timeout 30: belt-and-suspenders so a single unit that blocks on a
    # transitional bus can never wedge the whole install (long oneshots like
    # mios-ai-firstboot must NOT be in NATIVE_SET -- see note above). A unit that
    # exceeds 30s is treated as a non-fatal skip; its Quadlet Restart= / the
    # first-boot .wants symlink handle it later.
    if $NS timeout 30 systemctl enable --now "$svc" >/dev/null 2>&1; then
        echo "[quadlet-overlay] enabled $svc"
    else
        echo "[quadlet-overlay] skip $svc (enable failed/timed out -- unit absent or start error; non-fatal)"
    fi
done

# Start the autostart set + any opt-in extras. `--no-block` so the
# overlay returns immediately; each Quadlet pulls/starts in parallel
# via systemd's job queue. Restart=on-failure (set per-Quadlet) covers
# the retry on transient image-pull failures.
for svc in "${QUADLET_AUTOSTART[@]}" "${QUADLET_OPTIN[@]}"; do
    if $NS systemctl cat "$svc" >/dev/null 2>&1; then
        echo "[quadlet-overlay] start --no-block $svc (Quadlet-generated)"
        $NS systemctl start --no-block "$svc" 2>&1 | grep -vE 'created symlink' || true
    else
        echo "[quadlet-overlay] skip $svc (Quadlet not yet rendered or pruned)"
    fi
done

echo "[quadlet-overlay] running canonical fetchers (fonts + oh-my-posh + xrdp Enhanced Session)..."
for script in /automation/56-fonts.sh \
              /automation/35-xrdp-enhanced-session.sh \
              /automation/62-oh-my-posh.sh; do
    if [[ -x "$script" ]]; then
        echo "[quadlet-overlay] => $script"
        # Stream live (line-buffered), drop only bash -x trace lines -- no `tail`
        # so long fetchers show continuous progress instead of a silent gap.
        sudo stdbuf -oL bash "$script" 2>&1 | grep --line-buffered -vE '^\+ |^\+\+' || true
    fi
done

install_gnome_flatpaks() {
echo "[quadlet-overlay] installing GNOME Flatpaks for WSLg portal (one-time, ~600MB)..."
sudo install -d -m 0700 -o root -g root /run/user/0 2>/dev/null || true
export XDG_RUNTIME_DIR=/run/user/0
unset DBUS_SESSION_BUS_ADDRESS 2>/dev/null || true
sudo install -d -m 0755 /var/lib/flatpak
sudo flatpak remote-add --system --if-not-exists flathub \
    https://dl.flathub.org/repo/flathub.flatpakrepo 2>/dev/null || true
sudo flatpak remote-add --system --if-not-exists flathub-beta \
    https://flathub.org/beta-repo/flathub-beta.flatpakrepo 2>/dev/null || true
sudo flatpak remote-add --system --if-not-exists fedora \
    oci+https://registry.fedoraproject.org 2>/dev/null || true
# gnome-nightly: where the modern Nautilus lives (org.gnome.Nautilus.Devel).
# Flathub's org.gnome.Nautilus is EOL on GNOME 3.28; Fedora flatpak
# registry doesn't carry Nautilus at all. The Devel build tracks
# current GNOME with modern libadwaita CSS / decorations.
sudo flatpak remote-add --system --if-not-exists gnome-nightly \
    https://nightly.gnome.org/gnome-nightly.flatpakrepo 2>/dev/null || true
# "enable all beta/preview/testing repositories
# for all fedora sources". Enable updates-testing dnf repo so we
# always get the freshest Fedora packages (fixes lag in Mesa /
# libadwaita / gnome-* / etc. landing on stable).
sudo dnf config-manager setopt updates-testing.enabled=1 2>/dev/null || true
# Refresh the appstream index so the install loop below can resolve
# the app IDs. Without this step `flatpak install` errors with
# "Nothing matches <ref> in remote <remote>" on a fresh remote.
for _remote in flathub flathub-beta fedora gnome-nightly; do
    echo "[quadlet-overlay] appstream update: ${_remote}"
    sudo env FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 \
        flatpak update --system --appstream "$_remote" 2>&1 || \
        echo "[quadlet-overlay] WARN: appstream update failed: ${_remote}"
done
declare -A FLATPAK_SHORT=(
    [app.devsuite.Ptyxis]=ptyxis
    [gnome-nightly:org.gnome.Nautilus.Devel]=nautilus
    [com.github.tchx84.Flatseal]=flatseal
    [fedora:org.gnome.Epiphany]=epiphany
    [com.vscodium.codium]=codium
    [com.mattjakeman.ExtensionManager]=extension-manager
)
# Defensive cleanup: if the prior install left a gnome-software flatpak
# wrapper at /usr/local/bin/gnome-software, remove it so the dnf-installed
# /usr/bin/gnome-software (from [packages.gnome-core-apps]) takes
# precedence on PATH.
if [[ -f /usr/local/bin/gnome-software ]] && grep -q 'flatpak.*org.gnome.Software\|flatpak-launch.*org.gnome.Software' /usr/local/bin/gnome-software 2>/dev/null; then
    sudo rm -f /usr/local/bin/gnome-software
    echo "[quadlet-overlay] removed legacy /usr/local/bin/gnome-software flatpak wrapper (now installed via dnf)"
fi
# Also clean up the OLD flathub Nautilus / Epiphany if a prior install
# pulled the EOL versions -- they conflict with the fedora-remote
# versions on the same app id.
for _eol in org.gnome.Nautilus org.gnome.Epiphany; do
    if flatpak info --system "$_eol" >/dev/null 2>&1; then
        _origin=$(flatpak info --system "$_eol" 2>/dev/null | awk -F': *' '/^Origin:/ {print $2; exit}')
        if [[ "$_origin" == "flathub" ]]; then
            sudo flatpak uninstall --system --noninteractive --assumeyes "$_eol" 2>&1 | tail -2 || true
            echo "[quadlet-overlay] uninstalled EOL flathub $_eol (will reinstall from fedora remote)"
        fi
    fi
done
for keyref in "${!FLATPAK_SHORT[@]}"; do
    # Split "remote:appid" form; default to flathub when no prefix.
    if [[ "$keyref" == *:* ]]; then
        remote="${keyref%%:*}"
        ref="${keyref#*:}"
    else
        remote="flathub"
        ref="$keyref"
    fi
    if ! flatpak list --system --app --columns=application 2>/dev/null | grep -qx "$ref"; then
        # sudo prefix bypasses polkit's "Deploy not allowed for user"
        # gate on a fresh dev VM where polkit auth hasn't been
        # established yet. The sudoers drop-in below grants
        # passwordless sudo for the dev user, so this is silent.
        sudo flatpak install --system --noninteractive --assumeyes --or-update "$remote" "$ref" \
            2>&1 | grep -E '^(Installing|Updating|Already|Error|Warning)' || true
    fi
    short="${FLATPAK_SHORT[$keyref]}"
    if [[ -n "$short" ]] \
       && { [[ ! -e "/usr/local/bin/$short" ]] \
            || ! grep -q '/usr/libexec/mios/flatpak-launch' "/usr/local/bin/$short" 2>/dev/null; }
    then
        sudo tee "/usr/local/bin/$short" >/dev/null <<WRAPPER
#!/bin/sh
# /usr/local/bin/$short -- MiOS shim for the $ref flatpak.
# Generated by mios-bootstrap/build-mios.ps1 :: Invoke-MiosQuadletOverlay.
if [ -x /usr/libexec/mios/flatpak-launch ]; then
    exec /usr/libexec/mios/flatpak-launch $ref "\$@"
fi
exec flatpak run --system $ref "\$@"
WRAPPER
        sudo chmod 0755 "/usr/local/bin/$short"
    fi
done
}

# The sudoers grant goes to the vendor/host [identity].username login through MiOS's identity guard, never uid 1000.
DEV_USER=$(python3 -c "import sys,pwd; sys.path.insert(0,'/usr/lib/mios'); import mios_toml as m; n=str((m.base_view().get('identity') or {}).get('username') or '').strip(); p={e.pw_name: e for e in pwd.getpwall()}.get(n); print(n) if p and p.pw_uid != 0 and p.pw_uid >= m._uid_min() and not p.pw_shell.endswith(('nologin', 'false')) else sys.exit('MiOS identity: the vendor/host [identity].username %r is not a login account here (missing, root, a system uid below UID_MIN, or no login shell)' % n)") || DEV_USER=""
if [[ -z "$DEV_USER" ]]; then
    echo "[quadlet-overlay] WARN: no usable MiOS login for [identity].username; sudoers drop-in not written"
elif [[ ! -f /etc/sudoers.d/00-mios-dev ]]; then
    # The bytes MiOS tracks in etc/sudoers.d/00-mios-dev: the login's rule only. The dev VM is single-tenant on
    # Windows and the operator already has host admin, so passwordless sudo for the login is no weaker than that.
    printf '%s ALL=(ALL) NOPASSWD: ALL\n' "$DEV_USER" | sudo tee /etc/sudoers.d/00-mios-dev >/dev/null
    sudo chmod 0440 /etc/sudoers.d/00-mios-dev
    sudo visudo -c -f /etc/sudoers.d/00-mios-dev >/dev/null \
        && echo "[quadlet-overlay] sudoers drop-in installed for $DEV_USER" \
        || { echo "[quadlet-overlay] WARN: sudoers drop-in failed visudo check; removing"; sudo rm -f /etc/sudoers.d/00-mios-dev; }
fi

# An installer-written /etc/sudoers.d/00-mios-dev (the old generated header, which also granted mios) goes back to
# the checkout's tracked bytes, so the file is clean again and carries only what MiOS grants. The tracked bytes are
# checked by visudo before they replace anything, and any failure puts the original back, so sudo is never locked
# out. A file without that header, or one that already matches the checkout, is left as it is.
mios_restore_dev_sudoers() {
    local drop=/etc/sudoers.d/00-mios-dev rel=etc/sudoers.d/00-mios-dev before='' after='' tmp='' keep=''
    [[ -f "$drop" ]] || return 0
    if ! sudo git -C / cat-file -e "HEAD:$rel" 2>/dev/null; then
        echo "[quadlet-overlay] $drop left as it is (not tracked by the checkout)"; return 0
    fi
    if sudo git -C / diff --quiet HEAD -- "$rel" 2>/dev/null; then
        echo "[quadlet-overlay] $drop already matches the checkout"; return 0
    fi
    if [[ "$(sudo head -n 1 "$drop")" != '# MiOS-DEV passwordless sudo. Generated by Invoke-MiosQuadletOverlay.' ]]; then
        echo "[quadlet-overlay] $drop left as it is (not installer-written)"; return 0
    fi
    before=$(sudo sha256sum "$drop" | cut -d' ' -f1)
    tmp=$(sudo mktemp) && keep=$(sudo mktemp) && sudo cp -p "$drop" "$keep" \
        || { echo "[quadlet-overlay] WARN: no scratch file for the $drop check; left as it is"; sudo rm -f "$tmp" "$keep"; return 0; }
    if sudo chmod 0440 "$tmp" && sudo git -C / show "HEAD:$rel" | sudo tee "$tmp" >/dev/null && sudo visudo -c -f "$tmp" >/dev/null 2>&1; then
        if sudo git -C / checkout HEAD -- "$rel" && sudo chown root:root "$drop" && sudo chmod 0440 "$drop" && sudo visudo -c -f "$drop" >/dev/null 2>&1; then
            after=$(sudo sha256sum "$drop" | cut -d' ' -f1)
            echo "[quadlet-overlay] $drop restored to the checkout's tracked bytes (sha256 $before -> $after)"
        else
            sudo cp -p "$keep" "$drop"
            echo "[quadlet-overlay] WARN: restoring $drop failed; the original is back (sha256 $before)"
        fi
    else
        echo "[quadlet-overlay] WARN: the checkout's $rel does not pass visudo -c; $drop left as it is (sha256 $before)"
    fi
    sudo rm -f "$tmp" "$keep"
    if [[ -n "$DEV_USER" ]] && ! sudo -u "$DEV_USER" sudo -n true 2>/dev/null; then
        echo "[quadlet-overlay] WARN: $DEV_USER can no longer run sudo; as root (wsl.exe -d <distro> -u root) check $drop with visudo -c and restore it"
    fi
}
mios_restore_dev_sudoers

_mios_pw='__MIOS_LOGIN_PASSWORD__'
_mios_pw_hash='__MIOS_LOGIN_PASSWORD_HASH__'
# The operator's credential goes to the MiOS login only. The mios service account logs in with no password
# (its terminals carry their own credential), so its password stays locked, on every run and on existing guests.
if [[ -z "$DEV_USER" ]]; then
    echo "[quadlet-overlay] WARN: no usable MiOS login for [identity].username; the operator's credential was not applied"
elif [[ -n "$_mios_pw_hash" ]]; then
    printf '%s:%s\n' "$DEV_USER" "$_mios_pw_hash" | sudo chpasswd -e 2>&1 \
        && echo "[quadlet-overlay] $DEV_USER password hash applied" \
        || echo "[quadlet-overlay] WARN: chpasswd -e for $DEV_USER failed"
else
    printf '%s:%s\n' "$DEV_USER" "$_mios_pw" | sudo chpasswd 2>&1 \
        && echo "[quadlet-overlay] $DEV_USER password set" \
        || echo "[quadlet-overlay] WARN: chpasswd for $DEV_USER failed"
fi
if id mios >/dev/null 2>&1; then
    sudo usermod -L mios 2>&1 \
        && echo "[quadlet-overlay] mios password locked" \
        || echo "[quadlet-overlay] WARN: usermod -L mios failed"
fi
# The mios service account has no root. MiOS's sysusers no longer put it in wheel, but sysusers never removes a
# membership, and the old seed wrote it a sudoers rule; guests set up before that lose both here, each logged.
if id -nG mios 2>/dev/null | tr ' ' '\n' | grep -qx wheel; then
    sudo gpasswd -d mios wheel >/dev/null 2>&1 \
        && echo "[quadlet-overlay] mios removed from wheel" \
        || echo "[quadlet-overlay] WARN: gpasswd -d mios wheel failed"
fi
if [[ -e /etc/sudoers.d/10-mios-nopasswd ]]; then
    sudo rm -f /etc/sudoers.d/10-mios-nopasswd \
        && echo "[quadlet-overlay] leftover /etc/sudoers.d/10-mios-nopasswd removed" \
        || echo "[quadlet-overlay] WARN: could not remove /etc/sudoers.d/10-mios-nopasswd"
fi

if [[ -n "$_mios_pw" ]] && command -v python3 >/dev/null 2>&1; then
    if python3 - "${_mios_pw}" <<'PYVERIFY' 2>&1; then
import pty, os, sys, select, time
pw = sys.argv[1]
pid, fd = pty.fork()
if pid == 0:
    os.execvp("su", ["su", "-", "mios", "-c", "id -un"])
buf = b""
end = time.time() + 6
sent = False
while time.time() < end:
    r, _, _ = select.select([fd], [], [], 0.5)
    if r:
        try: data = os.read(fd, 4096)
        except OSError: break
        if not data: break
        buf += data
        if not sent and b"assword" in buf:
            os.write(fd, pw.encode() + b"\n"); sent = True
        if b"mios" in buf and b"su:" not in buf:
            print("[quadlet-overlay] password verify OK")
            sys.exit(0)
        if b"Authentication failure" in buf or b"incorrect password" in buf:
            print("[quadlet-overlay] password verify FAILED:", buf.decode("ascii", "ignore")[:200])
            sys.exit(1)
print("[quadlet-overlay] password verify INCONCLUSIVE:", buf.decode("ascii", "ignore")[:200])
sys.exit(2)
PYVERIFY
        :
    fi
fi

TOML_FILE="/usr/share/mios/mios.toml"
# Tool inventory: log explicitly which package manager is available so
# the operator can see why a given fallback was chosen on this host.
echo "[quadlet-overlay] package manager inventory:"
echo "[quadlet-overlay]   rpm-ostree: $(command -v rpm-ostree 2>/dev/null || echo MISSING)"
echo "[quadlet-overlay]   dnf:        $(command -v dnf 2>/dev/null || echo MISSING)"
echo "[quadlet-overlay]   dnf5:       $(command -v dnf5 2>/dev/null || echo MISSING)"
echo "[quadlet-overlay]   python3:    $(command -v python3 2>/dev/null || echo MISSING)"
echo "[quadlet-overlay]   awk:        $(command -v awk 2>/dev/null || echo MISSING)"
echo "[quadlet-overlay]   toml file:  $TOML_FILE ($([[ -f "$TOML_FILE" ]] && echo present || echo MISSING))"

if [[ -f "$TOML_FILE" ]] && command -v awk >/dev/null 2>&1; then
    parse_pkgs() {
        local toml="$1"
        # Stage 1: extract sections array
        local sections
        sections=$(awk '
            $0 == "[packages]" { in_master=1; line=""; next }
            /^\[/ && in_master { in_master=0 }
            in_master && /^[[:space:]]*sections[[:space:]]*=/ { collecting=1; line=$0 }
            in_master && collecting && NR > 1 {
                if (line != $0) line = line "\n" $0
                if ($0 ~ /\]/) {
                    sub(/^[^[]*\[/, "", line)
                    sub(/\].*$/, "", line)
                    gsub(/[[:space:]]/, "", line)
                    gsub(/,/, " ", line)
                    gsub(/"/, "", line)
                    print line
                    exit
                }
            }
        ' "$toml")
        # Stage 2: for each section, extract pkgs[] when enable != false
        local sec
        for sec in $sections; do
            awk -v target="[packages.$sec]" '
                $0 == target { in_sect=1; enable=1; collecting=0; next }
                /^\[/ && in_sect { exit }
                in_sect && /^[[:space:]]*enable[[:space:]]*=[[:space:]]*false/ { enable=0 }
                in_sect && /^[[:space:]]*pkgs[[:space:]]*=/ { collecting=1; line=$0 }
                in_sect && collecting {
                    if (line != $0) line = line "\n" $0
                    if ($0 ~ /\]/) {
                        if (enable) {
                            sub(/^[^[]*\[/, "", line)
                            sub(/\].*$/, "", line)
                            n = split(line, arr, /[,\n]/)
                            for (i=1; i<=n; i++) {
                                p = arr[i]
                                gsub(/[[:space:]]/, "", p)
                                gsub(/"/, "", p)
                                gsub(/#.*/, "", p)
                                if (p != "") print p
                            }
                        }
                        exit
                    }
                }
            ' "$toml"
        done | awk '!seen[$0]++' | tr '\n' ' '
    }

    PKG_LIST=$(parse_pkgs "$TOML_FILE")
    PKG_COUNT=$(echo "$PKG_LIST" | wc -w)
    echo "[quadlet-overlay] resolved $PKG_COUNT packages from mios.toml [packages].sections"

    if [[ $PKG_COUNT -gt 0 ]]; then
        # Try package managers in order of preference:
        # 1. rpm-ostree install (canonical on FCOS / machine-os; layered + apply-live)
        # 2. rpm-ostree usroverlay + dnf install (reset-on-deployment-switch but
        #    immediate effect; survives wsl --terminate within same boot)
        # 3. dnf install standalone (mutable-fs base or already-overlayed)
        installed_via=""
        if command -v rpm-ostree >/dev/null 2>&1; then
            echo "[quadlet-overlay] rpm-ostree install: $PKG_COUNT packages (first run 10-15 min; cached after)"
            # shellcheck disable=SC2086
            if sudo rpm-ostree install --idempotent --allow-inactive $PKG_LIST 2>&1 | tail -40; then
                installed_via="rpm-ostree"
                echo "[quadlet-overlay] rpm-ostree apply-live (best-effort, layered packages active immediately where possible)..."
                sudo rpm-ostree apply-live --allow-replacement 2>&1 | tail -10 || true
            else
                echo "[quadlet-overlay] WARN: rpm-ostree install returned non-zero, falling back to dnf"
            fi
        fi
        if [[ -z "$installed_via" ]] && command -v dnf >/dev/null 2>&1; then
            echo "[quadlet-overlay] dnf install fallback (rpm-ostree usroverlay -> dnf)..."
            echo "[quadlet-overlay] installing $PKG_COUNT packages via dnf (streaming live)..."
            sudo rpm-ostree usroverlay 2>&1 | tail -3 || true
            # Stream live (stdbuf -oL) -- do NOT pipe to `tail`: tail buffers all
            # output until the (20-40 min) transaction finishes AND masks dnf's
            # exit code (the `if` would see tail's 0 and mark success on failure).
            # shellcheck disable=SC2086
            if sudo env SYSTEMD_OFFLINE=1 stdbuf -oL -eL dnf install -y --skip-unavailable $PKG_LIST 2>&1; then
                installed_via="dnf"
            fi
        fi
        if [[ -z "$installed_via" ]] && command -v dnf5 >/dev/null 2>&1; then
            echo "[quadlet-overlay] dnf5 install fallback..."
            echo "[quadlet-overlay] installing $PKG_COUNT packages via dnf5 (streaming live)..."
            sudo rpm-ostree usroverlay 2>&1 | tail -3 || true
            # Stream live; no `tail` (see dnf note above -- buffers + masks exit).
            # shellcheck disable=SC2086
            if sudo env SYSTEMD_OFFLINE=1 stdbuf -oL -eL dnf5 install -y --skip-unavailable $PKG_LIST 2>&1; then
                installed_via="dnf5"
            fi
        fi
        if [[ -n "$installed_via" ]]; then
            echo "[quadlet-overlay] package install: SUCCESS via $installed_via"
        else
            echo "[quadlet-overlay] ERROR: all package managers failed (rpm-ostree / dnf / dnf5)"
            echo "[quadlet-overlay]        machine-os may be locked-down past what live-install supports;"
            echo "[quadlet-overlay]        full set will land via mios-build-driver -> bootc switch"
        fi
    else
        echo "[quadlet-overlay] WARN: parser yielded EMPTY package list -- check awk parse logic vs $TOML_FILE"
    fi
else
    echo "[quadlet-overlay] WARN: $TOML_FILE absent or awk missing; cannot resolve package list"
fi

if command -v flatpak >/dev/null 2>&1; then
    install_gnome_flatpaks
else
    echo "[quadlet-overlay] Flatpak is not installed after package provisioning; deferring desktop apps to the later installer pass"
fi

echo "[quadlet-overlay] post-pkg: re-resolving the systemd namespace"
mios_resolve_ns

echo "[quadlet-overlay] writing /etc/mios/hermes/config.local.yaml (host-network URL overrides)"
sudo install -d -m 0755 /etc/mios/hermes
sudo tee /etc/mios/hermes/config.local.yaml >/dev/null <<'CFGLOCAL'
# /etc/mios/hermes/config.local.yaml
# Dev VM overrides for host-network mode. Generated by
# mios-bootstrap build-mios.ps1 :: Invoke-MiosQuadletOverlay.
# Operator-edits on top of THIS file persist across re-bootstraps
# only if the file is preserved -- the overlay step regenerates it
# every run, so for permanent customization edit
# /etc/mios/hermes/config.yaml (the vendor file) or move the
# override to /var/lib/mios/hermes/operator.yaml + adjust the
# include path.
backend:
  base_url: http://localhost:${MIOS_PORTS_LLM_LIGHT:-8500}
auxiliary:
  # LLM Light's OpenAI-compatible surface for compression / summarization /
  # memory flush. Port 8080 was a legacy inference bind -- after the
  # retired-lane purge, 8080 is code-server, so the previous default 8080/v1
  # made Hermes 401 against code-server then fall through to its
  # openrouter auto-detect (which also 401'd without an API key).
  base_url: http://localhost:${MIOS_PORTS_LLM_LIGHT:-8500}/v1
# tools.web_search is deliberately not overridden: Hermes reaches SearXNG
# through SEARXNG_URL, projected from mios.toml [ports].searxng, and the
# Hermes YAML loader does not expand ${...} (see the vendor config.yaml).

# model / custom_providers / agent are intentionally NOT defined here.
# mios-hermes-firstboot seeds /var/lib/mios/hermes/config.yaml (=
# /opt/data/config.yaml inside the container) with values resolved
# from mios.toml [ai].model + [[ai.catalog]] + [ai.host_thresholds]
# auto-pick. That seeded file is what Hermes loads as $HERMES_HOME/
# config.yaml -- it pins model.provider=custom:local-llm-light and
# model.default=<resolved>. Duplicating those keys here would
# overwrite the SSOT-derived value with whatever build-time guess
# build-mios.ps1 has hardcoded -- exactly the regression
# operator hit ("MiOS-Hermes agent isn't trying hard
# enough and is not capable"). Keep config.local.yaml limited to
# host-network URL overrides only.
CFGLOCAL

echo "[quadlet-overlay] applying Network=host drop-ins (dev VM port-forward workaround)"
# mios-searxng takes no drop-in: it is a member of the Network=host
# mios-webtools pod, so it already shares the VM's netns (podman refuses a
# container-level Network= on a pod member), and granian binds the one
# listener the vendor Quadlet renders from mios.toml [ports].searxng.
# Remove the drop-in earlier overlays wrote, which re-bound it elsewhere.
sudo rm -f /etc/containers/systemd/mios-searxng.container.d/10-mios-dev-host-network.conf
for svc_pair in \
    "mios-forge:Environment=FORGEJO__server__HTTP_ADDR=0.0.0.0|Environment=GITEA__server__HTTP_ADDR=0.0.0.0" \
    "mios-open-webui:" \
    "mios-code-server:" \
    "mios-cockpit-link:" \
    "mios-llm-light:Environment=HOME=/var/lib/mios/llamacpp|Environment=LD_LIBRARY_PATH=/usr/lib/wsl/lib:/usr/local/cuda/lib64" \
    "mios-forgejo-runner:" \
; do
    svc="${svc_pair%%:*}"
    extra="${svc_pair#*:}"
    [ "$extra" = "$svc" ] && extra=""
    sudo install -d -m 0755 "/etc/containers/systemd/${svc}.container.d"
    {
        echo "[Container]"
        echo "Network="
        echo "Network=host"
        # `extra` may carry multiple Environment= lines separated by
        # `|` (the heredoc loop above can't hold newlines).
        IFS='|' read -ra extras <<< "$extra"
        for e in "${extras[@]}"; do
            [ -n "$e" ] && echo "$e"
        done
    } | sudo tee "/etc/containers/systemd/${svc}.container.d/10-mios-dev-host-network.conf" >/dev/null
done

if systemctl is-active --quiet firewalld 2>/dev/null; then
    echo "[quadlet-overlay] opening MiOS service ports in dev VM firewalld"
    for _p in __MIOS_FIREWALL_PORTS__; do
        sudo firewall-cmd --permanent --add-port="${_p}/tcp" >/dev/null 2>&1
    done
    sudo firewall-cmd --reload >/dev/null 2>&1
    echo "[quadlet-overlay]   firewalld ports: $(sudo firewall-cmd --list-ports 2>/dev/null)"
else
    echo "[quadlet-overlay] firewalld inactive in dev VM -- no ports to open"
fi

$NS systemctl daemon-reload

if [[ -r /usr/lib/systemd/system-preset/90-mios.preset ]]; then
    echo "[quadlet-overlay] applying 90-mios.preset (cockpit + pcp + firstboot services)"
    { grep -E '^enable ' /usr/lib/systemd/system-preset/90-mios.preset 2>/dev/null || true; } \
      | awk '{print $2}' \
      | while read -r _unit; do
            [[ -z "$_unit" ]] && continue
            if $NS systemctl cat "$_unit" >/dev/null 2>&1; then
                # A unit the mask loop below masked on an earlier run refuses its preset; that is expected.
                $NS systemctl preset "$_unit" 2>&1 | sed 's/^/[quadlet-overlay]   /' \
                    || echo "[quadlet-overlay]   WARN: preset $_unit did not apply (masked or not installable)"
            fi
        done
fi

for _hostile in audit-rules.service auditd.service fapolicyd.service usbguard.service \
                bootloader-update.service greenboot-healthcheck.service \
                mios-aichat-build.service mios-wslg-permissions-fix.service \
                mios-wsl-init.service; do
    if $NS systemctl cat "$_hostile" >/dev/null 2>&1; then
        $NS systemctl stop "$_hostile" 2>/dev/null || true
        $NS systemctl mask "$_hostile" 2>&1 | sed 's/^/[quadlet-overlay]   /'
    fi
done

active=$($NS systemctl --no-legend list-units 'mios-*' 2>/dev/null | wc -l)
echo "[quadlet-overlay] done -- $active mios-* units active"
echo "[quadlet-overlay] Cockpit:        https://localhost:__MIOS_COCKPIT_PORT__/  (host LAN reachable via mirrored networking)"
echo "[quadlet-overlay] Podman Desktop: containers under MiOS-DEV machine carry openInBrowser labels"
echo "[quadlet-overlay] Terminal:       Ptyxis flatpak ready -- launch via WSLg, default tab is host shell"
echo "[quadlet-overlay] Ollama:         set MIOS_DEV_ENABLE_AI=1 then re-run for the local Ollama Quadlet"

# Last: set -eE stopped the stage at any failed step above, so only a complete realize seals the overlay.
sudo install -d -m 0755 /var/lib/mios
sudo touch "$SENTINEL"
echo "[quadlet-overlay] sealed: $SENTINEL"
# <<< overlay-stage-realize
'@

    $_quadletAutostartDefault = @(
        'mios-cockpit-link','mios-forge','mios-searxng',
        'mios-hermes','mios-hermes-workspace','ollama'
    )
    $_quadletAutostart = @(Get-MiosTomlValue -Section 'containers.quadlets' -Key 'autostart' -Default $_quadletAutostartDefault)
    $_quadletOptin     = @(Get-MiosTomlValue -Section 'containers.quadlets' -Key 'optin'     -Default @())
    # Convert ["mios-cockpit-link","mios-forge",...] to bash array
    # entries: `"mios-cockpit-link.service" "mios-forge.service" ...`
    # (one literal token per quadlet, .service suffix appended).
    $_autostartBash = (@($_quadletAutostart) | ForEach-Object { '"' + $_ + '.service"' }) -join ' '
    $_optinBash     = (@($_quadletOptin)     | ForEach-Object { '"' + $_ + '.service"' }) -join ' '
    if ($null -eq $_autostartBash) { $_autostartBash = '' }
    if ($null -eq $_optinBash)     { $_optinBash     = '' }
    $overlayScript = $overlayScript -replace '__MIOS_QUADLET_AUTOSTART__', $_autostartBash
    $overlayScript = $overlayScript -replace '__MIOS_QUADLET_OPTIN__',     $_optinBash

    # The [ports] keys the dev VM's firewalld opens (SearXNG is the one [ports].searxng key below). Each port comes from
    # the layered [ports] reader with no vendor literal; a key with no port is left out by name.
    $_fwServicePorts = @(
        'forge_http', 'open_webui', 'code_server', 'cockpit', 'llm_light', 'hermes', 'hermes_dashboard', 'guacamole_web',
        'ceph_dashboard', 'rdp', 'ssh', 'forge_ssh', 'cpu_node', 'agent_pipe', 'ttyd_bash', 'ttyd_powershell', 'adguard_dns',
        'adguard_ui', 'crawl4ai', 'firecrawl', 'opencode_gateway', 'llm_heavy', 'prefilter', 'arbiter', 'daemon_agent',
        'model_router', 'oscontrol', 'mcp')
    $_fwPortList = [System.Collections.Generic.List[int]]::new()
    [void]$_fwPortList.Add(22)
    foreach ($_k in $_fwServicePorts) {
        $_p = Get-MiosSsotPort -Key $_k
        if ($_p) { [void]$_fwPortList.Add($_p) }
        else { Log-Warn "dev VM firewalld: mios.toml [ports].$_k does not resolve from any layer; its port stays closed" }
    }
    # SearXNG: the one [ports].searxng key, with no vendor literal.
    $_searxngPort = Get-MiosSsotPort -Key 'searxng'
    if ($_searxngPort) { [void]$_fwPortList.Add($_searxngPort) }
    else { Log-Warn "dev VM firewalld: mios.toml [ports].searxng does not resolve from any layer; SearXNG's port stays closed" }
    $_fwPortsStr = (($_fwPortList | Sort-Object -Unique) -join ' ')
    $overlayScript = $overlayScript -replace '__MIOS_FIREWALL_PORTS__', $_fwPortsStr
    $cockpitPort = [int](Get-MiosTomlValue -Section 'ports' -Key 'cockpit' -Default 8090)
    $overlayScript = $overlayScript -replace '__MIOS_COCKPIT_PORT__', $cockpitPort

    # Only the realize stage sets account passwords, so only its staged copy carries the credential.
    $_miosLoginPasswordEsc = ''
    $_miosLoginHashEsc = ''
    if ($Stage -eq 'realize') {
        $_loginCredential = Resolve-MiosLoginCredential
        $_miosLoginPassword = [string]$_loginCredential.Plain
        $_miosLoginHash = [string]$_loginCredential.Hash
        # Escape single-quote so the bash literal stays sound even if the
        # operator picks a password containing a quote character.
        $_miosLoginPasswordEsc = $_miosLoginPassword -replace "'", "'\''"
        $_miosLoginHashEsc = $_miosLoginHash -replace "'", "'\''"
        $_loginCredential = $null; $_miosLoginPassword = $null; $_miosLoginHash = $null
    }
    $overlayScript = $overlayScript.Replace('__MIOS_LOGIN_PASSWORD__', $_miosLoginPasswordEsc)
    $overlayScript = $overlayScript.Replace('__MIOS_LOGIN_PASSWORD_HASH__', $_miosLoginHashEsc)
    $_miosLoginPasswordEsc = $null; $_miosLoginHashEsc = $null

    # CRLF -> LF: bash on Linux is allergic to \r in shebang lines /
    # heredoc terminators. The PowerShell here-string ships CRLF on
    # Windows; normalize before the script ever leaves the host.
    $overlayScript = $overlayScript -replace "`r`n", "`n" -replace "`r", "`n"

    $stagingDir  = Join-Path $MiosBootstrapShadow '.tmp'
    if (-not (Test-Path $stagingDir)) {
        New-Item -ItemType Directory -Path $stagingDir -Force | Out-Null
    }
    $stagedPath  = Join-Path $stagingDir 'quadlet-overlay-seed.sh'

    # Convert Windows path -> WSL /mnt/<drive>/... path so the seed
    # script can be invoked from the WSL side without re-mounting.
    $stagedDrive = $stagedPath.Substring(0,1).ToLower()
    $stagedWsl   = "/mnt/$stagedDrive" + ($stagedPath.Substring(2) -replace '\\','/')

    # Not $stage: PowerShell names are case-insensitive, so that would be the ValidateSet-bound $Stage parameter.
    $seedCommand = "set -e; export MIOS_DEV_ENABLE_AI='$enableAi' MIOS_DEV_ENABLE_RUNNER='$enableRunner' MIOS_BUILDER_DISTRO='$DevDistro' mios_overlay_stage='$Stage'; " +
                   "bash '$stagedWsl' '$miosRootWsl'"
    $seedLines = New-Object System.Collections.Generic.List[string]
    try {
        [System.IO.File]::WriteAllText($stagedPath, $overlayScript, [System.Text.UTF8Encoding]::new($false))
        & wsl.exe -d $wslDistro --exec bash -c $seedCommand 2>&1 | ForEach-Object { $seedLines.Add([string]$_); Write-Log "quadlet-overlay: $_" }
        $overlayRc = $LASTEXITCODE
    } finally {
        # The realize copy holds the login credential; no staged copy outlives its run.
        Remove-Item -LiteralPath $stagedPath -Force -ErrorAction SilentlyContinue
    }
    if ($overlayRc -eq 3) { Log-Fail "Quadlet placeholders did not render; no unit was started"; throw "Quadlet overlay failed: 34-render-quadlets.sh" }
    # Any other non-zero exit means / in MiOS-DEV is not a complete mios.git checkout, so nothing later may assume it.
    if ($overlayRc -ne 0) {
        $detail = ''
        if ($overlayRc -eq 4) {
            # The operator sees this line, not the log: name the paths and the remedy.
            $unknownPaths = @($seedLines | Where-Object { $_ -match '^\[overlay\]   \S' } | ForEach-Object { $_.Substring(12).Trim() })
            $detail = " Unknown paths: $($unknownPaths -join ', '). $DevDistro holds files from an earlier incomplete overlay; re-provision it (podman machine rm $DevDistro, then re-run the installer)."
        }
        if ($Stage -eq 'checkout') {
            Log-Fail "Quadlet overlay failed (rc=$overlayRc): / in $DevDistro is not a complete mios.git checkout; see the quadlet-overlay lines above.$detail"
        } else {
            Log-Fail "Quadlet overlay realize failed (rc=$overlayRc): $DevDistro is not sealed and the next run repeats the realize stage; the quadlet-overlay ERROR line above names the step."
        }
        throw "Quadlet overlay failed (rc=$overlayRc)"
    }
    if ($Stage -eq 'checkout') { Log-Ok "mios.git checked out at / in $DevDistro (nothing started; the realize stage renders first)" }
    else { Log-Ok "MiOS Quadlet overlay applied to $DevDistro" }
}

function Invoke-GhcrLogin([string]$Token) {
    if ([string]::IsNullOrWhiteSpace($Token)) {
        Write-Log "ghcr-login: no token (set MIOS_GITHUB_TOKEN or provide one in phase 6)"
        return
    }
    Set-Step "Authenticating podman to ghcr.io..."
    $Token | & podman login ghcr.io --username "$MiosRepoOwner" --password-stdin 2>&1 |
        ForEach-Object { Write-Log "ghcr-login: $_" }
    if ($LASTEXITCODE -eq 0) { Log-Ok "Authenticated to ghcr.io" }
    else { Log-Warn "ghcr.io login failed -- build may fail pulling base image" }
}

function Invoke-WindowsPodmanBuild([string]$BaseImage, [string]$MiosUser, [string]$MiosHostname,
                                   [string]$AiModel = '', [string]$EmbedModel = '', [string]$BakeModels = '') {
    # Preserve the public call signature; image settings come from layered SSOT.
    return Invoke-MiosNativeImageBuild -Root $MiosRepoDir -Machine $BuilderDistro
}

function Invoke-WslBuild([string]$Distro, [string]$BaseImage, [string]$AiModel,
                          [string]$MiosUser = '', [string]$MiosHostname = '',
                          [string]$EmbedModel = '', [string]$BakeModels = '') {
    return Invoke-MiosNativeImageBuild -Root $MiosRepoDir -Machine $Distro
}

function Export-WslTar([string]$OutFile, [string]$Image = '') {
    # Dynamically resolve image tag from mios.toml (localhost/mios:latest as fallback)
    if ([string]::IsNullOrWhiteSpace($Image)) {
        try {
            $Image = Get-MiosTomlValue -Section 'image' -Key 'local_tag' -Default 'localhost/mios:latest'
        } catch {
            $Image = 'localhost/mios:latest'
        }
    }
    if ([string]::IsNullOrWhiteSpace($Image)) { $Image = 'localhost/mios:latest' }

    Set-Step "Creating container snapshot of $Image..."
    Write-Log "Creating export container snapshot from $Image..."

    # Start podman create without entrypoint arguments (entrypoint command override removed to avoid conflicts)
    $createPsi = New-Object System.Diagnostics.ProcessStartInfo
    $createPsi.FileName               = "podman"
    $createPsi.Arguments              = "create $Image"
    $createPsi.RedirectStandardOutput = $true
    $createPsi.RedirectStandardError  = $true
    $createPsi.UseShellExecute        = $false
    $createPsi.CreateNoWindow         = $true

    $createProc = [System.Diagnostics.Process]::Start($createPsi)
    # Asynchronously capture standard error to prevent OS pipe buffer deadlock
    $createStderrTask = $createProc.StandardError.ReadToEndAsync()
    $createOut  = $createProc.StandardOutput.ReadToEnd()
    $createProc.WaitForExit()
    $createErr  = if ($createStderrTask) {
        try { $createStderrTask.Result } catch { "" }
    } else { "" }

    if ($createProc.ExitCode -ne 0 -or [string]::IsNullOrWhiteSpace($createOut)) {
        $errDetail = if (-not [string]::IsNullOrWhiteSpace($createErr)) { $createErr.Trim() } else { "exit code $($createProc.ExitCode)" }
        Write-Log "podman create failed for ${Image}: $errDetail" "ERROR"
        throw "podman create failed for ${Image}: $errDetail"
    }

    $contLines = $createOut -split "`r?`n"
    $contId = ($contLines | Where-Object { $_ -match '^[0-9a-f]{12,64}$' } | Select-Object -Last 1)
    if ([string]::IsNullOrWhiteSpace($contId)) {
        $contId = ($contLines | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | Select-Object -Last 1)
    }
    if ([string]::IsNullOrWhiteSpace($contId)) { throw "podman create returned no container ID (stdout: $createOut)" }
    $contId = $contId.Trim()
    Write-Log "export container ID: $contId"

    $proc = $null
    try {
        Set-Step "Streaming container filesystem -> $([System.IO.Path]::GetFileName($OutFile))..."
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName               = "podman"
        $psi.Arguments              = "export $contId"
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError  = $true
        $psi.UseShellExecute        = $false
        $psi.CreateNoWindow         = $true

        $proc = [System.Diagnostics.Process]::Start($psi)

        # Asynchronously capture standard error to prevent OS pipe buffer deadlock
        $stderrTask = $proc.StandardError.ReadToEndAsync()

        # Ensure parent directory exists
        $outParent = [System.IO.Path]::GetDirectoryName($OutFile)
        if ($outParent -and -not (Test-Path -LiteralPath $outParent)) {
            New-Item -ItemType Directory -Path $outParent -Force | Out-Null
        }

        $fs = [System.IO.File]::Create($OutFile)
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            $buf    = New-Object byte[] 65536
            $stream = $proc.StandardOutput.BaseStream
            while ($true) {
                $n = $stream.Read($buf, 0, $buf.Length)
                if ($n -le 0) { break }
                $fs.Write($buf, 0, $n)
                if ($sw.ElapsedMilliseconds -ge 2000) {
                    $mb = [math]::Round($fs.Length / 1MB)
                    Set-Step "Exporting WSL2 tar... ${mb} MB"
                    $sw.Restart()
                }
            }
        } finally {
            $fs.Close()
        }

        $proc.WaitForExit()
        $exportStderr = if ($stderrTask) {
            try { $stderrTask.Result.Trim() } catch { "" }
        } else { "" }

        if ($proc.ExitCode -ne 0) {
            # Stderr captured, logged, and diagnosed
            Write-Log "podman export failed with exit code $($proc.ExitCode): $exportStderr" "ERROR"
            $exportMsg = "podman export exited $($proc.ExitCode)"
            if ($exportStderr) { $exportMsg += ": $exportStderr" }
            throw $exportMsg
        }

        # Verify output file exists and is not empty
        if (-not (Test-Path -LiteralPath $OutFile) -or (Get-Item -LiteralPath $OutFile).Length -eq 0) {
            throw "podman export produced an empty or missing output file: $OutFile"
        }

        return $true
    } catch {
        # Streaming failed: kill and dispose process to prevent hangs
        if ($proc -and -not $proc.HasExited) {
            try { $proc.Kill() } catch {}
        }
        # Delete partial archive to prevent corrupt artifacts
        if (Test-Path -LiteralPath $OutFile) {
            try { Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue } catch {}
        }
        throw
    } finally {
        if ($proc) {
            try {
                if (-not $proc.HasExited) {
                    $proc.Kill()
                }
            } catch {}
            try { $proc.Dispose() } catch {}
        }
        # Guaranteed cleanup of transient export container with -f
        if ($contId) {
            try { & podman rm -f $contId 2>$null | Out-Null } catch {}
        }
    }
}

function Import-MiosWsl {
    [CmdletBinding()]
    param(
        [Parameter(Position = 0, Mandatory = $true)]
        [Alias('TarFile', 'Path', 'File', 'ArchiveFile')]
        [string]$Archive,

        [Parameter(Position = 1)]
        [string]$InstallDir = '',

        [Parameter()]
        [Alias('Distro')]
        [string]$DistroName = '',

        [Parameter()]
        [switch]$Force,

        [Parameter()]
        [switch]$Vhd
    )

    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
        throw "WSL is not installed or wsl.exe was not found in PATH."
    }

    if (-not (Test-Path $Archive)) { throw "WSL2 archive not found: $Archive" }

    $targetDistro = if ($DistroName) { $DistroName } elseif ($MiosWslDistro) { $MiosWslDistro } else { 'MiOS' }

    if (-not $InstallDir) {
        $InstallDir = if ($script:MiosDistroDir) {
            Join-Path $script:MiosDistroDir $targetDistro
        } else {
            Join-Path $env:LOCALAPPDATA "MiOS"
        }
    }

    # Query WSL distros safely with null-byte and whitespace trimming
    $wslRaw = & wsl.exe -l -v 2>$null
    $distros = @{}
    if ($wslRaw) {
        $distroLines = $wslRaw | ForEach-Object { ($_ -replace "\x00", "").Trim() }
        foreach ($line in $distroLines) {
            if (-not $line -or $line -match '^\s*NAME\s+STATE\s+VERSION') { continue }
            $cleanLine = $line -replace '^\*\s*', ''
            if ($cleanLine -match '^(\S+)\s+(\S+)\s+(\d+)') {
                $distros[$Matches[1]] = @{ State = $Matches[2]; Version = $Matches[3] }
            }
        }
    }

    $distroExists = $distros.ContainsKey($targetDistro)
    if ($distroExists) {
        throw "WSL runtime '$targetDistro' already exists; preserve /var and upgrade through bootc instead of unregistering it."
    }

    # Ensure target InstallDir exists
    if (-not (Test-Path $InstallDir)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }

    # Avoid WSL error 0x80070050: handle pre-existing ext4.vhdx in target InstallDir
    $existingVhdx = Join-Path $InstallDir "ext4.vhdx"
    if (Test-Path -LiteralPath $existingVhdx) {
        $resolvedSource = try { (Resolve-Path -LiteralPath $Archive).Path } catch { $Archive }
        $resolvedExisting = try { (Resolve-Path -LiteralPath $existingVhdx).Path } catch { $existingVhdx }
        if ($resolvedSource -and $resolvedExisting -and ($resolvedSource -ieq $resolvedExisting)) {
            $stagedSource = Join-Path $InstallDir "source_$((Get-Date).ToString('yyyyMMdd_HHmmss')).vhdx"
            Write-Log "Archive is located at target ext4.vhdx. Renaming source to $stagedSource..." "INFO"
            Move-Item -LiteralPath $Archive -Destination $stagedSource -Force
            $Archive = $stagedSource
        } else {
            $timestamp = (Get-Date).ToString("yyyyMMdd_HHmmss")
            $backupVhdx = Join-Path $InstallDir "ext4.vhdx.bak"
            $backupVhdxTimestamped = Join-Path $InstallDir "ext4.vhdx.bak_${timestamp}"
            Write-Log "Target InstallDir already contains ext4.vhdx. Backing up to $backupVhdx to avoid 0x80070050..." "INFO"
            try {
                Copy-Item -LiteralPath $existingVhdx -Destination $backupVhdx -Force
                Copy-Item -LiteralPath $existingVhdx -Destination $backupVhdxTimestamped -Force
                Remove-Item -LiteralPath $existingVhdx -Force -ErrorAction Stop
            } catch {
                Write-Log "Remove-Item failed: $($_.Exception.Message). Moving file..." "WARN"
                Move-Item -LiteralPath $existingVhdx -Destination $backupVhdxTimestamped -Force
            }
        }
    }

    # Import distro: detect .vhdx vs .tar
    Set-Step "wsl --import $targetDistro ..."
    $isVhd = ($Vhd.IsPresent -or ($Archive -match '\.vhdx?$'))
    if ($isVhd) {
        Write-Log "Importing VHDX archive '$Archive' via --vhd into '$InstallDir'..." "INFO"
        & wsl.exe --import $targetDistro $InstallDir $Archive --vhd 2>&1 |
            ForEach-Object { Write-Log "wsl-import: $_" }
    } else {
        Write-Log "Importing tar archive '$Archive' via --version 2 into '$InstallDir'..." "INFO"
        & wsl.exe --import $targetDistro $InstallDir $Archive --version 2 2>&1 |
            ForEach-Object { Write-Log "wsl-import: $_" }
    }
    if ($LASTEXITCODE -ne 0) { throw "wsl --import exited $LASTEXITCODE" }

    # Configure /etc/wsl.conf and /usr/lib/wsl.conf without duplicate sections
    try {
        $sanitizePy = @'
import os, re, shutil, subprocess, sys

# The default login is the vendor/host [identity].username through MiOS's identity guard (the text
# usr/share/mios/windows/*.ps1 carries), never a literal name.
GUARD = "import sys,pwd; sys.path.insert(0,'/usr/lib/mios'); import mios_toml as m; n=str((m.base_view().get('identity') or {}).get('username') or '').strip(); p={e.pw_name: e for e in pwd.getpwall()}.get(n); print(n) if p and p.pw_uid != 0 and p.pw_uid >= m._uid_min() and not p.pw_shell.endswith(('nologin', 'false')) else sys.exit('MiOS identity: the vendor/host [identity].username %r is not a login account here (missing, root, a system uid below UID_MIN, or no login shell)' % n)"

def sanitize_conf(filepath, login):
    if not os.path.exists(filepath):
        content = "[boot]\nsystemd=true\n"
        if login:
            content += f"\n[user]\ndefault={login}\n"
        with open(filepath, "w", encoding="utf-8") as f:
            f.write(content)
        return

    with open(filepath, "r", encoding="utf-8", errors="replace") as f:
        lines = f.read().splitlines()

    seen_sections = set()
    current_sec = None
    sec_keys = {}
    new_lines = []

    for line in lines:
        sm = re.match(r"^\s*\[([a-zA-Z0-9_-]+)\]\s*$", line)
        if sm:
            sec = sm.group(1).lower()
            if sec in seen_sections:
                current_sec = sec
                continue
            seen_sections.add(sec)
            current_sec = sec
            sec_keys[sec] = set()
            new_lines.append(f"[{sec}]")
            continue

        km = re.match(r"^\s*([a-zA-Z0-9_.-]+)\s*=\s*(.*)$", line)
        if km and current_sec:
            k = km.group(1).lower()
            v = km.group(2).strip()
            if k in sec_keys[current_sec]:
                continue
            sec_keys[current_sec].add(k)
            if current_sec == "boot" and k == "systemd":
                new_lines.append("systemd=true")
                continue
            if current_sec == "user" and k == "default":
                # Fill only: an existing default is kept, so mios.git's tracked wsl.conf copies stay clean (R5).
                new_lines.append(f"default={v}")
                continue
            new_lines.append(line)
            continue

        new_lines.append(line)

    if "boot" not in seen_sections:
        new_lines.append("[boot]")
        new_lines.append("systemd=true")
    elif "systemd" not in sec_keys.get("boot", set()):
        idx = new_lines.index("[boot]") + 1
        new_lines.insert(idx, "systemd=true")

    if login:
        if "user" not in seen_sections:
            new_lines.append("[user]")
            new_lines.append(f"default={login}")
        elif "default" not in sec_keys.get("user", set()):
            idx = new_lines.index("[user]") + 1
            new_lines.insert(idx, f"default={login}")

    output = "\n".join(new_lines).strip() + "\n"
    with open(filepath, "w", encoding="utf-8") as f:
        f.write(output)

probe = subprocess.run([sys.executable, "-c", GUARD], capture_output=True, text=True)
login = probe.stdout.strip() if probe.returncode == 0 else ""
if not login:
    print((probe.stderr.strip().splitlines() or ["MiOS identity: no usable login"])[-1] + "; [user] default left as it is")
if os.path.exists("/usr/lib/wsl.conf"):
    sanitize_conf("/usr/lib/wsl.conf", login)
    shutil.copyfile("/usr/lib/wsl.conf", "/etc/wsl.conf")
    os.chmod("/etc/wsl.conf", 0o644)
else:
    sanitize_conf("/etc/wsl.conf", login)
'@
        $pyB64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($sanitizePy))
        # Without python3 the SSOT identity cannot be resolved, so the fallback sets [boot] only and leaves [user] alone.
        $bashCmd = "if command -v python3 >/dev/null 2>&1; then echo '$pyB64' | base64 -d | python3; else " +
                   "if [ -f /usr/lib/wsl.conf ]; then " +
                   "if ! grep -q '^\[boot\]' /usr/lib/wsl.conf 2>/dev/null; then printf '[boot]\nsystemd=true\n\n' >> /usr/lib/wsl.conf; fi; " +
                   "cp -f /usr/lib/wsl.conf /etc/wsl.conf; chmod 644 /etc/wsl.conf; " +
                   "else " +
                   "if ! grep -q '^\[boot\]' /etc/wsl.conf 2>/dev/null; then printf '[boot]\nsystemd=true\n\n' >> /etc/wsl.conf; " +
                   "elif ! grep -qE '^[[:space:]]*systemd[[:space:]]*=' /etc/wsl.conf 2>/dev/null; then sed -i '/^\[boot\]/a systemd=true' /etc/wsl.conf; fi; fi; " +
                   "echo 'no python3: the [identity].username login cannot be resolved; [user] default left as it is'; fi"
        & wsl.exe -d $targetDistro --user root --exec bash -c $bashCmd 2>&1 | ForEach-Object { Write-Log "wsl-conf: $_" }
    } catch {
        Write-Log "WARN: /etc/wsl.conf configuration: $($_.Exception.Message)" "WARN"
    }

    # Reconcile system directory access
    try {
        $reconcileCmd = "chmod 755 /etc/sudoers.d 2>/dev/null || true; " +
                        "chmod 444 /etc/sudoers.d/* 2>/dev/null || true; " +
                        "chmod 755 /etc/fapolicyd 2>/dev/null || true; " +
                        "chmod 644 /etc/fapolicyd/fapolicyd.rules 2>/dev/null || true"
        & wsl.exe -d $targetDistro --user root --exec bash -c $reconcileCmd 2>&1 | ForEach-Object { Write-Log "wsl-reconcile: $_" }
    } catch {
        Write-Log "WARN: system directory reconciliation: $($_.Exception.Message)" "WARN"
    }

    # Terminate distro so systemd boots as PID 1 on next launch with clean wsl.conf
    Set-Step "Terminating WSL distro '$targetDistro' so systemd boots as PID 1..."
    & wsl.exe --terminate $targetDistro 2>$null | Out-Null
    Start-Sleep -Milliseconds 500

    return $true
}

if ($ImportWsl) {
    Repair-WslConfig
    $archive = $WslArchive
    if (-not $archive) {
        if ($Passthrough -and $Passthrough.Count -gt 0) {
            foreach ($p in $Passthrough) {
                if ($p -and (Test-Path $p)) { $archive = $p; break }
            }
        }
    }
    if (-not $archive) {
        $candidates = @(
            (Join-Path $script:MiosDistroDir "artifacts\mios-wsl2.tar"),
            (Join-Path $Script:MiosEntryRoot "artifacts\mios-wsl2.tar"),
            (Join-Path $Script:MiosEntryRoot "output\disk.wsl2"),
            (Join-Path $Script:MiosEntryRoot "output\disk.vhdx"),
            (Join-Path $Script:MiosEntryRoot "build\artifacts\mios-wsl2.tar"),
            "M:\MiOS-images\mios-wsl2.tar"
        )
        foreach ($cand in $candidates) {
            if ($cand -and (Test-Path $cand)) { $archive = $cand; break }
        }
    }
    if (-not $archive -or -not (Test-Path $archive)) {
        if ($Unattended) { throw "No pre-built WSL2 rootfs/vhdx archive found for unattended import." }
        $archive = Read-Host "Path to pre-built MiOS WSL2 archive (.tar or .vhdx)"
    }
    if (-not (Test-Path $archive)) { throw "WSL2 archive not found: '$archive'" }
    $destDir = if ($WslInstallDir) { $WslInstallDir } elseif ($script:MiosDistroDir) { Join-Path $script:MiosDistroDir $MiosWslDistro } else { Join-Path $env:LOCALAPPDATA "MiOS\distro" }
    $null = Import-MiosWsl -Archive $archive -InstallDir $destDir
    Log-Ok "WSL2 distro '$MiosWslDistro' successfully imported from '$archive' to '$destDir'."
    exit 0
}

function Invoke-BibBuild([string[]]$Types, [string]$MachineOutDir, [int]$TimeoutMin = 60) {
    # Run bootc-image-builder inside the machine via Windows podman API (-> machine socket)
    # Types: 'qcow2', 'raw', 'anaconda-iso', 'vmdk'
    $typeArgs = ($Types | ForEach-Object { "--type $_" }) -join " "
    Set-Step "BIB: $($Types -join '+')..."
    Write-Log "BIB start: types=$($Types -join ',')  out=$MachineOutDir"

    Set-Step "BIB: creating output dir on dev distro..."
    $machineName = if ($env:MIOS_BUILDER_MACHINE) { $env:MIOS_BUILDER_MACHINE } else { $DevDistro }
    Invoke-DistroSh -Bash "mkdir -p '$MachineOutDir' && chmod 0755 '$MachineOutDir'" -MachineName $machineName 2>&1 |
        ForEach-Object { Write-Log "bib-mkdir: $_" }
    if ($LASTEXITCODE -ne 0) {
        Write-Log "WARN: BIB output-dir mkdir returned $LASTEXITCODE -- BIB will likely fail with statfs ENOENT"
    }

    $bibImage = Get-MiosTomlValue -Section 'image' -Key 'bib' -Default 'quay.io/centos-bootc/bootc-image-builder:latest'
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName  = "cmd.exe"
    $psi.Arguments = ("/c podman run --rm --privileged --pull=newer " +
        "--security-opt label=type:unconfined_t " +
        "-v /var/lib/containers/storage:/var/lib/containers/storage " +
        "-v ${MachineOutDir}:/output:z " +
        "$bibImage " +
        "$typeArgs --local localhost/mios:latest 2>&1")
    $psi.RedirectStandardOutput = $true
    $psi.UseShellExecute        = $false
    $psi.CreateNoWindow         = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $sw   = [System.Diagnostics.Stopwatch]::StartNew()
    $done = $false
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    while (-not $proc.StandardOutput.EndOfStream) {
        $line = $proc.StandardOutput.ReadLine()
        if ($null -eq $line) { break }
        Write-Log "bib: $line"
        if ($sw.ElapsedMilliseconds -ge 2000) {
            $elapsed = [math]::Floor($timer.Elapsed.TotalMinutes)
            Set-Step "BIB ${elapsed}min: $($line.Substring(0,[math]::Min($line.Length,60)))"
            $sw.Restart()
        }
        if ($timer.Elapsed.TotalMinutes -ge $TimeoutMin) {
            Write-Log "WARN: BIB timeout after ${TimeoutMin}min -- killing"
            $proc.Kill()
            break
        }
    }
    $proc.WaitForExit()
    Write-Log "BIB end: exit=$($proc.ExitCode)"
    return $proc.ExitCode -eq 0
}

function Copy-FromMachine([string]$MachinePath, [string]$WinDest) {
    # podman machine cp MiOS-DEV:/path/in/machine C:\windows\path
    Set-Step "Copying $([System.IO.Path]::GetFileName($MachinePath)) from machine..."
    & podman machine cp "${BuilderDistro}:${MachinePath}" $WinDest 2>&1 |
        ForEach-Object { Write-Log "machine-cp: $_" }
    return ($LASTEXITCODE -eq 0)
}

function New-MiosHyperVVm([string]$RawPath, [int]$RamGB = 8) {
    if (-not (Get-Command New-VM -EA SilentlyContinue)) {
        Write-Log "Hyper-V module not available -- skipping VM creation"
        return $false
    }
    # Convert raw -> vhdx if Convert-VHD is available
    $vhdxPath = [System.IO.Path]::ChangeExtension($RawPath, ".vhdx")
    if (Get-Command Convert-VHD -EA SilentlyContinue) {
        Set-Step "Converting raw -> vhdx..."
        try {
            Convert-VHD -Path $RawPath -DestinationPath $vhdxPath -VHDType Dynamic -EA Stop
        } catch {
            Write-Log "Convert-VHD failed: $_ -- trying raw rename"
            $vhdxPath = [System.IO.Path]::ChangeExtension($RawPath, ".vhd")
            Copy-Item $RawPath $vhdxPath -Force
        }
    } else {
        # Raw can be used as a fixed VHD by Hyper-V if renamed .vhd
        $vhdxPath = [System.IO.Path]::ChangeExtension($RawPath, ".vhd")
        Copy-Item $RawPath $vhdxPath -Force
    }
    if (-not (Test-Path $vhdxPath)) { throw "VHDX/VHD not found after conversion" }

    # Remove existing VM if present
    $vmName = $MiosWslDistro
    try { Remove-VM -Name $vmName -Force -EA SilentlyContinue } catch {}

    Set-Step "Creating Hyper-V VM: $vmName..."
    $vm = New-VM -Name $vmName -MemoryStartupBytes ($RamGB * 1GB) `
                 -VHDPath $vhdxPath -Generation 2 -EA Stop
    Set-VMFirmware  -VMName $vmName -EnableSecureBoot Off
    Set-VMProcessor -VMName $vmName -Count ([math]::Max((Get-MiosCpuMinimum), [int]([Environment]::ProcessorCount / 2)))
    Set-VMMemory    -VMName $vmName -DynamicMemoryEnabled $true `
                    -MinimumBytes 2GB -MaximumBytes ($RamGB * 1GB)
    Log-Ok "Hyper-V VM '$vmName' created from $([System.IO.Path]::GetFileName($vhdxPath))"
    return $true
}

function Invoke-DeployPipeline([hashtable]$HW) {
    $artifactDir = Join-Path $MiosDistroDir "artifacts"
    $wslFsDir    = Join-Path $MiosDistroDir "MiOS"
    if (-not (Test-Path $artifactDir)) { New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null }
    if (-not (Test-Path $wslFsDir))    { New-Item -ItemType Directory -Path $wslFsDir    -Force | Out-Null }

    # -- Phase 10: Export WSL2 tar ----------------------------------------------
    Start-Phase 10
    $wslTar = Join-Path $artifactDir "mios-wsl2.tar"
    $wslOk  = $false
    try {
        $wslOk = Export-WslTar -OutFile $wslTar
        $sizeMB = [math]::Round((Get-Item $wslTar).Length / 1MB)
        Log-Ok "WSL2 tar: ${sizeMB}MB -> $wslTar"
        End-Phase 10
    } catch {
        Log-Warn "WSL2 export: $_"
        End-Phase 10 -Fail
        $script:ExitCode = 1
        $ExitCode = 1
    }

    # -- Phase 11: Register WSL2 distro ----------------------------------------
    Start-Phase 11
    if ($wslOk) {
        try {
            $null = Import-MiosWsl -TarFile $wslTar -InstallDir $wslFsDir
            Log-Ok "WSL2 distro '$MiosWslDistro' registered at $wslFsDir"
            End-Phase 11
        } catch {
            Log-Warn "WSL2 import: $_"
            End-Phase 11 -Fail
            $script:ExitCode = 1
            $ExitCode = 1
        }
    } else {
        Log-Warn "Skipped (no WSL2 tar due to export failure)"
        End-Phase 11 -Fail
        $script:ExitCode = 1
        $ExitCode = 1
    }

    # -- Phase 12: BIB disk images (qcow2 + raw) -------------------------------
    Start-Phase 12
    $bibMachineDir = "/tmp/mios-bib-output"
    $bibOk = $false
    try {
        $bibOk = Invoke-BibBuild -Types @('qcow2','raw') -MachineOutDir $bibMachineDir
        if ($bibOk) {
            # Copy artifacts from machine to Windows
            $cpOk = @{}
            foreach ($pair in @(
                @{ src="$bibMachineDir/qcow2/disk.qcow2"; dst=Join-Path $artifactDir "mios.qcow2" },
                @{ src="$bibMachineDir/image/disk.raw";   dst=Join-Path $artifactDir "mios.raw"   }
            )) {
                try {
                    $cpOk[$pair.dst] = Copy-FromMachine $pair.src $pair.dst
                    if ($cpOk[$pair.dst]) {
                        $sz = [math]::Round((Get-Item $pair.dst).Length / 1GB, 1)
                        Log-Ok "$([System.IO.Path]::GetFileName($pair.dst)): ${sz}GB"
                    }
                } catch { Write-Log "WARN: copy $($pair.src): $_" }
            }
            End-Phase 12
        } else {
            Log-Warn "BIB build failed (non-fatal -- OCI image still available in $BuilderDistro)"
            End-Phase 12 -Warn
        }
    } catch {
        Log-Warn "BIB phase: $_"
        End-Phase 12 -Warn
    }

    # -- Phase 13: Hyper-V VM from raw disk ------------------------------------
    Start-Phase 13
    $rawPath = Join-Path $artifactDir "mios.raw"
    if ($bibOk -and (Test-Path $rawPath)) {
        try {
            $vmOk = New-MiosHyperVVm -RawPath $rawPath -RamGB ([math]::Max(4, [math]::Min($HW.RamGB / 2, 16)))
            if ($vmOk) { End-Phase 13 } else { Log-Warn "Hyper-V not available"; End-Phase 13 -Warn }
        } catch {
            Log-Warn "Hyper-V VM: $_"
            End-Phase 13 -Warn
        }
    } else {
        Log-Warn "Skipped (no raw disk image)"
        End-Phase 13 -Warn
    }
}

function Start-MiosDevMachine {
    <#
    .SYNOPSIS
    Starts or re-establishes the Podman dev machine (or relay) after a WSL shutdown.
    #>
    [CmdletBinding()]
    param(
        [string]$Machine = $BuilderDistro
    )
    if (-not $Machine) { $Machine = $DevDistro }
    if (-not $Machine) { $Machine = 'MiOS-DEV' }

    if ($env:SKIP_PODMAN_MACHINE_RESTART -in @('1','true','TRUE','yes')) {
        Log-Warn "SKIP_PODMAN_MACHINE_RESTART set -- skipping podman machine restart"
        return $false
    }

    $ml = $null
    try {
        $ml = (& podman machine ls --format "{{.Name}} {{.Running}}" 2>$null) |
              Where-Object { $_ -match "(?i)^$([regex]::Escape($Machine))\s" }
    } catch {}

    if (-not $ml) {
        try {
            $cand = if ($Machine -match '^podman-(.+)$') { $Matches[1] } else { "podman-$Machine" }
            $ml = (& podman machine ls --format "{{.Name}} {{.Running}}" 2>$null) |
                  Where-Object { $_ -match "(?i)^$([regex]::Escape($cand))\s" }
            if ($ml) { $Machine = $cand }
        } catch {}
    }

    if ($ml) {
        if ($ml -match '(?i)\s+true$') {
            Log-Ok "$Machine podman machine is already running"
            return $true
        }
        Set-Step "Re-establishing $Machine podman machine after WSL shutdown..."
        $startOut = [System.Collections.Generic.List[string]]::new()
        & {
            $ErrorActionPreference = 'Continue'
            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                $PSNativeCommandUseErrorActionPreference = $false
            }
            & podman machine start $Machine 2>&1 | ForEach-Object {
                Write-Log "podman-machine-start: $_"
                $startOut.Add([string]$_) | Out-Null
            }
        }
        $startJoined = ($startOut -join " ")
        if ($LASTEXITCODE -eq 0 -or $startJoined -match '(?i)already running') {
            Log-Ok "$Machine podman machine re-established"
            return $true
        } else {
            Log-Warn "podman machine start $Machine returned non-zero (exit $LASTEXITCODE): $startJoined"
            return $false
        }
    } else {
        # Fallback for bare WSL distro without podman machine registration: warm with wsl.exe
        try {
            & wsl.exe -d $Machine -- /bin/sh -c 'echo ready' 2>&1 | Out-Null
            return $true
        } catch {
            return $false
        }
    }
}

function Test-MiosDevDistroHealthy {
    Set-Step ((Get-MiosTomlValue -Section 'messages.steps' -Key 'smoke_header_template' -Default "Smoke-testing {distro} before rename...") -replace '\{distro\}', $DevDistro)

    # The pre-rename distro is "podman-$DevDistro"; post-rename it's
    # just "$DevDistro". This function is called pre-rename so we
    # check both for safety.
    $wslList = @()
    try { $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ } } catch {}
    $candidates = @("podman-$DevDistro", $DevDistro)
    $name = $wslList | Where-Object { $candidates -contains $_ } | Select-Object -First 1
    if (-not $name) {
        Log-Warn "smoke: neither podman-$DevDistro nor $DevDistro is registered"
        return $false
    }

    $echoOut = ""
    $echoAttempts = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'echo_attempts'    -Default 15)
    $echoIntSec   = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'interval_seconds' -Default 2)
    for ($i = 1; $i -le $echoAttempts; $i++) {
        try { $echoOut = (& wsl.exe -d $name -- /bin/sh -c 'echo ready' 2>&1) -join "" } catch {}
        if ($echoOut.Trim() -eq 'ready') { break }
        if ($i -lt $echoAttempts) { Start-Sleep -Seconds $echoIntSec }
    }
    if ($echoOut.Trim() -ne 'ready') {
        Log-Warn "smoke: $name did not respond to 'echo ready' (got: '$echoOut') after $echoAttempts attempts"
        return $false
    }
    Log-Ok ((Get-MiosTomlValue -Section 'messages.steps' -Key 'smoke_responsive_template' -Default "smoke 1/4: {name} is responsive") -replace '\{name\}', $name)

    # 2. systemd up. Retried with backoff: Phase 3's wsl --terminate
    # restarts the distro right before this smoke check runs, so systemd
    # is warming up. Without retry, `systemctl is-system-running` returns
    # 'offline' or 'starting' before pid1 has reached steady state.
    # Acceptance Criterion: WHEN smoke 2/4 checks systemd THE SYSTEM SHALL only accept state running|degraded (not starting).
    # SSOT: attempts + interval resolve through mios.toml [smoke_tests].
    $sysOut = ""
    $sysAttempts  = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'systemd_attempts'   -Default 15)
    $smokeIntSec  = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'interval_seconds'   -Default 2)
    for ($i = 1; $i -le $sysAttempts; $i++) {
        try { $sysOut = (& wsl.exe -d $name --user root -- /bin/sh -c 'systemctl is-system-running 2>&1 || true' 2>&1) -join "" } catch {}
        $cleanState = $sysOut.Trim()
        if ($cleanState -match '^(running|degraded)$') { break }
        if ($i -lt $sysAttempts) { Start-Sleep -Seconds $smokeIntSec }
    }
    $cleanState = $sysOut.Trim()
    if ($cleanState -notmatch '^(running|degraded)$') {
        Log-Warn "smoke: systemd not ready in $name after $sysAttempts attempts (state: '$cleanState' - expected running|degraded)"
        # Non-fatal -- some build flows skip systemd. Continue.
    } else {
        Log-Ok ((Get-MiosTomlValue -Section 'messages.steps' -Key 'smoke_systemd_template' -Default "smoke 2/4: systemd state '{state}' in {name}") -replace '\{state\}', $cleanState -replace '\{name\}', $name)
    }

    # 3. MiOS overlay present.
    $overlayOut = ""
    try { $overlayOut = (& wsl.exe -d $name --user root -- /bin/sh -c 'test -d /usr/share/mios && echo present || echo missing' 2>&1) -join "" } catch {}
    if ($overlayOut.Trim() -ne 'present') {
        Log-Warn "smoke: /usr/share/mios overlay missing in $name (got: '$overlayOut')"
        # Non-fatal -- the overlay is applied at build time, not
        # bootstrap. The dev distro's Fedora rootfs is the only thing
        # we need pre-build.
    } else {
        Log-Ok ((Get-MiosTomlValue -Section 'messages.steps' -Key 'smoke_overlay_template' -Default "smoke 3/4: /usr/share/mios overlay present in {name}") -replace '\{name\}', $name)
    }

    # 4. Podman API server check.
    # Re-establish machine if needed before testing podman API.
    if ($name -eq "podman-$DevDistro" -or $name -eq $DevDistro) {
        $podMachine = if ($DevDistro) { $DevDistro } else { "MiOS-DEV" }
        Start-MiosDevMachine -Machine $podMachine | Out-Null
    }

    if ($name -eq "podman-$DevDistro") {
        $podOut = ""
        $okFmt = '^[0-9]+\.[0-9]+'
        $attempts     = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'podman_api_attempts' -Default 15)
        $smokeIntSec2 = [int](Get-MiosTomlValue -Section 'smoke_tests' -Key 'interval_seconds'    -Default 2)
        for ($i = 1; $i -le $attempts; $i++) {
            try { $podOut = (& podman --connection "${DevDistro}-root" version --format '{{.Server.Version}}' 2>&1) -join "" } catch { $podOut = "$_" }
            if ($podOut -match $okFmt) { break }
            if ($i -lt $attempts) { Start-Sleep -Seconds $smokeIntSec2 }
        }
        if ($podOut -match $okFmt) {
            Log-Ok ((Get-MiosTomlValue -Section 'messages.steps' -Key 'smoke_podman_api_template' -Default "smoke 4/4: podman API server v{version}") -replace '\{version\}', $podOut.Trim())
        } else {
            Log-Warn "smoke: podman API not responding after $attempts attempts (got: '$podOut')"
            # Non-fatal -- machine may still be warming up; first
            # `podman machine inspect` call after this will succeed.
        }
    }

    return $true
}

function Invoke-DistroSh {
    param(
        [Parameter(Mandatory)] [string] $Bash,
        [string] $MachineName = $script:DevDistro,
        [switch] $NoSudo
    )
    $Bash = $Bash -replace "`r`n", "`n" -replace "`r", "`n"
    $encoded = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($Bash))
    # --user root makes sudo redundant on the wsl path; pre-rename
    # podman-machine-ssh runs as `core` so sudo is needed unless the
    # script is itself root-safe. Default = sudo on the ssh path,
    # bare bash on the wsl path.
    $sudoPrefix = if ($NoSudo) { '' } else { 'sudo ' }

    $wslList = @()
    try { $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ } } catch {}

    if ($wslList -contains $MachineName) {
        # Post-rename: wsl --user root, no sudo (already root).
        $inner = "echo $encoded | base64 -d | bash"
        & wsl.exe -d $MachineName --user root -- /bin/sh -c $inner
        return
    }
    if ($wslList -contains "podman-$MachineName") {
        # Pre-rename: podman machine ssh, sudo unless caller opts out.
        $inner = "echo $encoded | base64 -d | ${sudoPrefix}bash"
        & podman machine ssh $MachineName -- /bin/sh -c $inner
        return
    }
    Write-Log "Invoke-DistroSh: neither '$MachineName' nor 'podman-$MachineName' is registered" "ERROR"
    # Synthesize a non-zero exit code so callers' $LASTEXITCODE check fires.
    cmd /c "exit 127" | Out-Null
}

function Set-MiosWslConfig {
    [CmdletBinding()]
    param(
        [Parameter(Position = 0)]
        [int]$RamGB = 0,

        [Parameter(Position = 1)]
        [int]$Cpus = 0,

        [Parameter()]
        [switch]$Force,

        [Parameter()]
        [switch]$NoShutdown
    )

    if ($RamGB -le 0) {
        $RamGB = if ($script:HW -and $script:HW.RamGB) { $script:HW.RamGB } else { 8 }
    }
    if ($Cpus -le 0) {
        $Cpus = if ($script:HW -and $script:HW.Cpus) { $script:HW.Cpus } else { [Environment]::ProcessorCount }
    }

    $cpuMinimum = Get-MiosCpuMinimum
    $Cpus = Resolve-MiosCpuAllocation -AvailableCpus ([Environment]::ProcessorCount) -RequestedCpus $Cpus

    $wslCfg = Join-Path $env:USERPROFILE ".wslconfig"
    # networkingMode from SSOT only: Resolve-MiosWslNetworkingMode never upgrades NAT to mirrored by Windows build.
    $targetNetMode = Resolve-MiosWslNetworkingMode
    $isMirrored = ($targetNetMode -eq 'mirrored')
    $loopback = [bool](Get-MiosTomlValue -Section 'wsl2' -Key 'host_address_loopback' -Default $true)
    $fwall = Get-MiosTomlValue -Section 'wsl2' -Key 'firewall' -Default $true
    if ($fwall -isnot [bool] -or -not $fwall) { throw 'mios.toml [wsl2].firewall=false disables the required inbound security policy; enable it before continuing.' }
    $wslFlag = { param([string]$Key) ([bool](Get-MiosTomlValue -Section 'wsl2' -Key $Key -Default $true)).ToString().ToLowerInvariant() }

    $defaultKeys = [ordered]@{
        memory              = "${RamGB}GB"
        processors          = "$Cpus"
        swap                = "4GB"
        networkingMode      = $targetNetMode
    }
    # localhostForwarding is a NAT-only setting; mirrored networking ignores it, so it is dropped there.
    if (-not $isMirrored) { $defaultKeys['localhostForwarding'] = & $wslFlag 'localhost_forwarding' }
    $defaultKeys['dnsTunneling']    = & $wslFlag 'dns_tunneling'
    $defaultKeys['autoProxy']       = & $wslFlag 'auto_proxy'
    $defaultKeys['guiApplications'] = & $wslFlag 'gui_applications'
    $defaultKeys['firewall'] = $fwall.ToString().ToLowerInvariant()

    $cfgRaw = if (Test-Path $wslCfg) { [string](Get-Content $wslCfg -Raw) } else { "" }

    if ($cfgRaw -notmatch "\[wsl2\]") {
        $block = @('[wsl2]', '# MiOS-managed -- host resources for MiOS-DEV')
        foreach ($kv in $defaultKeys.GetEnumerator()) { $block += "$($kv.Key)=$($kv.Value)" }
        $created = if ($cfgRaw.Trim()) { @($cfgRaw.TrimEnd() -split "\r?\n") + @('') + $block } else { $block }
        $created = Get-MiosWslExperimentalLines -Lines $created -NetworkingMode $targetNetMode -HostAddressLoopback $loopback
        [System.IO.File]::WriteAllLines($wslCfg, $created, (New-Object System.Text.UTF8Encoding($false)))
        Log-Ok ".wslconfig: wrote [wsl2] -- ${RamGB}GB RAM, $Cpus CPUs, $targetNetMode"
        if (-not $NoShutdown) {
            try { & wsl.exe --shutdown 2>$null | Out-Null } catch {}
        }
        return
    }

    $dropKeys = @(if ($isMirrored) { 'localhostForwarding' })
    $bootSectionKeys = @('systemd', 'command', 'enabled', 'appendWindowsPath',
                         'default', 'options', 'mountFsTab',
                         'generateHosts', 'generateResolvConf', 'hostname')
    $lines    = (Get-Content $wslCfg)
    $inWsl2   = $false
    $patched  = [System.Collections.Generic.List[string]]::new()
    $inserted = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $effectiveRam = "${RamGB}GB"
    $effectiveCpus = "$Cpus"
    $effectiveNetMode = $targetNetMode

    foreach ($line in $lines) {
        if ($line -match "^\s*\[wsl2\]\s*$") { $inWsl2 = $true; $patched.Add($line); continue }
        elseif ($line -match "^\s*\[")        { $inWsl2 = $false; $patched.Add($line); continue }
        if ($inWsl2 -and $line -match "^\s*([A-Za-z0-9_.-]+)\s*=\s*(.*)$") {
            $key = $Matches[1]
            $val = $Matches[2].Trim()
            if ($dropKeys -contains $key -or $bootSectionKeys -contains $key) { continue }
            if ($key -ieq 'processors') {
                if ($val -notmatch '^([0-9]+)(\s*[#;].*)?$') {
                    throw 'Existing WSL processors value must be an integer.'
                }
                if ([int]$Matches[1] -lt $cpuMinimum) { $val = "$cpuMinimum" }
            }
            if ($defaultKeys.Contains($key)) {
                # Preserve existing memory and processors limits unless -Force is specified
                if (-not $Force -and ($key -ieq 'memory' -or $key -ieq 'processors') -and $val) {
                    $patched.Add("$key=$val")
                    $null = $inserted.Add($key)
                    if ($key -ieq 'memory') { $effectiveRam = $val }
                    if ($key -ieq 'processors') { $effectiveCpus = $val }
                    continue
                }
                # networkingMode is the SSOT value, whatever the file held.
                if ($key -ieq 'networkingMode') {
                    $patched.Add("networkingMode=$targetNetMode")
                    $null = $inserted.Add($key)
                    $effectiveNetMode = $targetNetMode
                    continue
                }
                $patched.Add("$key=$($defaultKeys[$key])")
                $null = $inserted.Add($key)
                continue
            }
        }
        $patched.Add($line)
    }

    $missing = $defaultKeys.Keys | Where-Object { -not $inserted.Contains($_) }
    if ($missing) {
        $wsl2Match = ($patched | Select-String -Pattern "^\s*\[wsl2\]\s*$" | Select-Object -First 1)
        $insertIdx = if ($wsl2Match) { $wsl2Match.LineNumber } else { 0 }
        $offset = 0
        foreach ($key in $missing) {
            $patched.Insert($insertIdx + $offset, "$key=$($defaultKeys[$key])")
            $offset++
        }
    }
    $final = Get-MiosWslExperimentalLines -Lines $patched.ToArray() -NetworkingMode $targetNetMode -HostAddressLoopback $loopback
    # BOM-free UTF-8: a UTF-8 BOM makes WSL ignore [wsl2].
    [System.IO.File]::WriteAllLines($wslCfg, $final, (New-Object System.Text.UTF8Encoding($false)))
    Log-Ok ".wslconfig: merged [wsl2] -- $effectiveRam RAM, $effectiveCpus CPUs, $effectiveNetMode"
    if (-not $NoShutdown) {
        try { & wsl.exe --shutdown 2>$null | Out-Null } catch {}
    }
}

function ConvertTo-MiosNetworkPrefix {
    # The network address of IP/PrefixLength in CIDR form (192.168.1.37/24 -> 192.168.1.0/24).
    param([Parameter(Mandatory)][Net.IPAddress]$Address, [Parameter(Mandatory)][int]$PrefixLength)
    $bytes = $Address.GetAddressBytes()
    if ($PrefixLength -lt 1 -or $PrefixLength -gt ($bytes.Length * 8)) { throw 'Invalid prefix length.' }
    for ($b = 0; $b -lt $bytes.Length; $b++) {
        $keep = [math]::Min(8, [math]::Max(0, $PrefixLength - ($b * 8)))
        $bytes[$b] = $bytes[$b] -band [byte]((0xFF -shl (8 - $keep)) -band 0xFF)
    }
    return ([Net.IPAddress]::new($bytes)).ToString() + '/' + $PrefixLength
}

function Test-MiosPrefixWithin {
    # True when CIDR Inner lies wholly inside CIDR Outer (same family, at least as long a prefix, same network bits).
    param([Parameter(Mandatory)][string]$Inner, [Parameter(Mandatory)][string]$Outer)
    if ($Inner -notmatch '^(.+)/([0-9]{1,3})$') { return $false }; $iIp = [Net.IPAddress]::Parse($Matches[1]); $iLen = [int]$Matches[2]
    if ($Outer -notmatch '^(.+)/([0-9]{1,3})$') { return $false }; $oIp = [Net.IPAddress]::Parse($Matches[1]); $oLen = [int]$Matches[2]
    if ($iIp.AddressFamily -ne $oIp.AddressFamily -or $iLen -lt $oLen) { return $false }
    return ((ConvertTo-MiosNetworkPrefix -Address $iIp -PrefixLength $oLen) -eq (ConvertTo-MiosNetworkPrefix -Address $oIp -PrefixLength $oLen))
}

function Get-MiosVendorTomlValue {
    # A value from the system SSOT layers alone (the usr\share\mios\mios.toml tiers), never the operator or host layer:
    # the bound an elevated step applies to what the user-writable layer asks for. $Default when no vendor layer has it.
    param([Parameter(Mandatory)][string]$Section, [Parameter(Mandatory)][string]$Key, [Parameter(Mandatory)][AllowEmptyString()]$Default)
    $missing = [guid]::NewGuid().ToString('N')
    foreach ($layer in @(Resolve-MiosTomlLayers)) {
        if ([string]$layer.Path -notmatch '[\\/]usr[\\/]share[\\/]mios[\\/]mios\.toml$') { continue }
        $v = Get-MiosTomlValue -Section $Section -Key $Key -Default $missing -SourcePath $layer.Path
        if ($v -isnot [string] -or $v -ne $missing) {
            if ($Default -is [int] -and $v -isnot [int]) { $n = 0; if ([int]::TryParse([string]$v, [ref]$n)) { return $n }; continue }
            if ($Default -is [array] -and $v -isnot [array]) {
                $t = ([string]$v).Trim()
                if ($t -match '^\[(.*)\]$') { return @($Matches[1] -split ',' | ForEach-Object { $_.Trim().Trim('"', "'") } | Where-Object { $_ }) }
                continue
            }
            return $v
        }
    }
    return $Default
}

function Get-MiosLanExposurePlan {
    # The Windows-host exposure of MiOS-DEV, from mios.toml [firewall.windows] bounded by the system SSOT: expose and
    # profiles keep only operator entries the vendor list also has, and a remote entry is LocalSubnet or a parsed
    # address/CIDR (prefix 1 or longer) that the vendor scope also allows -- never a keyword, range, Any or /0. Port
    # numbers and stack_id come from the system SSOT alone, so the user-writable layer cannot point a key elsewhere.
    $plan = [pscustomobject]@{ Ports = [ordered]@{}; Profiles = @(); RemoteAddresses = @(); Refused = @() }
    $bound = {
        param([string]$Key)
        $vendor = @(Get-MiosVendorTomlValue -Section 'firewall.windows' -Key $Key -Default @())
        $effective = @(Get-MiosTomlValue -Section 'firewall.windows' -Key $Key -Default @())
        $kept = @(); $out = @()
        foreach ($item in $effective) {
            $item = ([string]$item).Trim()
            if (@($vendor | Where-Object { $_ -ieq $item }).Count) { if (-not @($kept | Where-Object { $_ -ieq $item }).Count) { $kept += $item } }
            else { $out += $item }
        }
        return [pscustomobject]@{ Vendor = $vendor; Kept = $kept; Outside = $out }
    }
    $stack = Get-MiosVendorTomlValue -Section 'ports' -Key 'stack_id' -Default 0
    if ($stack -isnot [int] -or $stack -lt 0) { $stack = 0; $plan.Refused += 'mios.toml [ports].stack_id is not a nonnegative integer; using 0' }
    $expose = & $bound 'expose'
    foreach ($svc in $expose.Outside) { $plan.Refused += "operator [firewall.windows].expose entry '$svc' is outside the system SSOT" }
    foreach ($svc in $expose.Kept) {
        $base = Get-MiosVendorTomlValue -Section 'ports' -Key $svc -Default 0
        $port = if ($base -is [int] -and $base -ge 1) { $base + ($stack * 10000) } else { 0 }
        if ($port -ge 1 -and $port -le 65535) { $plan.Ports[$svc] = $port } else { $plan.Refused += "$svc has no valid [ports].$svc value" }
    }
    # [firewall.windows].requires_wsl2 (system SSOT only): "<expose key>:<[wsl2] key>" is forwarded and opened only
    # while that layered [wsl2] switch is on -- not false, '' or 'none'. vnc waits on [wsl2].kms: wayvnc serves the MiOS
    # desktop, which MiOS-DEV has only with its vkms KMS device ([wsl2.kernel]). Any layer may turn a switch off.
    foreach ($gate in @(Get-MiosVendorTomlValue -Section 'firewall.windows' -Key 'requires_wsl2' -Default @())) {
        $gate = ([string]$gate).Trim()
        if ($gate -cnotmatch '^([A-Za-z0-9_]+):([A-Za-z0-9_]+)$') { $plan.Refused += "[firewall.windows].requires_wsl2 entry '$gate' is not <expose key>:<[wsl2] key>"; continue }
        $svc = $Matches[1]; $switch = $Matches[2]
        if (-not $plan.Ports.Contains($svc)) { continue }
        $value = ([string](Get-MiosTomlValue -Section 'wsl2' -Key $switch -Default '')).Trim()
        if (-not $value -or $value -ieq 'none' -or $value -ieq 'false') {
            $plan.Refused += "$svc waits on mios.toml [wsl2].$switch (it is '$value'); not forwarded"
            $plan.Ports.Remove($svc)
        }
    }
    $profiles = & $bound 'profiles'
    foreach ($p in $profiles.Outside) { $plan.Refused += "operator [firewall.windows].profiles entry '$p' is outside the system SSOT" }
    foreach ($p in $profiles.Kept) {
        $name = @('Domain', 'Private', 'Public') | Where-Object { $_ -ieq $p }
        if ($name) { $plan.Profiles += $name } else { $plan.Refused += "profile '$p' is not Domain, Private or Public" }
    }
    $parse = {
        param([string]$Entry)
        if ($Entry -ieq 'LocalSubnet') { return 'LocalSubnet' }
        $ipText = $Entry; $len = $null
        if ($Entry -match '^([^/]+)/([0-9]{1,3})$') { $ipText = $Matches[1]; $len = [int]$Matches[2] }
        $ip = $null
        if (-not [Net.IPAddress]::TryParse($ipText, [ref]$ip)) { return $null }
        $bits = if ($ip.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetwork) { 32 } else { 128 }
        if ($null -eq $len) { $len = $bits }
        if ($len -lt 1 -or $len -gt $bits -or $ip.Equals([Net.IPAddress]::Any) -or $ip.Equals([Net.IPAddress]::IPv6Any)) { return $null }
        return ConvertTo-MiosNetworkPrefix -Address $ip -PrefixLength $len
    }
    $vendorScope = @(@(Get-MiosVendorTomlValue -Section 'firewall.windows' -Key 'remote_addresses' -Default @()) | ForEach-Object { & $parse ([string]$_).Trim() } | Where-Object { $_ })
    foreach ($r in @(Get-MiosTomlValue -Section 'firewall.windows' -Key 'remote_addresses' -Default @())) {
        $r = ([string]$r).Trim()
        $canon = & $parse $r
        if (-not $canon) { $plan.Refused += "remote address '$r' is not LocalSubnet or a scoped address/CIDR"; continue }
        $inside = if ($canon -eq 'LocalSubnet') { $vendorScope -contains 'LocalSubnet' } else {
            @($vendorScope | Where-Object { $_ -ne 'LocalSubnet' -and (Test-MiosPrefixWithin -Inner $canon -Outer $_) }).Count -gt 0 }
        if (-not $inside) { $plan.Refused += "remote address '$r' is outside the system SSOT scope"; continue }
        if ($plan.RemoteAddresses -notcontains $r) { $plan.RemoteAddresses += $r }
    }
    # [firewall.windows].tailnet_only: exposed keys the tailnet alone reaches -- remote_addresses without LocalSubnet, on
    # the tailnet_interface adapter only. Any layer may add a key (that only narrows); none drops a vendor one. A
    # tailnet-only key with no tailnet address or interface is neither forwarded nor opened.
    $tailnetOnly = @(@(Get-MiosVendorTomlValue -Section 'firewall.windows' -Key 'tailnet_only' -Default @()) +
        @(Get-MiosTomlValue -Section 'firewall.windows' -Key 'tailnet_only' -Default @()) | ForEach-Object { ([string]$_).Trim() } | Where-Object { $_ })
    $tailnetIf = ([string](Get-MiosVendorTomlValue -Section 'firewall.windows' -Key 'tailnet_interface' -Default '')).Trim()
    $tailnetScope = @($plan.RemoteAddresses | Where-Object { $_ -ine 'LocalSubnet' })
    $plan | Add-Member -NotePropertyName Scopes -NotePropertyValue ([ordered]@{})
    $plan | Add-Member -NotePropertyName Interfaces -NotePropertyValue ([ordered]@{})
    foreach ($svc in @($plan.Ports.Keys)) {
        if (@($tailnetOnly | Where-Object { $_ -ieq $svc }).Count) {
            if (-not $tailnetIf -or -not $tailnetScope.Count) {
                $plan.Refused += "$svc is tailnet-only, but [firewall.windows] has no tailnet_interface or tailnet remote address; not exposed"
                $plan.Ports.Remove($svc)
                continue
            }
            $plan.Scopes[$svc] = $tailnetScope; $plan.Interfaces[$svc] = $tailnetIf
        } else { $plan.Scopes[$svc] = @($plan.RemoteAddresses); $plan.Interfaces[$svc] = '' }
    }
    # Windows rules MiOS tightens but does not own ([firewall.windows] scope_rules / disable_rules, system SSOT only),
    # by stable rule Name. Their prior state goes to rollback_file, which must sit under %ProgramData%\MiOS.
    $plan | Add-Member -NotePropertyName TailnetScope -NotePropertyValue @($tailnetScope)
    $plan | Add-Member -NotePropertyName TailnetInterface -NotePropertyValue $tailnetIf
    $ruleNames = { param([string]$Key) @(@(Get-MiosVendorTomlValue -Section 'firewall.windows' -Key $Key -Default @()) | ForEach-Object { ([string]$_).Trim() } | Where-Object { $_ }) }
    $plan | Add-Member -NotePropertyName ScopeRules -NotePropertyValue @(& $ruleNames 'scope_rules')
    $plan | Add-Member -NotePropertyName DisableRules -NotePropertyValue @(& $ruleNames 'disable_rules')
    $rollback = ([string](Get-MiosVendorTomlValue -Section 'firewall.windows' -Key 'rollback_file' -Default '')).Trim()
    $rbRoot = if ($env:ProgramData) { (Join-Path $env:ProgramData 'MiOS') + '\' } else { '' }
    if ($rollback -and ($rollback -notmatch '\.json$' -or ($rbRoot -and -not $rollback.StartsWith($rbRoot, [StringComparison]::OrdinalIgnoreCase)))) {
        $plan.Refused += "[firewall.windows].rollback_file '$rollback' is not a .json under $rbRoot; no Windows rule is tightened"
        $rollback = ''
    }
    $plan | Add-Member -NotePropertyName RollbackFile -NotePropertyValue $rollback
    return $plan
}

function Set-MiosLanFirewallRules {

    if (-not (Get-Command New-NetFirewallRule -ErrorAction SilentlyContinue)) {
        Log-Warn "Firewall: New-NetFirewallRule cmdlet not available; skipping LAN inbound rules"
        return
    }

    $plan = Get-MiosLanExposurePlan
    foreach ($r in $plan.Refused) { Log-Warn "Firewall: refused ($r)" }
    $scoped = ($plan.RemoteAddresses.Count -gt 0 -and $plan.Profiles.Count -gt 0)
    if (-not $scoped) {
        Log-Warn "LAN-FIREWALL-UNSCOPED: mios.toml [firewall.windows] resolved to no remote address or no profile; no MiOS-DEV LAN rule is opened"
    }
    # SearXNG gets no LAN rule: its one listener is loopback-only (mios.toml
    # [ports].searxng), so direct LAN forwarding to it is unsupported. The rule
    # an earlier run created is removed.
    $_searxngPort = Get-MiosSsotPort -Key 'searxng'
    if ($_searxngPort) {
        Remove-NetFirewallRule -DisplayName "MiOS - searxng ($_searxngPort/tcp)" -ErrorAction SilentlyContinue
        Log-Info "Firewall: no SearXNG LAN rule -- direct LAN forwarding is unsupported (loopback-only listener on mios.toml [ports].searxng, port $_searxngPort)"
    }
    else { Log-Warn "Firewall: mios.toml [ports].searxng does not resolve from any layer; no SearXNG LAN rule" }

    # Rule names carry the "MiOS - " prefix this function owns: one per exposed service. A MiOS rule for a service
    # that left [firewall.windows].expose (or every MiOS rule, when the scope is empty) is removed.
    $wanted = [ordered]@{}
    if ($scoped) { foreach ($svc in $plan.Ports.Keys) { $wanted["MiOS - $svc ($($plan.Ports[$svc])/tcp)"] = $svc } }
    foreach ($old in @(Get-NetFirewallRule -DisplayName 'MiOS - *' -ErrorAction SilentlyContinue | Where-Object { $_ })) {
        if (-not $wanted.Contains([string]$old.DisplayName)) {
            Remove-NetFirewallRule -DisplayName ([string]$old.DisplayName) -ErrorAction SilentlyContinue
            Write-Log "firewall: removed '$($old.DisplayName)' (not in mios.toml [firewall.windows].expose)"
        }
    }

    # Tighten the Windows rules MiOS does not own: scope_rules to the tailnet ranges on the tailnet adapter, disable_rules
    # switched off (never deleted). The first prior state of each is kept in rollback_file; Tailscale-In (tailscaled's
    # own, recreated by it) is never touched. Without a rollback file nothing is tightened.
    $ruleIfT = {
        param($Rule)
        if (-not (Get-Command Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)) { return '' }
        $a = [string](@($Rule | Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)[0].InterfaceAlias)
        if ($a -eq 'Any') { '' } else { $a }
    }
    $record = {
        param($Rule, [string]$Change)
        $book = [ordered]@{}
        if (Test-Path -LiteralPath $plan.RollbackFile) {
            try { $o = [IO.File]::ReadAllText($plan.RollbackFile) | ConvertFrom-Json; foreach ($pr in $o.PSObject.Properties) { $book[$pr.Name] = $pr.Value } } catch { }
        }
        if ($book.Contains([string]$Rule.Name)) { return }
        $af = @($Rule | Get-NetFirewallAddressFilter -ErrorAction SilentlyContinue)[0]
        $book[[string]$Rule.Name] = [ordered]@{
            DisplayName = [string]$Rule.DisplayName; Change = $Change; Enabled = [string]$Rule.Enabled
            RemoteAddress = @(@($af.RemoteAddress) | Where-Object { $null -ne $_ } | ForEach-Object { [string]$_ }); InterfaceAlias = (& $ruleIfT $Rule)
        }
        $dir = Split-Path -Parent $plan.RollbackFile
        if ($dir -and -not (Test-Path -LiteralPath $dir)) { $null = New-Item -ItemType Directory -Path $dir -Force }
        [IO.File]::WriteAllText($plan.RollbackFile, ($book | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
    }
    if ($plan.RollbackFile) {
        foreach ($n in @($plan.ScopeRules)) {
            $r = $null; try { $r = @(Get-NetFirewallRule -Name $n -ErrorAction Stop)[0] } catch { $r = $null }
            if (-not $r -or [string]$r.DisplayName -eq 'Tailscale-In') { continue }
            if (-not $plan.TailnetScope.Count -or -not $plan.TailnetInterface) { Log-Warn "firewall: no tailnet scope to narrow '$n' to; left as it is"; continue }
            try {
                & $record $r 'scope'
                Set-NetFirewallRule -Name $n -RemoteAddress $plan.TailnetScope -InterfaceAlias $plan.TailnetInterface -ErrorAction Stop
                Write-Log "firewall: narrowed '$($r.DisplayName)' to $($plan.TailnetScope -join ',') on $($plan.TailnetInterface)"
            } catch { Log-Warn ("firewall: could not narrow '$n': " + $_.Exception.Message) }
        }
        foreach ($n in @($plan.DisableRules)) {
            $r = $null; try { $r = @(Get-NetFirewallRule -Name $n -ErrorAction Stop)[0] } catch { $r = $null }
            if (-not $r -or [string]$r.DisplayName -eq 'Tailscale-In' -or [string]$r.Enabled -ne 'True') { continue }
            try {
                & $record $r 'disable'
                Disable-NetFirewallRule -Name $n -ErrorAction Stop
                Write-Log "firewall: disabled '$($r.DisplayName)' (prior state in $($plan.RollbackFile))"
            } catch { Log-Warn ("firewall: could not disable '$n': " + $_.Exception.Message) }
        }
    }
    if (-not $scoped) { return }

    $profileText = $plan.Profiles -join ','
    $applied = New-Object System.Collections.Generic.List[string]
    # The interface alias a Defender rule is bound to, '' for any interface (also where the interface-filter cmdlet is absent).
    $ruleIf = {
        param($Rule)
        if (-not (Get-Command Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)) { return '' }
        $a = [string](@($Rule | Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)[0].InterfaceAlias)
        if ($a -eq 'Any') { '' } else { $a }
    }
    foreach ($name in @($wanted.Keys)) {
        $svc = $wanted[$name]; $port = [int]$plan.Ports[$svc]
        $scope = @($plan.Scopes[$svc]); $alias = [string]$plan.Interfaces[$svc]
        # A tailnet-only rule is bound to the tailnet adapter; every other rule is left on any interface.
        $ifArgs = @{}; if ($alias) { $ifArgs['InterfaceAlias'] = $alias }
        try {
            $existing = Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue
            if ($existing) {
                $haveIf = & $ruleIf $existing
                if ($haveIf -ne $alias) {
                    # The interface binding changed: recreate rather than leave the old binding in place.
                    Remove-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue
                    $existing = $null
                }
            }
            if ($existing) {
                # Idempotent re-run: refresh action / profile / port / scope.
                Set-NetFirewallRule -DisplayName $name `
                    -Enabled True -Action Allow -Direction Inbound `
                    -Profile $profileText -RemoteAddress $scope @ifArgs -ErrorAction Stop
                $existing | Get-NetFirewallPortFilter -ErrorAction SilentlyContinue |
                    Set-NetFirewallPortFilter -Protocol TCP -LocalPort $port -ErrorAction SilentlyContinue
                Write-Log "firewall: refreshed '$name' on profiles $profileText from $($scope -join ',')$(if ($alias) { " on $alias" })"
            } else {
                New-NetFirewallRule -DisplayName $name `
                    -Description "MiOS LAN inbound (auto-generated by mios-bootstrap from mios.toml [firewall.windows])" `
                    -Direction Inbound -Action Allow -Protocol TCP -LocalPort $port `
                    -Profile $profileText -RemoteAddress $scope @ifArgs -ErrorAction Stop | Out-Null
                Write-Log "firewall: created '$name' (TCP $port) on profiles $profileText from $($scope -join ',')$(if ($alias) { " on $alias" })"
            }
            $applied.Add("$svc/$port")
        } catch {
            Log-Warn ("firewall: could not add '$name': " + $_.Exception.Message)
        }
    }
    if ($applied.Count -gt 0) {
        Log-Ok ("Windows Firewall: LAN inbound rules on $profileText from $($plan.RemoteAddresses -join ', ') for " + ($applied -join ', '))
    }
}

function Set-MiosLanPortProxy {
    # Under mirrored networking Windows already exposes container ports on the host, so netsh portproxy is both
    # impossible (no distinct VM eth0) and unnecessary. The mode is the SSOT one every .wslconfig writer renders.
    param([string]$WslAddress = '')   # the VM address resolved before elevation; empty asks WSL here
    if ((Resolve-MiosWslNetworkingMode) -eq 'mirrored') {
        Log-Ok "portproxy: skipped (mios.toml [wsl2].networking_mode=mirrored exposes container ports on the host directly)"
        return
    }
    $plan = Get-MiosLanExposurePlan
    # SearXNG is not forwarded: its one listener is loopback-only (mios.toml
    # [ports].searxng), which the VM's eth0 IP never reaches, so direct LAN
    # forwarding to it is unsupported. The mapping an earlier run added is removed.
    $_searxngPort = Get-MiosSsotPort -Key 'searxng'
    if ($_searxngPort) {
        & netsh interface portproxy delete v4tov4 listenaddress=0.0.0.0 listenport=$_searxngPort 2>&1 | Out-Null
        Log-Info "portproxy: SearXNG is not forwarded -- direct LAN forwarding is unsupported (loopback-only listener on mios.toml [ports].searxng, port $_searxngPort)"
    }
    else { Log-Warn "portproxy: mios.toml [ports].searxng does not resolve from any layer; SearXNG is not forwarded" }

    if ($WslAddress) { $_wslIp = $WslAddress; $_wslDistro = 'the operator-resolved address' }
    else { $_vm = Resolve-MiosWslVmAddress; $_wslIp = $_vm.Address; $_wslDistro = $_vm.Distro }
    if (-not $_wslIp -or $_wslIp -notmatch '^\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}$') {
        Log-Warn "portproxy: could not resolve a clean WSL VM IP of '$_wslDistro' (got: '$_wslIp') -- skipping forwarding"
        return
    }
    Write-Log "portproxy: WSL VM ip = $_wslIp"

    # A 0.0.0.0 forward of a MiOS [ports] value that is no longer exposed (one an earlier run added) is removed; forwards
    # of ports MiOS does not own are left alone.
    $wanted = @($plan.Ports.Values | ForEach-Object { [string]$_ })
    $owned = Get-MiosVendorPortSet
    foreach ($line in @(& netsh interface portproxy show v4tov4 2>$null)) {
        if ([string]$line -notmatch '^\s*0\.0\.0\.0\s+([0-9]+)\s+\S+\s+([0-9]+)\s*$') { continue }
        $listen = $Matches[1]
        if ($owned.ContainsKey($listen) -and $wanted -notcontains $listen) {
            & netsh interface portproxy delete v4tov4 listenaddress=0.0.0.0 listenport=$listen 2>&1 | Out-Null
            Write-Log "portproxy: removed 0.0.0.0:$listen (not in mios.toml [firewall.windows].expose)"
        }
    }

    # Only [firewall.windows].expose ports are forwarded; the Windows Defender rules Set-MiosLanFirewallRules scopes to
    # remote_addresses decide who reaches them.
    foreach ($svc in $plan.Ports.Keys) {
        $port = [int]$plan.Ports[$svc]
        # Drop any prior rule (idempotent re-run).
        & netsh interface portproxy delete v4tov4 listenaddress=0.0.0.0 listenport=$port 2>&1 | Out-Null
        $r = & netsh interface portproxy add v4tov4 `
                  listenaddress=0.0.0.0 listenport=$port `
                  connectaddress=$_wslIp connectport=$port 2>&1
        if ($LASTEXITCODE -eq 0) {
            Write-Log "portproxy: 0.0.0.0:$port -> ${_wslIp}:$port ($svc)"
        } else {
            Log-Warn "portproxy add for $svc :$port failed: $($r -join ' ')"
        }
    }

    # Ensure the ipv4-listen helper service is up (netsh portproxy
    # depends on IPHelper running -- a fresh Server SKU sometimes
    # ships it Disabled).
    try {
        $svc = Get-Service -Name iphlpsvc -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -ne 'Running') {
            Set-Service -Name iphlpsvc -StartupType Automatic -ErrorAction SilentlyContinue
            Start-Service -Name iphlpsvc -ErrorAction SilentlyContinue
        }
    } catch {}
}

function Resolve-MiosWslVmAddress {
    # The NAT guest's eth0 IPv4 address from the registered builder distribution (WSL registers the podman machine as
    # podman-<machine>). Only the unelevated build's own token sees its WSL distributions, so the elevated worker is
    # handed this address and never asks WSL itself.
    $distro = try { Resolve-MiosBuilderDistribution $DevDistro } catch { $DevDistro }
    $address = $null
    try {
        $prevUtf8 = $env:WSL_UTF8
        $env:WSL_UTF8 = '1'
        $raw = (& wsl.exe -d $distro --user root -- sh -c "ip -4 -o addr show eth0" 2>$null) -join "`n"
        $env:WSL_UTF8 = $prevUtf8
        $m = [regex]::Match($raw, '\binet\s+(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b')
        if ($m.Success) { $address = $m.Groups[1].Value }
    } catch {}
    return [pscustomobject]@{ Distro = $distro; Address = $address }
}

function Get-MiosVendorPortSet {
    # Every port the system SSOT assigns in [ports], shifted by [ports].stack_id * 10000, keyed as strings: the portproxy
    # listeners MiOS owns, the only forwards it removes once they leave [firewall.windows].expose.
    $stack = Get-MiosVendorTomlValue -Section 'ports' -Key 'stack_id' -Default 0
    if ($stack -isnot [int] -or $stack -lt 0) { $stack = 0 }
    $owned = @{}
    foreach ($layer in @(Resolve-MiosTomlLayers)) {
        if ([string]$layer.Path -notmatch '[\\/]usr[\\/]share[\\/]mios[\\/]mios\.toml$') { continue }
        $body = [regex]::Match([string]$layer.Text, '(?ms)^\[ports\][ \t]*\r?\n(?<body>.*?)(?=^\[[^\]]+\]|\z)').Groups['body'].Value
        foreach ($m in [regex]::Matches($body, '(?m)^[ \t]*[a-z][a-z0-9_]*[ \t]*=[ \t]*([0-9]{1,5})\b')) { $owned[[string]([int]$m.Groups[1].Value + ($stack * 10000))] = $true }
    }
    return $owned
}

function Update-MiosLanPortProxyTarget {
    # Body of the SYSTEM refresh task: re-points existing same-port 0.0.0.0 forwards on Ports to the VM address WSL
    # records for the account (HKU Lxss NatIpAddress), which moves when WSL picks a new NAT subnet. Adds nothing,
    # skips loopback targets, and takes only what Test-MiosWslNatAddress accepts. Exit 2 refused, 3 failed.
    param(
        [int[]]$Ports,
        [string]$OperatorSid,
        [string]$Netsh = "$env:SystemRoot\System32\netsh.exe",
        [scriptblock]$Read = { param($Key, $Name) $v = Get-ItemProperty -LiteralPath $Key -Name $Name -ErrorAction SilentlyContinue; if ($v) { [string]$v.$Name } }
    )
    $ip = [string](& $Read "Registry::HKEY_USERS\$OperatorSid\Software\Microsoft\Windows\CurrentVersion\Lxss" 'NatIpAddress')
    $result = { param($Status, $Changed, $Reason) [pscustomobject]@{ Status = $Status; Address = $ip; Changed = @($Changed); Reason = $Reason } }
    if (-not $ip) { return (& $result 'no-address' @() 'WSL records no NAT VM address for this account') }
    if (-not @(Get-NetIPAddress -AddressFamily IPv4 -AddressState Preferred -ErrorAction SilentlyContinue | Where-Object { [string]$_.InterfaceAlias -like 'vEthernet (WSL*' }).Count) {
        return (& $result 'no-network' @() 'this host has no WSL network yet')
    }
    if (-not (Test-MiosWslNatAddress $ip)) { return (& $result 'refused' @() "'$ip' is not a guest address on this host's WSL network") }
    $wanted = @{}
    foreach ($p in @($Ports)) { if ($p -ge 1 -and $p -le 65535) { $wanted[[string]$p] = $true } }
    $changed = @(); $failed = @()
    foreach ($line in @(& $Netsh interface portproxy show v4tov4 2>$null)) {
        if ([string]$line -notmatch '^\s*0\.0\.0\.0\s+([0-9]+)\s+(\S+)\s+([0-9]+)\s*$') { continue }
        $listen = $Matches[1]; $target = $Matches[2]; $connect = $Matches[3]
        if (-not $wanted.ContainsKey($listen) -or $connect -ne $listen -or $target -eq $ip -or $target -like '127.*') { continue }
        $null = & $Netsh interface portproxy set v4tov4 listenaddress=0.0.0.0 listenport=$listen connectaddress=$ip connectport=$listen 2>&1
        if ($LASTEXITCODE -eq 0) { $changed += "$listen ($target -> $ip)" } else { $failed += $listen }
    }
    if ($failed.Count) { return (& $result 'failed' $changed "could not re-point $($failed -join ',')") }
    if ($changed.Count) { return (& $result 'retargeted' $changed '') }
    return (& $result 'current' @() '')
}

function Get-MiosLanPortProxyRefreshTask {
    # The refresh task this build keeps for one account: plan ports (none under mirrored), command line and SDDL.
    # Built from this script's function bodies with LF line ends, so the drift check and the worker agree on it.
    param([Parameter(Mandatory)][string]$OperatorSid)
    $ports = @()
    if ((Resolve-MiosWslNetworkingMode) -ne 'mirrored') {
        $ports = @((Get-MiosLanExposurePlan).Ports.Values | ForEach-Object { [int]$_ } | Where-Object { $_ -ge 1 -and $_ -le 65535 } | Sort-Object -Unique)
    }
    $script = (@('ConvertTo-MiosNetworkPrefix', 'Test-MiosPrefixWithin', 'Test-MiosWslNatAddress', 'Update-MiosLanPortProxyTarget') |
        ForEach-Object { "function $_ {$((Get-Item "function:$_").ScriptBlock.ToString())}" }) -join "`n"
    $script = ($script + "`n`$r = Update-MiosLanPortProxyTarget -Ports @($($ports -join ',')) -OperatorSid '$OperatorSid'`n" +
        "exit (@{ refused = 2; failed = 3 })[[string]`$r.Status]`n").Replace("`r`n", "`n")
    [pscustomobject]@{
        Path = '\MiOS\'; Name = 'MiOS-DEV-PortProxy-Refresh'; Ports = $ports
        Execute = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
        Argument = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
        # SYSTEM and Administrators own it; the account it serves may only read it, which is what lets that account's
        # unelevated drift check see it at all (a standard account sees no task another account registered).
        Sddl = "D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$OperatorSid)"
    }
}

function Get-MiosTokenSid {
    # The SID of the account this build runs as, whose WSL VM the refresh task serves when no worker is involved.
    [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
}

function Register-MiosLanPortProxyRefresh {
    # Update-MiosLanPortProxyTarget as a SYSTEM task every 5 minutes for the forwarded ports, removed when none are.
    # The body rides in -EncodedCommand, so there is no script file to tamper with; the worker passes the origin's SID.
    param([Parameter(Mandatory)][string]$OperatorSid)
    if ($OperatorSid -notmatch '^S-1-5-21(-[0-9]+){4}$') { throw "portproxy refresh: '$OperatorSid' is not an account SID" }
    $want = Get-MiosLanPortProxyRefreshTask -OperatorSid $OperatorSid
    if (-not $want.Ports.Count) {
        if (Get-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -ErrorAction SilentlyContinue) {
            Unregister-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -Confirm:$false -ErrorAction Stop
            Write-Log "portproxy refresh: removed $($want.Path)$($want.Name) (no port is forwarded)"
        }
        return
    }
    $task = New-ScheduledTask -Action (New-ScheduledTaskAction -Execute $want.Execute -Argument $want.Argument) `
        -Trigger (New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 5)) `
        -Principal (New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest) `
        -Settings (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 2)) `
        -Description "MiOS (mios-bootstrap): re-points the 0.0.0.0 portproxy forwards of $($want.Ports -join ',') to the MiOS-DEV WSL VM address"
    $task.SecurityDescriptor = $want.Sddl
    Register-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -InputObject $task -Force -ErrorAction Stop | Out-Null
    Write-Log "portproxy refresh: $($want.Path)$($want.Name) keeps the forwards of $($want.Ports -join ',') on the MiOS-DEV VM address (every 5 minutes, as SYSTEM)"
}

function Update-MiosTetherMetric {
    # Body of the SYSTEM tether task: gives every USB phone network (Android NCM/RNDIS, iPhone) the interface metric
    # Metric, so Windows, and a mirrored MiOS-DEV with it, keeps Wi-Fi or a wired link as the default route. The phone's
    # network and its ADB interface stay usable. Matched by driver, as 30-mios-tether-metric.conf does on Linux.
    param([Parameter(Mandatory)][int]$Metric)
    $changed = @(); $failed = @()
    foreach ($nic in @(Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { [string]$_.InterfaceDescription -match '^(UsbNcm Host Device|Remote NDIS|Apple Mobile Device Ethernet)' })) {
        foreach ($if in @(Get-NetIPInterface -InterfaceIndex $nic.ifIndex -ErrorAction SilentlyContinue)) {
            if ([string]$if.AutomaticMetric -eq 'Disabled' -and [int]$if.InterfaceMetric -eq $Metric) { continue }
            try {
                Set-NetIPInterface -InterfaceIndex $nic.ifIndex -AddressFamily $if.AddressFamily -InterfaceMetric $Metric -ErrorAction Stop
                $changed += "$($nic.Name) $($if.AddressFamily)"
            } catch { $failed += "$($nic.Name) $($if.AddressFamily)" }
        }
    }
    $status = if ($failed.Count) { 'failed' } elseif ($changed.Count) { 'changed' } else { 'current' }
    return [pscustomobject]@{ Status = $status; Changed = $changed; Failed = $failed }
}

function Get-MiosTetherMetricTask {
    # The tether task this build keeps for one account. Metric 0 ([wsl2].tether_route_metric off or invalid) means none.
    param([Parameter(Mandatory)][string]$OperatorSid)
    $metric = 0
    if (-not [int]::TryParse([string](Get-MiosTomlValue -Section 'wsl2' -Key 'tether_route_metric' -Default 0), [ref]$metric) -or $metric -lt 0 -or $metric -gt 9999) { $metric = 0 }
    $script = ("function Update-MiosTetherMetric {$((Get-Item 'function:Update-MiosTetherMetric').ScriptBlock.ToString())}`n" +
        "`$r = Update-MiosTetherMetric -Metric $metric`nexit [int](`$r.Status -eq 'failed')`n").Replace("`r`n", "`n")
    [pscustomobject]@{
        Path = '\MiOS\'; Name = 'MiOS-Tether-Metric'; Metric = $metric
        Execute = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
        Argument = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
        # Event 10000: a network connected. It fires when a phone is plugged in, whatever port or adapter instance it gets.
        Subscription = '<QueryList><Query Id="0" Path="Microsoft-Windows-NetworkProfile/Operational"><Select Path="Microsoft-Windows-NetworkProfile/Operational">*[System[EventID=10000]]</Select></Query></QueryList>'
        Sddl = "D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$OperatorSid)"
    }
}

function New-MiosEventTrigger {
    # New-ScheduledTaskTrigger has no event trigger.
    param([Parameter(Mandatory)][string]$Subscription)
    $class = Get-CimClass -ClassName MSFT_TaskEventTrigger -Namespace Root/Microsoft/Windows/TaskScheduler
    New-CimInstance -CimClass $class -ClientOnly -Property @{ Enabled = $true; Subscription = $Subscription }
}

function Test-MiosWifiKept {
    # Whether Windows keeps Wi-Fi beside an Ethernet link. By default it drops Wi-Fi once traffic falls, and a USB phone
    # counts as Ethernet, so the route metric alone leaves the phone as the only connection.
    0 -eq (Get-ItemProperty -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WcmSvc\GroupPolicy' -Name fMinimizeConnections -ErrorAction SilentlyContinue).fMinimizeConnections
}

function Set-MiosWifiKept {
    param([Parameter(Mandatory)][bool]$Keep)
    if ((Test-MiosWifiKept) -eq $Keep) { return }
    $key = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WcmSvc\GroupPolicy'
    if ($Keep) {
        if (-not (Test-Path $key)) { New-Item -Path $key -Force -ErrorAction Stop | Out-Null }
        New-ItemProperty -Path $key -Name fMinimizeConnections -PropertyType DWord -Value 0 -Force -ErrorAction Stop | Out-Null
    } else { Remove-ItemProperty -Path $key -Name fMinimizeConnections -ErrorAction Stop }
    & gpupdate.exe /target:computer /force 2>&1 | Out-Null
    Write-Log "tether metric: Windows $(if ($Keep) { 'keeps Wi-Fi connected beside a USB phone or wired link' } else { 'default Wi-Fi handling restored' })"
}

function Register-MiosTetherMetric {
    # Update-MiosTetherMetric as a SYSTEM task at startup and at each network connection, and once now.
    param([Parameter(Mandatory)][string]$OperatorSid)
    if ($OperatorSid -notmatch '^S-1-5-21(-[0-9]+){4}$') { throw "tether metric: '$OperatorSid' is not an account SID" }
    $want = Get-MiosTetherMetricTask -OperatorSid $OperatorSid
    if (-not $want.Metric) {
        # The policy is MiOS's only where its task is, so an operator's own setting stays.
        if (Get-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -ErrorAction SilentlyContinue) {
            Unregister-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -Confirm:$false -ErrorAction Stop
            Write-Log "tether metric: removed $($want.Path)$($want.Name) ([wsl2].tether_route_metric is off)"
            Set-MiosWifiKept -Keep $false
        }
        return
    }
    $task = New-ScheduledTask -Action (New-ScheduledTaskAction -Execute $want.Execute -Argument $want.Argument) `
        -Trigger @((New-ScheduledTaskTrigger -AtStartup), (New-MiosEventTrigger -Subscription $want.Subscription)) `
        -Principal (New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest) `
        -Settings (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -MultipleInstances Queue -ExecutionTimeLimit (New-TimeSpan -Minutes 2)) `
        -Description "MiOS (mios-bootstrap): keeps USB phone networks at route metric $($want.Metric), below Wi-Fi and wired links"
    $task.SecurityDescriptor = $want.Sddl
    Register-ScheduledTask -TaskPath $want.Path -TaskName $want.Name -InputObject $task -Force -ErrorAction Stop | Out-Null
    $r = Update-MiosTetherMetric -Metric $want.Metric
    Write-Log "tether metric: $($want.Path)$($want.Name) keeps USB phone networks at metric $($want.Metric) (now: $($r.Status))"
    Set-MiosWifiKept -Keep $true
}

function Get-MiosLanExposureDrift {
    # Read-only: each change Set-MiosLanFirewallRules, Set-MiosLanPortProxy and Register-MiosLanPortProxyRefresh would
    # make here, one line per difference, against the plan they apply. All three read back without elevation, so
    # Invoke-MiosLanExposure asks for UAC only when this returns something. Windows reads scopes back in mask form and
    # profiles in its own order; both are compared canonically.
    param([string]$WslAddress = '')
    $drift = New-Object System.Collections.Generic.List[string]
    $plan = Get-MiosLanExposurePlan
    $scoped = ($plan.RemoteAddresses.Count -gt 0 -and $plan.Profiles.Count -gt 0)
    $wanted = [ordered]@{}
    if ($scoped) { foreach ($svc in $plan.Ports.Keys) { $wanted["MiOS - $svc ($($plan.Ports[$svc])/tcp)"] = [string]$plan.Ports[$svc] } }
    $canon = {
        param($Items)
        (@(@($Items) | Where-Object { $null -ne $_ } | ForEach-Object {
            $t = ([string]$_).Trim()
            if ($t -ieq 'LocalSubnet') { 'LocalSubnet' } else { ConvertTo-MiosCanonicalPrefix $t }
        } | Sort-Object -Unique)) -join ','
    }
    # The interface alias a Defender rule is bound to, '' for any interface (also where the interface-filter cmdlet is absent).
    $ruleIf = {
        param($Rule)
        if (-not (Get-Command Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)) { return '' }
        $a = [string](@($Rule | Get-NetFirewallInterfaceFilter -ErrorAction SilentlyContinue)[0].InterfaceAlias)
        if ($a -eq 'Any') { '' } else { $a }
    }
    $svcOf = @{}
    foreach ($svc in @($plan.Ports.Keys)) { $svcOf["MiOS - $svc ($($plan.Ports[$svc])/tcp)"] = $svc }
    $wantProfiles = (@($plan.Profiles) | Sort-Object -Unique) -join ','
    $present = @{}
    foreach ($r in @(Get-NetFirewallRule -DisplayName 'MiOS - *' -ErrorAction SilentlyContinue | Where-Object { $_ })) {
        $name = [string]$r.DisplayName
        $present[$name] = $true
        if (-not $wanted.Contains($name)) { $drift.Add("remove Defender rule '$name'"); continue }
        $svc = $svcOf[$name]
        $wantScope = & $canon $plan.Scopes[$svc]
        $wantIf = [string]$plan.Interfaces[$svc]
        $pf = @($r | Get-NetFirewallPortFilter -ErrorAction SilentlyContinue)[0]
        $af = @($r | Get-NetFirewallAddressFilter -ErrorAction SilentlyContinue)[0]
        $haveIf = & $ruleIf $r
        $profiles = (@(([string]$r.Profile) -split '[,\s]+' | Where-Object { $_ }) | Sort-Object -Unique) -join ','
        $ports = (@($pf.LocalPort) | Where-Object { $null -ne $_ } | ForEach-Object { [string]$_ }) -join ','
        if ([string]$r.Enabled -ne 'True' -or [string]$r.Action -ne 'Allow' -or [string]$r.Direction -ne 'Inbound' -or
            [string]$pf.Protocol -ne 'TCP' -or $ports -ne $wanted[$name] -or $profiles -ne $wantProfiles -or
            (& $canon $af.RemoteAddress) -ne $wantScope -or $haveIf -ne $wantIf) { $drift.Add("refresh Defender rule '$name'") }
    }
    foreach ($name in @($wanted.Keys)) { if (-not $present.ContainsKey($name)) { $drift.Add("create Defender rule '$name'") } }
    # The Windows rules MiOS tightens (Set-MiosLanFirewallRules): narrowed to the tailnet, or switched off.
    if ($plan.RollbackFile) {
        $tailScope = & $canon $plan.TailnetScope
        foreach ($n in @($plan.ScopeRules)) {
            $r = $null; try { $r = @(Get-NetFirewallRule -Name $n -ErrorAction Stop)[0] } catch { $r = $null }
            if (-not $r -or [string]$r.DisplayName -eq 'Tailscale-In' -or -not $plan.TailnetScope.Count -or -not $plan.TailnetInterface) { continue }
            $af = @($r | Get-NetFirewallAddressFilter -ErrorAction SilentlyContinue)[0]
            if ((& $canon $af.RemoteAddress) -ne $tailScope -or (& $ruleIf $r) -ne $plan.TailnetInterface) { $drift.Add("narrow Windows rule '$n' to the tailnet") }
        }
        foreach ($n in @($plan.DisableRules)) {
            $r = $null; try { $r = @(Get-NetFirewallRule -Name $n -ErrorAction Stop)[0] } catch { $r = $null }
            if ($r -and [string]$r.DisplayName -ne 'Tailscale-In' -and [string]$r.Enabled -eq 'True') { $drift.Add("disable Windows rule '$n'") }
        }
    }
    # The port proxy follows Set-MiosLanPortProxy: nothing under mirrored networking, and nothing to measure without a
    # VM address (it skips forwarding then too).
    if ((Resolve-MiosWslNetworkingMode) -ne 'mirrored' -and $WslAddress) {
        $forwards = @{}
        foreach ($line in @(& netsh interface portproxy show v4tov4 2>$null)) {
            if ([string]$line -match '^\s*0\.0\.0\.0\s+([0-9]+)\s+(\S+)\s+([0-9]+)\s*$') { $forwards[$Matches[1]] = "$($Matches[2]):$($Matches[3])" }
        }
        $want = @($plan.Ports.Values | ForEach-Object { [string]$_ })
        foreach ($port in $want) { if ($forwards[$port] -ne "${WslAddress}:$port") { $drift.Add("forward 0.0.0.0:$port to ${WslAddress}:$port") } }
        $owned = Get-MiosVendorPortSet
        foreach ($listen in @($forwards.Keys)) { if ($owned.ContainsKey($listen) -and $want -notcontains $listen) { $drift.Add("remove forward 0.0.0.0:$listen") } }
    }
    # Refresh task: this build's exact command line while ports are forwarded, absent otherwise. Each registration
    # grants its account read, so a task this token cannot see is registered again; removal needs a visible task.
    $refresh = Get-MiosLanPortProxyRefreshTask -OperatorSid (Get-MiosTokenSid)
    $task = Get-ScheduledTask -TaskPath $refresh.Path -TaskName $refresh.Name -ErrorAction SilentlyContinue
    if ($refresh.Ports.Count) {
        if (-not $task -or @($task.Actions).Count -ne 1 -or [string]$task.Actions[0].Execute -ne $refresh.Execute -or
            [string]$task.Actions[0].Arguments -cne $refresh.Argument -or [string]$task.Principal.UserId -notin @('SYSTEM', 'S-1-5-18')) {
            $drift.Add('register the portproxy refresh task')
        }
    } elseif ($task) { $drift.Add('remove the portproxy refresh task') }
    # Tether task: this build's exact command line while [wsl2].tether_route_metric is on, absent otherwise.
    $tether = Get-MiosTetherMetricTask -OperatorSid (Get-MiosTokenSid)
    $task = Get-ScheduledTask -TaskPath $tether.Path -TaskName $tether.Name -ErrorAction SilentlyContinue
    if ($tether.Metric) {
        if (-not $task -or @($task.Actions).Count -ne 1 -or [string]$task.Actions[0].Execute -ne $tether.Execute -or
            [string]$task.Actions[0].Arguments -cne $tether.Argument -or [string]$task.Principal.UserId -notin @('SYSTEM', 'S-1-5-18')) {
            $drift.Add('register the USB tether metric task')
        }
        if (-not (Test-MiosWifiKept)) { $drift.Add('keep Wi-Fi connected beside a USB phone or wired link') }
    } elseif ($task) { $drift.Add('remove the USB tether metric task') }
    return $drift.ToArray()
}

function Get-MiosLanExposureLayers {
    # The resolved TOML layers, each cut down to the three sections the Phase-4 exposure reads -- [firewall.windows],
    # [wsl2] and [ports] -- in the same order and under the same paths, so the elevated worker resolves exactly the plan
    # this token does. Every other section stays here: credentials ([identity], [auth], ...) never cross to the worker.
    foreach ($layer in @(Resolve-MiosTomlLayers)) {
        $kept = New-Object System.Collections.Generic.List[string]
        $on = $false
        foreach ($line in ([string]$layer.Text -split "\r?\n")) {
            if ($line -match '^\s*\[\[') { $on = $false; continue }
            if ($line -match '^\s*\[\s*([A-Za-z0-9_][A-Za-z0-9_.\-]*)\s*\]\s*(#.*)?$') {
                $on = ($Matches[1] -cmatch '^(firewall\.windows|wsl2|ports)$')
                if ($on) { $kept.Add("[$($Matches[1])]") }
                continue
            }
            if ($line -match '^\[') { $on = $false; continue }
            if ($on) { $kept.Add($line) }
        }
        [pscustomobject]@{ Path = [string]$layer.Path; Text = ($kept -join "`n") }
    }
}

function Test-MiosLanExposureLayerText {
    # True when a layer holds nothing but what Get-MiosLanExposureLayers keeps: no array table, and no section header
    # other than [firewall.windows], [wsl2] or [ports]. The elevated worker refuses any other layer.
    param([AllowEmptyString()][string]$Text)
    foreach ($line in ($Text -split "\r?\n")) {
        if ($line -match '^\s*\[\[') { return $false }
        if ($line -match '^\s*\[\s*([A-Za-z0-9_][A-Za-z0-9_.\-]*)\s*\]\s*(#.*)?$' -and $Matches[1] -cnotmatch '^(firewall\.windows|wsl2|ports)$') { return $false }
        if ($line -match '^\[' -and $line -cnotmatch '^\[(firewall\.windows|wsl2|ports)\]\s*(#.*)?$') { return $false }
    }
    return $true
}

function Test-MiosWslNatAddress {
    # True when IPv4 Address is a guest address inside a preferred prefix of this host's WSL virtual adapter
    # (vEthernet (WSL ...)): the only place the elevated worker points MiOS-DEV's exposed ports at.
    param([Parameter(Mandatory)][string]$Address)
    $ip = $null
    if ($Address -notmatch '^\d{1,3}(\.\d{1,3}){3}$' -or -not [Net.IPAddress]::TryParse($Address, [ref]$ip)) { return $false }
    foreach ($a in @(Get-NetIPAddress -AddressFamily IPv4 -AddressState Preferred -ErrorAction SilentlyContinue | Where-Object { [string]$_.InterfaceAlias -like 'vEthernet (WSL*' })) {
        $len = [int]$a.PrefixLength
        if ($len -lt 8 -or $len -gt 30 -or [string]$a.IPAddress -eq $Address) { continue }
        $net = ConvertTo-MiosNetworkPrefix -Address ([Net.IPAddress]::Parse([string]$a.IPAddress)) -PrefixLength $len
        if (Test-MiosPrefixWithin -Inner "$Address/32" -Outer $net) { return $true }
    }
    return $false
}

function Invoke-MiosLanExposureRequest {
    # The elevated side: check the request, then apply the Phase-4 exposure from exactly the layers it carries. Only
    # [firewall.windows], [wsl2] and [ports] may arrive, and forwards may only point into this host's WSL network, so a
    # request can never open more than the plan those sections resolve to.
    param([Parameter(Mandatory)]$Request, [string]$OperatorSid = '')   # the verified origin's owner, never a request field
    $names = @($Request.PSObject.Properties.Name)
    if ($names.Count -ne 2 -or @($names | Where-Object { $_ -notin @('Layers', 'WslAddress') }).Count) { throw 'Invalid exposure request fields.' }
    $address = [string]$Request.WslAddress
    if ($address -and -not (Test-MiosWslNatAddress $address)) { throw "The WSL VM address '$address' is not on this host's WSL network." }
    if (@($Request.Layers).Count -gt 16) { throw 'Too many exposure layers.' }
    $layers = @()
    foreach ($l in @($Request.Layers)) {
        $fields = @($l.PSObject.Properties.Name)
        if ($fields.Count -ne 2 -or @($fields | Where-Object { $_ -notin @('Path', 'Text') }).Count) { throw 'Invalid exposure layer fields.' }
        $path = [string]$l.Path
        $text = [string]$l.Text
        if (-not $path -or $path.Length -gt 2048) { throw 'Invalid exposure layer path.' }
        if (-not (Test-MiosLanExposureLayerText $text)) { throw "Exposure layer '$path' carries a section other than [firewall.windows], [wsl2] or [ports]." }
        $layers += [pscustomobject]@{ Path = $path; Text = $text }
    }
    $script:_MiosTomlCache = @{ '_layers' = $layers }
    Set-MiosLanFirewallRules
    Set-MiosLanPortProxy -WslAddress $address
    if (-not $OperatorSid) { Log-Warn 'portproxy refresh: the originating account is unknown; the forwards are not kept current between builds'; return }
    try { Register-MiosLanPortProxyRefresh -OperatorSid $OperatorSid } catch { Log-Warn "portproxy refresh: $($_.Exception.Message)" }
    try { Register-MiosTetherMetric -OperatorSid $OperatorSid } catch { Log-Warn "tether metric: $($_.Exception.Message)" }
}

function ConvertTo-MiosLanExposureReply {
    # The worker's one reply line. Its log lines travel as a plain array: ConvertTo-Json cannot serialize a generic List.
    param([Parameter(Mandatory)][string]$Status, [string]$Detail = '', [AllowNull()]$Lines)
    $reply = @{ Status = $Status; Lines = @(if ($null -ne $Lines) { $Lines.ToArray() }) }
    if ($Detail) { $reply['Detail'] = $Detail }
    return ($reply | ConvertTo-Json -Depth 4 -Compress)
}

function Invoke-MiosLanExposureWorker {
    param([Parameter(Mandatory)][string]$PipeName, [Parameter(Mandatory)][int]$OriginProcessId)
    if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The Windows host exposure worker requires UAC elevation.'
    }
    Initialize-MiosPipePeerApi
    $pipe = New-Object IO.Pipes.NamedPipeClientStream('.', $PipeName, [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::None)
    try {
        $pipe.Connect(180000)
        [uint32]$peer = 0
        if (-not [MiosBootstrapPipePeer]::GetNamedPipeServerProcessId($pipe.SafePipeHandle.DangerousGetHandle(), [ref]$peer) -or $peer -ne $OriginProcessId) { throw 'The exposure worker pipe has the wrong originating process.' }
        $reader = New-Object IO.StreamReader($pipe, (New-Object Text.UTF8Encoding($false)), $false, 4096, $true)
        $writer = New-Object IO.StreamWriter($pipe, (New-Object Text.UTF8Encoding($false)), 4096, $true)
        $writer.AutoFlush = $true
        try {
            $line = Read-MiosPipeLine -Reader $reader
            if (-not $line) { throw 'Empty exposure request.' }
            $request = ConvertFrom-Json -InputObject $line -ErrorAction Stop
            $operatorSid = ''
            try {
                $owner = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $OriginProcessId" -ErrorAction Stop | Invoke-CimMethod -MethodName GetOwnerSid -ErrorAction Stop
                if ($owner.ReturnValue -eq 0) { $operatorSid = [string]$owner.Sid }
            } catch {}
            Invoke-MiosLanExposureRequest -Request $request -OperatorSid $operatorSid
            $writer.WriteLine((ConvertTo-MiosLanExposureReply -Status 'applied' -Lines $script:MiosWorkerLines))
        } catch {
            $writer.WriteLine((ConvertTo-MiosLanExposureReply -Status 'error' -Detail $_.Exception.Message -Lines $script:MiosWorkerLines))
            throw
        } finally { $writer.Dispose(); $reader.Dispose() }
    } finally { $pipe.Dispose() }
}

function Get-MiosLanExposureWorkerScript {
    # The elevated Phase-4 worker: only these fixed functions of this script, compiled from its source by the AST, the
    # shape of Get-MiOS.ps1's machine worker. This script's top level never runs elevated; the worker's log lines
    # return in its reply. The mios.toml reader comes from TomlSource (automation\lib\MiOS.Toml.psm1), its one home.
    param([Parameter(Mandatory)][string]$Source, [string]$TomlSource = $script:MiosTomlSource)
    $tokens = $null; $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseInput($Source, [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw 'Cannot prepare the exposure worker from an invalid build-mios.ps1 source.' }
    $names = @('Resolve-MiosTomlLayers', 'Get-MiosVendorTomlValue', 'Get-MiosSsotPort', 'ConvertTo-MiosNetworkPrefix',
        'Test-MiosPrefixWithin', 'Resolve-MiosWslNetworkingMode', 'Get-MiosLanExposurePlan', 'Get-MiosVendorPortSet',
        'Resolve-MiosBuilderDistribution', 'Resolve-MiosWslVmAddress', 'Set-MiosLanFirewallRules', 'Set-MiosLanPortProxy',
        'Update-MiosLanPortProxyTarget', 'Get-MiosLanPortProxyRefreshTask', 'Register-MiosLanPortProxyRefresh',
        'Update-MiosTetherMetric', 'Get-MiosTetherMetricTask', 'New-MiosEventTrigger', 'Test-MiosWifiKept', 'Set-MiosWifiKept', 'Register-MiosTetherMetric',
        'Test-MiosWslNatAddress', 'Test-MiosLanExposureLayerText', 'Initialize-MiosPipePeerApi', 'Read-MiosPipeLine',
        'Invoke-MiosLanExposureRequest', 'ConvertTo-MiosLanExposureReply', 'Invoke-MiosLanExposureWorker')
    $functions = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in $names }, $true))
    foreach ($name in $names) { if (@($functions | Where-Object { $_.Name -eq $name }).Count -ne 1) { throw "Missing or duplicate exposure worker function: $name" } }
    $tomlNames = @('Set-MiosTomlLayerProvider', 'Get-MiosTomlLayers', 'Get-MiosTomlValue', 'Get-MiosTomlValueFromLayers')
    $tomlAst = [Management.Automation.Language.Parser]::ParseInput([string]$TomlSource, [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw 'Cannot prepare the exposure worker from an invalid MiOS.Toml.psm1 source.' }
    $reader = @($tomlAst.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in $tomlNames }, $true))
    foreach ($name in $tomlNames) { if (@($reader | Where-Object { $_.Name -eq $name }).Count -ne 1) { throw "Missing or duplicate exposure worker function: $name" } }
    $functions = $reader + $functions
    $shims = @'
$script:MiosWorkerLines = New-Object System.Collections.Generic.List[object]
function Write-Log { param([string]$M, [string]$L = 'INFO') $script:MiosWorkerLines.Add([pscustomobject]@{ L = $L; M = $M }) }
function Log-Ok([string]$T) { Write-Log $T 'OK' }
function Log-Info([string]$T) { Write-Log $T 'STEP' }
function Log-Warn([string]$T) { Write-Log $T 'WARN' }
'@
    return "param([string]`$PipeName, [int]`$OriginProcessId)`r`n`$ErrorActionPreference = 'Stop'`r`n" + $shims + "`r`n" +
        (($functions | ForEach-Object { $_.Extent.Text }) -join "`r`n") +
        "`r`nSet-MiosTomlLayerProvider { Resolve-MiosTomlLayers }" +
        "`r`nInvoke-MiosLanExposureWorker -PipeName `$PipeName -OriginProcessId `$OriginProcessId`r`n"
}

function Invoke-MiosElevatedLanExposure {
    # The unelevated side of the Phase-4 hand-off, in the shape of Get-MiOS.ps1's machine preparation: fixed functions
    # compiled into a private, digest-checked worker that UAC starts, then one request and one reply over a pipe that
    # only this account and Administrators can open, each end checking the other's process ID.
    param([string]$WslAddress = '')
    $layers = @(Get-MiosLanExposureLayers)
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $pipeName = 'MiOS-LanExposure-' + [guid]::NewGuid().ToString('N')
    $security = New-Object IO.Pipes.PipeSecurity
    $security.SetAccessRuleProtection($true, $false)
    foreach ($s in @($sid, 'S-1-5-32-544')) {
        $rights = if ($s -eq $sid) { 'FullControl' } else { 'ReadWrite' }
        $security.AddAccessRule((New-Object IO.Pipes.PipeAccessRule((New-Object Security.Principal.SecurityIdentifier $s), $rights, 'Allow')))
    }
    $options = [IO.Pipes.PipeOptions]::Asynchronous
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        $pipe = New-Object IO.Pipes.NamedPipeServerStream($pipeName, [IO.Pipes.PipeDirection]::InOut, 1, [IO.Pipes.PipeTransmissionMode]::Byte, $options, 4096, 4096, $security)
    } else {
        $pipe = [IO.Pipes.NamedPipeServerStreamAcl]::Create($pipeName, [IO.Pipes.PipeDirection]::InOut, 1, [IO.Pipes.PipeTransmissionMode]::Byte,
            $options, 4096, 4096, $security, [IO.HandleInheritability]::None, [IO.Pipes.PipeAccessRights]0)
    }
    $workerPath = Join-Path $env:TEMP ('mios-lan-exposure-' + [guid]::NewGuid().ToString('N') + '.ps1')
    try {
        New-Item -ItemType File -Path $workerPath -ErrorAction Stop | Out-Null
        Set-MiosPrivateUserTomlAcl $workerPath
        $encoding = New-Object Text.UTF8Encoding($true)
        [byte[]]$bytes = $encoding.GetPreamble() + $encoding.GetBytes((Get-MiosLanExposureWorkerScript $script:MiosBuildSource))
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $digest = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '') } finally { $sha.Dispose() }
        [IO.File]::WriteAllBytes($workerPath, $bytes)
        Initialize-MiosPipePeerApi
        $connected = $pipe.BeginWaitForConnection($null, $null)
        # UAC receives a verifier and a digest, never an unverified -File invocation: read once, hash those exact bytes,
        # then run those same bytes.
        $quotedPath = $workerPath.Replace("'", "''")
        $launch = @"
`$ErrorActionPreference = 'Stop'
`$bytes = [IO.File]::ReadAllBytes('$quotedPath')
`$sha = [Security.Cryptography.SHA256]::Create()
try { `$actual = [BitConverter]::ToString(`$sha.ComputeHash(`$bytes)).Replace('-', '') } finally { `$sha.Dispose() }
if (`$actual -cne '$digest') { throw 'The exposure worker source changed before UAC launch.' }
`$source = [Text.Encoding]::UTF8.GetString(`$bytes).TrimStart([char]0xfeff)
& ([scriptblock]::Create(`$source)) -PipeName '$pipeName' -OriginProcessId $PID
"@
        $encodedLaunch = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($launch))
        $engine = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        Write-Host '  [*] Approve UAC to apply the MiOS-DEV Windows firewall rules and port forwards from mios.toml [firewall.windows].' -ForegroundColor Cyan
        Write-Log 'Windows host exposure: requesting UAC for the elevated exposure worker'
        try {
            $worker = Start-Process -FilePath $engine -Verb RunAs -PassThru -WorkingDirectory $env:SystemRoot -WindowStyle Hidden -ErrorAction Stop `
                -ArgumentList @('-NoProfile', '-EncodedCommand', $encodedLaunch)
        } catch {
            throw "LAN-EXPOSURE-ELEVATION-DECLINED: UAC did not start the exposure worker ($($_.Exception.Message)); the Windows host exposure is unchanged."
        }
        if (-not $connected.AsyncWaitHandle.WaitOne(180000)) { throw 'The elevated exposure worker did not connect.' }
        $pipe.EndWaitForConnection($connected)
        [uint32]$peer = 0
        if (-not [MiosBootstrapPipePeer]::GetNamedPipeClientProcessId($pipe.SafePipeHandle.DangerousGetHandle(), [ref]$peer) -or $peer -ne $worker.Id) { throw 'The exposure pipe has the wrong elevated worker.' }
        $writer = New-Object IO.StreamWriter($pipe, (New-Object Text.UTF8Encoding($false)), 4096, $true)
        $reader = New-Object IO.StreamReader($pipe, (New-Object Text.UTF8Encoding($false)), $false, 4096, $true)
        try {
            $writer.AutoFlush = $true
            $writer.WriteLine((@{ Layers = $layers; WslAddress = $WslAddress } | ConvertTo-Json -Depth 5 -Compress))
            $reply = Read-MiosPipeLine -Reader $reader -Limit 1048576
            if (-not $reply) { throw 'The elevated exposure worker exited without a result.' }
            $result = ConvertFrom-Json -InputObject $reply -ErrorAction Stop
            foreach ($l in @($result.Lines)) {
                switch ([string]$l.L) {
                    'OK'    { Log-Ok ([string]$l.M) }
                    'STEP'  { Log-Info ([string]$l.M) }
                    'WARN'  { Log-Warn ([string]$l.M) }
                    default { Write-Log ([string]$l.M) ([string]$l.L) }
                }
            }
            if ([string]$result.Status -ne 'applied') { throw ("Windows host exposure stopped: " + $result.Detail) }
            $worker.WaitForExit()
            if ($worker.ExitCode -ne 0) { throw 'The elevated exposure worker failed after applying.' }
            return $result
        } finally { $writer.Dispose(); $reader.Dispose() }
    } finally { $pipe.Dispose(); Remove-Item -LiteralPath $workerPath -Force -ErrorAction SilentlyContinue }
}

function Invoke-MiosLanExposure {
    # Phase 4's Windows-host exposure of MiOS-DEV (Defender rules; port forwards under NAT) from mios.toml
    # [firewall.windows]. Reading both needs no elevation and writing does, so drift is measured here and UAC is asked
    # only when the host differs: the writes run here when elevated, otherwise in a UAC-started worker. -Force skips the
    # drift check.
    param([switch]$Force)
    if (-not (Get-Command New-NetFirewallRule -ErrorAction SilentlyContinue)) {
        Log-Warn "Firewall: New-NetFirewallRule cmdlet not available; skipping LAN inbound rules"
        return
    }
    $address = ''
    if ((Resolve-MiosWslNetworkingMode) -ne 'mirrored') {
        $vm = Resolve-MiosWslVmAddress
        if ($vm.Address) { $address = [string]$vm.Address }
        else { Log-Warn "portproxy: could not resolve a clean WSL VM IP of '$($vm.Distro)' -- port forwarding is not measured or applied" }
    }
    $drift = @(Get-MiosLanExposureDrift -WslAddress $address)
    if (-not $drift.Count -and -not $Force) {
        Log-Ok 'Windows host exposure: the Defender rules, port forwards and portproxy refresh task already match mios.toml [firewall.windows]; no elevation needed'
        return
    }
    foreach ($d in $drift) { Write-Log "Windows host exposure drift: $d" }
    if ($script:IsAdmin) {
        try { Set-MiosLanFirewallRules } catch { Log-Warn "Set-MiosLanFirewallRules: $($_.Exception.Message)" }
        try { Set-MiosLanPortProxy -WslAddress $address } catch { Log-Warn "Set-MiosLanPortProxy: $($_.Exception.Message)" }
        try { Register-MiosLanPortProxyRefresh -OperatorSid (Get-MiosTokenSid) } catch { Log-Warn "portproxy refresh: $($_.Exception.Message)" }
        try { Register-MiosTetherMetric -OperatorSid (Get-MiosTokenSid) } catch { Log-Warn "tether metric: $($_.Exception.Message)" }
        return
    }
    $null = Invoke-MiosElevatedLanExposure -WslAddress $address
}

function Get-MiosWslKernelConfigValues {
    # The [wsl2] kernel= and kernelModules= of .wslconfig lines, unescaped ('' when absent).
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines)
    $values = [ordered]@{ kernel = ''; kernelModules = '' }
    $inWsl2 = $false
    foreach ($line in @($Lines)) {
        if ($line -match '^\s*\[\s*wsl2\s*\]\s*(?:[#;].*)?$') { $inWsl2 = $true; continue }
        if ($line -match '^\s*\[') { $inWsl2 = $false; continue }
        if ($inWsl2 -and $line -match '^\s*(kernel|kernelModules)\s*=\s*(.*?)\s*$') { $values[$Matches[1]] = ($Matches[2] -replace '\\\\', '\') }
    }
    return $values
}

function Get-MiosWslKernelConfigLines {
    # The .wslconfig lines with [wsl2] kernel= and kernelModules= set to Kernel / Modules ('' removes the key), written
    # with escaped backslashes as .wslconfig requires. Every other line and section is kept; a missing [wsl2] is added.
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines, [AllowEmptyString()][string]$Kernel = '',
        [AllowEmptyString()][string]$Modules = '')
    $want = New-Object System.Collections.Generic.List[string]
    if ($Kernel) { $want.Add('kernel=' + ($Kernel -replace '\\', '\\')) }
    if ($Modules) { $want.Add('kernelModules=' + ($Modules -replace '\\', '\\')) }
    $out = New-Object System.Collections.Generic.List[string]
    $inWsl2 = $false; $seen = $false
    foreach ($line in @($Lines)) {
        if ($line -match '^\s*\[\s*wsl2\s*\]\s*(?:[#;].*)?$') {
            $inWsl2 = $true; $seen = $true; $out.Add($line)
            foreach ($w in $want) { $out.Add($w) }
            continue
        }
        if ($line -match '^\s*\[') { $inWsl2 = $false }
        if ($inWsl2 -and $line -match '^\s*(kernel|kernelModules)\s*=') { continue }
        $out.Add($line)
    }
    if (-not $seen -and $want.Count) { $out.Add('[wsl2]'); foreach ($w in $want) { $out.Add($w) } }
    return , $out.ToArray()
}

function Set-MiosWslKernel {
    # mios.toml [wsl2.kernel].mode = "kernel" on the Windows host: the MiOS-built WSL kernel MiOS-DEV installed
    # (`sudo mios-gen wsl-kernel install --mode kernel` -> <store_dir>/kernel/<release>/) is copied to
    # %LOCALAPPDATA%\<windows_dir>\<release>\ and checked against its manifest's sha256; the .wslconfig kernel= and
    # kernelModules= it replaces are recorded once (<windows_dir>\wslconfig-kernel.json) and both point at the copy.
    # -Revert -- and any other mode while a record exists -- puts the recorded values back. It never runs
    # wsl --shutdown: the kernel changes at the next WSL start, which restarts every distro, so that is the
    # operator's step (setting mode = "kernel" is the operator's opt-in). Mode "modules" needs nothing here: MiOS-DEV
    # loads vkms into Microsoft's own kernel (mios-wsl-kms.service).
    param([string]$Distribution = '', [string]$Release = '', [switch]$Revert,
        [string]$WslConfig = (Join-Path $env:USERPROFILE '.wslconfig'), [string]$Base = $env:LOCALAPPDATA, [string]$StoreRoot = '')
    $rel = ([string](Get-MiosTomlValue -Section 'wsl2.kernel' -Key 'windows_dir' -Default '')).Trim()
    if (-not $rel -or @($rel -split '/' | Where-Object { $_ -cnotmatch '^[A-Za-z0-9._-]+$' -or $_ -in @('.', '..') }).Count) {
        throw "mios.toml [wsl2.kernel].windows_dir '$rel' is not a relative path of plain names"
    }
    if (-not $Base) { throw 'LOCALAPPDATA is unset: there is no place for the MiOS WSL kernel' }
    $sep = [IO.Path]::DirectorySeparatorChar
    $root = Join-Path $Base ($rel -replace '/', $sep)
    $record = Join-Path $root 'wslconfig-kernel.json'
    $lines = @(if (Test-Path -LiteralPath $WslConfig) { [IO.File]::ReadAllLines($WslConfig) })
    $current = Get-MiosWslKernelConfigValues -Lines $lines
    $ours = { param([string]$Path) $Path -and $Path.StartsWith($root + $sep, [StringComparison]::OrdinalIgnoreCase) }
    $write = {
        param([string]$Kernel, [string]$Modules)
        $new = Get-MiosWslKernelConfigLines -Lines $lines -Kernel $Kernel -Modules $Modules
        [IO.File]::WriteAllLines($WslConfig, $new, (New-Object Text.UTF8Encoding($false)))
    }
    $mode = ([string](Get-MiosTomlValue -Section 'wsl2.kernel' -Key 'mode' -Default 'modules')).Trim()
    if ($Revert -or $mode -ne 'kernel') {
        if (-not (Test-Path -LiteralPath $record)) {
            if ($Revert) { Log-Info "WSL kernel: nothing recorded in $record; .wslconfig unchanged" }
            return [pscustomobject]@{ Changed = $false; Kernel = $current.kernel; Modules = $current.kernelModules }
        }
        $prior = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json
        if ((& $ours $current.kernel) -or (& $ours $current.kernelModules)) { & $write ([string]$prior.kernel) ([string]$prior.kernelModules) }
        Remove-Item -LiteralPath $record -Force
        Log-Ok "WSL kernel: .wslconfig kernel= / kernelModules= restored to the recorded values; this takes effect at the next WSL start (wsl --shutdown restarts every distro: the operator's step)"
        return [pscustomobject]@{ Changed = $true; Kernel = [string]$prior.kernel; Modules = [string]$prior.kernelModules }
    }
    if (-not $StoreRoot) {
        if (-not $Distribution) { throw 'Set-MiosWslKernel needs -Distribution (the MiOS-DEV WSL distribution) or -StoreRoot' }
        $store = ([string](Get-MiosTomlValue -Section 'wsl2.kernel' -Key 'store_dir' -Default '')).Trim()
        if ($store -cnotmatch '^(/[A-Za-z0-9._-]+)+$' -or $store -match '/\.\.?(/|$)') { throw "mios.toml [wsl2.kernel].store_dir '$store' is not a plain absolute path" }
        # The builder is registered as the SSOT name or as its podman machine (podman-<name>).
        $StoreRoot = [string](@(@($Distribution, "podman-$Distribution") | ForEach-Object { "\\wsl.localhost\$_" + ($store -replace '/', '\') + '\kernel' } |
            Where-Object { Test-Path -LiteralPath $_ }) | Select-Object -First 1)
        if (-not $StoreRoot) { throw "MiOS-DEV ($Distribution) holds no installed MiOS WSL kernel under $store/kernel" }
    }
    if (-not $Release) {
        $Release = [string](@(Get-ChildItem -LiteralPath $StoreRoot -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^[0-9]+(\.[0-9]+)+-' -and (Test-Path -LiteralPath (Join-Path $_.FullName 'manifest.json')) } |
            Sort-Object { [version](($_.Name -split '-')[0]) }) | Select-Object -Last 1 | ForEach-Object { $_.Name })
    }
    if ($Release -cnotmatch '^[0-9]+(\.[0-9]+){2,}-[A-Za-z0-9._-]+$') {
        throw "no installed MiOS WSL kernel under ${StoreRoot}; run 'mios-gen wsl-kernel build --mode kernel' and 'sudo mios-gen wsl-kernel install --mode kernel' in MiOS-DEV"
    }
    $src = Join-Path $StoreRoot $Release
    $manifest = Get-Content -LiteralPath (Join-Path $src 'manifest.json') -Raw | ConvertFrom-Json
    if ([string]$manifest.object -ne 'mios.wsl_kernel.build' -or [string]$manifest.mode -ne 'kernel' -or [string]$manifest.release -ne $Release) {
        throw "$src\manifest.json is not the MiOS WSL kernel build of $Release"
    }
    $dst = Join-Path $root $Release
    $null = New-Item -ItemType Directory -Force -Path $dst
    foreach ($name in @('bzImage', 'modules.vhdx')) {
        $want = [string]$manifest.artifacts.$name
        if ($want -cnotmatch '^[0-9a-f]{64}$') { throw "$src\manifest.json names no sha256 for $name" }
        $to = Join-Path $dst $name
        Copy-Item -LiteralPath (Join-Path $src $name) -Destination $to -Force
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $to).Hash.ToLowerInvariant() -ne $want) {
            Remove-Item -LiteralPath $to -Force
            throw "$name copied from $src does not match its manifest sha256"
        }
    }
    $kernel = Join-Path $dst 'bzImage'; $modules = Join-Path $dst 'modules.vhdx'
    if (-not (Test-Path -LiteralPath $record) -and -not (& $ours $current.kernel)) {
        [IO.File]::WriteAllText($record, (([ordered]@{ kernel = $current.kernel; kernelModules = $current.kernelModules }) | ConvertTo-Json -Compress), (New-Object Text.UTF8Encoding($false)))
    }
    if ($current.kernel -ieq $kernel -and $current.kernelModules -ieq $modules) {
        Log-Ok "WSL kernel: .wslconfig already boots the MiOS WSL kernel $Release"
        return [pscustomobject]@{ Changed = $false; Kernel = $kernel; Modules = $modules }
    }
    & $write $kernel $modules
    Log-Ok "WSL kernel: .wslconfig kernel= / kernelModules= point at the MiOS WSL kernel $Release (prior values recorded in $record); it loads at the next WSL start -- wsl --shutdown restarts every distro: the operator's step"
    return [pscustomobject]@{ Changed = $true; Kernel = $kernel; Modules = $modules }
}

function ConvertTo-MiosCanonicalPrefix {
    # One rule address in the form this script writes (network/length), whatever form Windows reads it back in:
    # a bare address (a host prefix), address/length, or IPv4 address/dotted-mask. Anything else is returned as written.
    param([AllowEmptyString()][string]$Text)
    $t = $Text.Trim()
    $ipText = $t; $len = $null
    if ($t -match '^([^/]+)/(.+)$') {
        $ipText = $Matches[1]; $tail = $Matches[2]
        if ($tail -match '^[0-9]{1,3}$') { $len = [int]$tail }
        else {
            $mask = $null
            if (-not [Net.IPAddress]::TryParse($tail, [ref]$mask) -or $mask.AddressFamily -ne [Net.Sockets.AddressFamily]::InterNetwork) { return $t }
            $bits = ''
            foreach ($byte in $mask.GetAddressBytes()) { $bits += [Convert]::ToString($byte, 2).PadLeft(8, '0') }
            if ($bits -notmatch '^1*0*$') { return $t }
            $len = $bits.IndexOf('0'); if ($len -lt 0) { $len = 32 }
        }
    }
    $ip = $null
    if (-not [Net.IPAddress]::TryParse($ipText, [ref]$ip)) { return $t }
    $bitsMax = if ($ip.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetwork) { 32 } else { 128 }
    if ($null -eq $len) { $len = $bitsMax }
    if ($len -lt 1 -or $len -gt $bitsMax) { return $t }
    return ConvertTo-MiosNetworkPrefix -Address $ip -PrefixLength $len
}

function Assert-MiosNoReparsePath {
    param([Parameter(Mandatory)][string]$Path)
    $p = [IO.Path]::GetFullPath($Path)
    while ($p) {
        $item = $null
        try { $item = Get-Item -LiteralPath $p -Force -ErrorAction Stop }
        catch { if ($_.CategoryInfo.Category -ne [Management.Automation.ErrorCategory]::ObjectNotFound) { throw } }
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'A TOML path passes through a reparse point; refusing to write.' }
        $next = Split-Path -Parent $p
        if ($next -eq $p) { break }
        $p = $next
    }
}

function Set-MiosPrivateUserTomlAcl {
    param([Parameter(Mandatory)][string]$Path)
    Assert-MiosNoReparsePath $Path
    $owner = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = New-Object System.Security.AccessControl.FileSecurity
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @($owner, (New-Object Security.Principal.SecurityIdentifier 'S-1-5-18'), (New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-544'))) {
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'Allow')))
    }
    $acl.SetOwner($owner)
    # A fresh FileSecurity modifies owner/access only; do not ask Set-Acl to persist an audit section.
    $info = New-Object IO.FileInfo $Path
    try {
        if ($PSVersionTable.PSEdition -eq 'Desktop') { $info.SetAccessControl($acl) }
        else { [IO.FileSystemAclExtensions]::SetAccessControl($info, $acl) }
    } catch { throw }
}

function Initialize-MiosPipePeerApi {
    if (-not ('MiosBootstrapPipePeer' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MiosBootstrapPipePeer {
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool GetNamedPipeServerProcessId(IntPtr handle, out uint pid);
    [DllImport("kernel32.dll", SetLastError=true)] public static extern bool GetNamedPipeClientProcessId(IntPtr handle, out uint pid);
}
'@ -ErrorAction Stop
    }
}

function Read-MiosPipeLine {
    param([Parameter(Mandatory)][IO.TextReader]$Reader, [int]$Limit = 8388608)
    $line = New-Object Text.StringBuilder
    while ($true) {
        $next = $Reader.Read()
        if ($next -lt 0) { throw 'The machine preparation pipe closed before a complete message.' }
        if ($next -eq 10) { return $line.ToString().TrimEnd("`r") }
        if ($line.Length -ge $Limit) { throw 'Machine preparation message exceeds its size limit.' }
        [void]$line.Append([char]$next)
    }
}

function Restore-PodmanPrefix {
    if ($env:MIOS_SKIP_PODMAN_RESTORE -in @('1','true','TRUE','yes')) {
        return
    }
    $wslList = @()
    try { $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ } } catch {}
    $renamed  = $wslList -contains $DevDistro
    $prefixed = $wslList -contains "podman-$DevDistro"
    if ($prefixed) { return }                # already correct
    if (-not $renamed) { return }            # nothing to restore from

    Set-Step "Restoring podman- prefix on $DevDistro (recovery)..."
    & wsl.exe --shutdown 2>$null | Out-Null
    $tmpTar = Join-Path $env:TEMP "mios-podman-restore-$([guid]::NewGuid().ToString('N').Substring(0,8)).tar.gz"
    try {
        Log-Ok "Exporting $DevDistro -> $tmpTar"
        & wsl.exe --export $DevDistro $tmpTar 2>&1 | ForEach-Object { Write-Log "wsl-export: $_" }
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tmpTar)) {
            Log-Warn "wsl --export $DevDistro failed; cannot restore podman prefix"
            return
        }
        & wsl.exe --unregister $DevDistro 2>&1 | ForEach-Object { Write-Log "wsl-unregister: $_" }
        if (-not (Test-Path $script:MiosDistroDir)) { New-Item -ItemType Directory -Path $script:MiosDistroDir -Force | Out-Null }
        $newPath = Join-Path $script:MiosDistroDir "podman-$DevDistro"
        Log-Ok "Re-importing as podman-$DevDistro at $newPath"
        & wsl.exe --import "podman-$DevDistro" $newPath $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import: $_" }
        if ($LASTEXITCODE -eq 0) {
            Log-Ok "Recovery complete: $DevDistro restored as podman-$DevDistro"
            Log-Warn "podman machine commands work again. User-facing labels still show '$DevDistro'."
        } else {
            Log-Warn "wsl --import podman-$DevDistro failed; restoring original $DevDistro"
            & wsl.exe --import $DevDistro (Join-Path $script:MiosDistroDir $DevDistro) $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import-fallback: $_" }
        }
    } finally {
        if (Test-Path $tmpTar) { Remove-Item $tmpTar -Force -ErrorAction SilentlyContinue }
    }
}

function Rename-PodmanDevDistro {
    $_renameDefault   = [string](Get-MiosTomlValue -Section 'bootstrap.dev_vm' -Key 'rename_distro' -Default 'false')
    $_renameRequested = if ($env:MIOS_RENAME_DISTRO -in @('1','true','TRUE','yes','True')) { $true }
                       elseif ($env:MIOS_RENAME_DISTRO -in @('0','false','FALSE','no','False')) { $false }
                       else { ($_renameDefault -ieq 'true') }
    if (-not $_renameRequested) {
        Log-Ok "WSL distro rename skipped (mios.toml [bootstrap.dev_vm].rename_distro=$_renameDefault) -- preserves Podman Desktop visibility for podman-$DevDistro. Edit in mios.html or set `$env:MIOS_RENAME_DISTRO=1 to opt in."
        return
    }
    Set-Step "Renaming podman-$DevDistro -> $DevDistro (drops podman- prefix)..."

    $oldName = "podman-$DevDistro"
    $newName = $DevDistro

    # Snapshot current registrations.
    $wslList = @()
    try { $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ } } catch {}

    if ($wslList -contains $newName -and -not ($wslList -contains $oldName)) {
        Log-Ok "$newName already registered and $oldName absent -- nothing to rename"
        return
    }
    if (-not ($wslList -contains $oldName)) {
        Log-Warn "$oldName not registered -- nothing to rename (skipping)"
        return
    }
    if ($wslList -contains $newName) {
        Log-Warn "$newName already exists alongside $oldName -- skipping rename to avoid clobbering an existing distro. Run 'wsl --unregister $newName' manually if you want to redo this."
        return
    }

    # Stop the machine so the WSL VM has no active mounts when we
    # export. Errors here are non-fatal -- if podman wasn't running we
    # just proceed straight to wsl --shutdown.
    try { & podman machine stop $DevDistro 2>$null | Out-Null } catch {}
    & wsl.exe --shutdown 2>$null | Out-Null

    # Pick the new home path -- prefer the dedicated MiOS data disk if
    # present (already redirected by Update-MiosInstallPaths during
    # Install-WindowsBranding), else fall back to the standard distros
    # dir under %ProgramData%/%LOCALAPPDATA%.
    $newDistroDir = Join-Path $MiosDistroDir $newName
    if (-not (Test-Path $MiosDistroDir)) { New-Item -ItemType Directory -Path $MiosDistroDir -Force | Out-Null }

    # Export to a temp tarball, unregister the old, import with the
    # new name. wsl --export uses gzip-compressed tar by default since
    # Win11; we keep .tar.gz suffix explicit so the format is obvious.
    $tmpTar = Join-Path $env:TEMP "mios-distro-rename-$([guid]::NewGuid().ToString('N').Substring(0,8)).tar.gz"
    try {
        Log-Ok "Exporting $oldName -> $tmpTar"
        & wsl.exe --export $oldName $tmpTar 2>&1 | ForEach-Object { Write-Log "wsl-export: $_" }
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tmpTar)) {
            throw "wsl --export $oldName failed (exit $LASTEXITCODE)"
        }
        Log-Ok "Unregistering $oldName"
        & wsl.exe --unregister $oldName 2>&1 | ForEach-Object { Write-Log "wsl-unregister: $_" }
        if ($LASTEXITCODE -ne 0) {
            throw "wsl --unregister $oldName failed (exit $LASTEXITCODE)"
        }
        Log-Ok "Importing as $newName at $newDistroDir"
        & wsl.exe --import $newName $newDistroDir $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import: $_" }
        if ($LASTEXITCODE -ne 0) {
            # Recovery: re-import as the old name so the operator isn't
            # left with NO dev distro at all.
            Log-Warn "wsl --import $newName failed -- restoring $oldName from tarball"
            & wsl.exe --import $oldName (Join-Path $MiosDistroDir $oldName) $tmpTar --version 2 2>&1 | ForEach-Object { Write-Log "wsl-import-recovery: $_" }
            throw "wsl --import $newName failed (exit $LASTEXITCODE) -- $oldName restored"
        }

        # Boot the new distro once so subsequent podman commands hit a
        # running VM. `wsl -d <name> -- echo` is the lightest possible
        # warm-start that doesn't depend on the distro's default user
        # being configured.
        & wsl.exe -d $newName -- /bin/sh -c 'echo ready' 2>&1 | ForEach-Object { Write-Log "wsl-warm: $_" }

        Log-Ok "Renamed: $oldName -> $newName ($newDistroDir)"
        Log-Warn "Note: 'podman machine start/ssh $newName' will fail (podman hardcodes the 'podman-' prefix). Use 'wsl -d $newName' or the 'mios-dev' shortcut instead. The Windows-side podman client (podman build/cp/commit) still works via the existing SSH connection."
    } catch {
        Log-Warn "Distro rename aborted: $_"
    } finally {
        if (Test-Path $tmpTar) {
            try { Remove-Item $tmpTar -Force -ErrorAction SilentlyContinue } catch {}
        }
    }
}

function New-Shortcut([string]$Path,[string]$Target,[string]$ArgList="",[string]$Desc="",[string]$Dir="") {
    $ws = New-Object -ComObject WScript.Shell; $sc = $ws.CreateShortcut($Path)
    $sc.TargetPath = $Target
    if ($ArgList) { $sc.Arguments = $ArgList }
    if ($Desc)    { $sc.Description = $Desc }
    if ($Dir)     { $sc.WorkingDirectory = $Dir }
    $sc.Save()
}

function Install-MiosWindowsTools {
    $_hostSrc = $null
    # This helper is bootstrap-owned. A legacy overlay in the system checkout
    # must not shadow the updated bootstrap source; retain a legacy-only fallback.
    foreach ($_c in @(
        (Join-Path $MiosBootstrapShadow 'src\install-host-tools.ps1'),
        (Join-Path $MiosRepoDir 'src\install-host-tools.ps1')
    )) {
        if (Test-Path -LiteralPath $_c) { $_hostSrc = $_c; break }
    }
    if (-not $_hostSrc) {
        Log-Fail "src/install-host-tools.ps1 not found in repo. Re-run irm | iex to refresh."
        return
    }
    Write-Log ("Host tools source: {0}" -f $_hostSrc)
    # Dot-source REDEFINES Install-MiosWindowsTools with the on-disk body
    # then re-invokes it. The redefinition is idempotent.
    . $_hostSrc
    Install-MiosWindowsTools
}

# The Windows host is the machine's tailnet node; its MiOS-DEV guest has none. As mios-tailscale-sync does on Linux
# ([tailscale]): the node is named after the mainboard, and every machine offers itself as an exit node.
function Set-MiosTailnetNode {
    param([string]$Board, [string]$Tailscale = (Join-Path $env:ProgramFiles 'Tailscale\tailscale.exe'))
    if (-not (Test-Path -LiteralPath $Tailscale -PathType Leaf)) {
        Log-Warn 'Tailscale is not installed: this machine is not on the tailnet'
        return
    }
    if (-not $Board) { $Board = [string](Get-CimInstance Win32_BaseBoard).Product }
    $settings = @('set', '--advertise-exit-node')
    if ($Board.ToUpperInvariant() -cmatch '\b[A-Z]{1,3}\d{2,4}[A-Z]?\b') { $settings += "--hostname=mios-$($Matches[0].ToLowerInvariant())" }
    & $Tailscale @settings 2>&1 | ForEach-Object { Write-Log "tailscale: $_" }
    if ($LASTEXITCODE -eq 0) { Log-Ok 'Tailnet node set: sign in to Tailscale if this machine is new' }
    else { Log-Warn "tailscale set failed (exit $LASTEXITCODE)" }
}

function Install-MiOSTmuxProfile {
    param([switch]$Required)
    # Bootstrap may run before the native catalog is installed. Final installation
    # and runtime must use the native renderer; a deferred phase is never success.
    $nativeRoots = @((Get-MiosInstalledLayout).NativeBin)
    foreach ($nativeRoot in $nativeRoots) {
        if (-not $nativeRoot) { continue }
        $launcher = Join-Path $nativeRoot 'mios-launch.exe'
        if ((Test-Path -LiteralPath $launcher -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $nativeRoot 'native-binding.json') -PathType Leaf)) {
            # GUI launchers are asynchronous under irm|iex; do not reuse a stale native exit code.
            # Wait for this projection and consume this process's own status.
            $projectionProcess = Start-Process -FilePath $launcher -ArgumentList '--stage-host-terminal' -NoNewWindow -Wait -PassThru
            if ($projectionProcess.ExitCode -ne 0) { throw "Native layered SSOT tmux projection failed (exit $($projectionProcess.ExitCode))" }
            return (Join-Path $env:LOCALAPPDATA 'MiOS\terminal\mios-host.tmux.conf')
        }
    }
    if ($Required) { throw 'Native tmux renderer or runtime binding is missing; installation is incomplete.' }
    Write-Host '  [tmux] Projection deferred until the native catalog and runtime binding are installed.' -ForegroundColor DarkGray
    return $null
}

function Get-MiosUserTomlHelperSource {
    param([Parameter(Mandatory = $true)][string]$Path,
          [string[]]$Names = @('Assert-MiosNoReparsePath', 'Set-MiosPrivateUserTomlAcl', 'Import-MiosUserToml',
                              'ConvertTo-MiosNativeArgument', 'Sync-MiosUserTomlToBuilder'))
    # The Windows entrypoint owns private publication and lossless checkout refresh.
    # Embed its definitions without executing installation or maintaining a second policy.
    $tokens = $null; $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count) { throw 'The canonical MiOS user configuration helpers do not parse.' }
    $definitions = @($ast.FindAll({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
    }, $true))
    $source = foreach ($name in $Names) {
        $definition = @($definitions | Where-Object { $_.Name -eq $name })
        if ($definition.Count -ne 1) { throw "The canonical MiOS user configuration helper is missing or ambiguous: $name" }
        $definition[0].Extent.Text
    }
    return $source -join "`r`n`r`n"
}

function Install-WindowsBranding {
    if ($env:MIOS_SKIP_WINDOWS_BRANDING -in @('1','true','TRUE','yes')) {
        Log-Warn "MIOS_SKIP_WINDOWS_BRANDING set -- Windows branding install skipped"
        return
    }

    $resolvedRoot = Resolve-MiosInstallRoot
    if ($resolvedRoot -ne $script:MiosInstallDir) {
        $legacyRoot = $script:MiosInstallDir
        Log-Ok "MiOS data disk detected -- redirecting install root: $legacyRoot -> $resolvedRoot"
        Update-MiosInstallPaths -NewRoot $resolvedRoot
        Invoke-MigrateLegacyInstallRoot -LegacyRoot $legacyRoot
    }
    Set-Step "Installing oh-my-posh + Geist + Nerd fonts under $($script:MiosInstallDir)..."

    $_fontVercelRepo = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'vercel_repo'   -Default 'https://github.com/vercel/geist-font.git')
    $_fontNerdMono   = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'url'           -Default 'https://github.com/ryanoasis/nerd-fonts/releases/latest/download/GeistMono.zip')
    $_fontSymbols    = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'symbols_url'   -Default 'https://github.com/ryanoasis/nerd-fonts/releases/latest/download/NerdFontsSymbolsOnly.zip')
    $_fontScope      = [string](Get-MiosTomlValue -Section 'theme.font' -Key 'install_scope' -Default 'auto')

    $_isAdmin = (New-Object Security.Principal.WindowsPrincipal(
        [Security.Principal.WindowsIdentity]::GetCurrent()
    )).IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)

    if ($_fontScope -ieq 'system' -or ($_fontScope -ieq 'auto' -and $_isAdmin)) {
        $fontDir   = "$env:WINDIR\Fonts"
        $regKey    = 'HKLM:\Software\Microsoft\Windows NT\CurrentVersion\Fonts'
        $scopeTag  = 'system-wide'
        if (-not $_isAdmin) {
            Log-Warn "[theme.font].install_scope=system but not running elevated -- falling back to per-user"
            $fontDir  = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts'
            $regKey   = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Fonts'
            $scopeTag = 'per-user (fallback)'
        }
    } else {
        $fontDir  = Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts'
        $regKey   = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Fonts'
        $scopeTag = 'per-user'
    }
    if (-not (Test-Path $fontDir)) { New-Item -ItemType Directory -Path $fontDir -Force | Out-Null }
    if (-not (Test-Path $regKey))  { New-Item -Path $regKey -Force | Out-Null }

    function Install-FontFile([string]$Source) {
        try {
            $name = [System.IO.Path]::GetFileName($Source)
            $dest = Join-Path $fontDir $name
            if (Test-Path $dest) { return $false }
            Copy-Item -Path $Source -Destination $dest -Force
            $ext  = [System.IO.Path]::GetExtension($name).ToLower()
            $face = [System.IO.Path]::GetFileNameWithoutExtension($name)
            $regName = if ($ext -eq '.otf') { "$face (OpenType)" } else { "$face (TrueType)" }
            New-ItemProperty -Path $regKey -Name $regName -Value $dest -PropertyType String -Force | Out-Null
            return $true
        } catch { Write-Log "font-install: $name : $($_.Exception.Message)" "WARN"; return $false }
    }

    # Geist (Vercel) -- shallow clone the upstream repo, copy *.otf + *.ttf
    $geistTmp = Join-Path $env:TEMP "mios-geist-$([guid]::NewGuid().ToString('N').Substring(0,8))"
    try {
        $null = Invoke-NativeQuiet { git clone --depth=1 --quiet $_fontVercelRepo $geistTmp }
        if (Test-Path $geistTmp) {
            $count = 0
            Get-ChildItem -Path $geistTmp -Recurse -Include '*.otf','*.ttf' | ForEach-Object {
                if (Install-FontFile -Source $_.FullName) { $count++ }
            }
            Log-Ok "Geist (Vercel) installed ($scopeTag, $count new)"
        } else { Log-Warn "Geist clone failed -- skipping Vercel font install" }
    } finally {
        if (Test-Path $geistTmp) { Remove-Item $geistTmp -Recurse -Force -ErrorAction SilentlyContinue }
    }

    # GeistMono Nerd Font -- the canonical MiOS terminal/UI face
    $geistMonoTmp = Join-Path $env:TEMP "mios-geistmono-$([guid]::NewGuid().ToString('N').Substring(0,8))"
    New-Item -ItemType Directory -Path $geistMonoTmp -Force | Out-Null
    try {
        $geistMonoZip = Join-Path $geistMonoTmp 'GeistMono.zip'
        Invoke-WebRequest -Uri $_fontNerdMono -OutFile $geistMonoZip -UseBasicParsing -ErrorAction Stop
        Expand-Archive -Path $geistMonoZip -DestinationPath $geistMonoTmp -Force
        $count = 0
        Get-ChildItem -Path $geistMonoTmp -Recurse -Include '*.otf','*.ttf' | ForEach-Object {
            if (Install-FontFile -Source $_.FullName) { $count++ }
        }
        Log-Ok "GeistMono Nerd Font installed ($scopeTag, $count new)"
    } catch { Log-Warn "GeistMono Nerd Font fetch failed: $($_.Exception.Message)" }
    finally { if (Test-Path $geistMonoTmp) { Remove-Item $geistMonoTmp -Recurse -Force -ErrorAction SilentlyContinue } }

    # Symbols-Only Nerd Font (Powerline + Devicon glyphs the omp theme uses)
    $nerdTmp = Join-Path $env:TEMP "mios-nerd-$([guid]::NewGuid().ToString('N').Substring(0,8))"
    New-Item -ItemType Directory -Path $nerdTmp -Force | Out-Null
    try {
        $nerdZip = Join-Path $nerdTmp 'NerdFontsSymbolsOnly.zip'
        Invoke-WebRequest -Uri $_fontSymbols -OutFile $nerdZip -UseBasicParsing -ErrorAction Stop
        Expand-Archive -Path $nerdZip -DestinationPath $nerdTmp -Force
        $count = 0
        Get-ChildItem -Path $nerdTmp -Recurse -Include '*.otf','*.ttf' | ForEach-Object {
            if (Install-FontFile -Source $_.FullName) { $count++ }
        }
        Log-Ok "Symbols-Only Nerd Font installed ($scopeTag, $count new)"
    } catch { Log-Warn "Nerd Font fetch failed: $($_.Exception.Message)" }
    finally { if (Test-Path $nerdTmp) { Remove-Item $nerdTmp -Recurse -Force -ErrorAction SilentlyContinue } }

    # System-scope installs need a GDI WM_FONTCHANGE broadcast so apps see
    # the new fonts without logoff. Per-user installs are picked up
    # automatically by the user's session.
    if ($regKey -like 'HKLM:*') {
        try {
            Add-Type -Namespace MiosFontX -Name Native -MemberDefinition '[System.Runtime.InteropServices.DllImport("user32.dll", CharSet=System.Runtime.InteropServices.CharSet.Auto)] public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint Msg, System.IntPtr wParam, System.IntPtr lParam, uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);' -ErrorAction SilentlyContinue
            $_fcRes = [System.UIntPtr]::Zero
            [void][MiosFontX.Native]::SendMessageTimeout([IntPtr]0xFFFF, 0x001D, [IntPtr]::Zero, [IntPtr]::Zero, [uint32]0x0002, [uint32]1000, [ref]$_fcRes)
        } catch {}
    }

    # -- 2. oh-my-posh.exe (installed into $MiosBinDir) ---------------
    # Single canonical install location: $MiosInstallDir\bin (= C:\MiOS\bin
    # for admin installs, %LOCALAPPDATA%\MiOS\bin otherwise) so all MiOS
    # tooling lives under one root and a single PATH entry covers them.
    New-Item -ItemType Directory -Path $MiosBinDir -Force | Out-Null
    $ompExe  = Join-Path $MiosBinDir 'oh-my-posh.exe'
    if (-not (Test-Path $ompExe)) {
        try {
            $arch = if ([Environment]::Is64BitOperatingSystem) {
                if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'amd64' }
            } else { '386' }
            $url = "https://github.com/JanDeDobbeleer/oh-my-posh/releases/latest/download/posh-windows-$arch.exe"
            Invoke-WebRequest -Uri $url -OutFile $ompExe -UseBasicParsing -ErrorAction Stop
            Log-Ok "oh-my-posh.exe installed at $ompExe"
        } catch { Log-Warn "oh-my-posh download failed: $($_.Exception.Message)"; return }
    }

    # Add $MiosBinDir to PATH (machine-wide for admin installs, user
    # otherwise) so `oh-my-posh`, `mios-dash`, `mios-dev`, etc. all
    # resolve from any new shell.
    $pathScope = if ($script:IsAdmin) { 'Machine' } else { 'User' }
    $envPath = [Environment]::GetEnvironmentVariable('Path', $pathScope)
    if (-not ($envPath -split ';' | Where-Object { $_ -ieq $MiosBinDir })) {
        [Environment]::SetEnvironmentVariable('Path', "$envPath;$MiosBinDir", $pathScope)
        Log-Ok "Added $MiosBinDir to $pathScope PATH"
    }

    # -- 3. PowerShell profile + theme --------------------------------
    # mios.git overlay puts the theme at $MiosRepoDir\usr\share\mios\...
    # (per "M:\ IS git" directive). The mios-bootstrap shadow
    # is checked as a defensive fallback.
    $miosThemeSrc = Join-Path $MiosRepoDir 'usr\share\mios\oh-my-posh\mios.omp.json'
    if (-not (Test-Path $miosThemeSrc)) {
        $miosThemeSrc = Join-Path $MiosBootstrapShadow 'usr\share\mios\oh-my-posh\mios.omp.json'
    }
    if (Test-Path $miosThemeSrc) {
        New-Item -ItemType Directory -Path $MiosThemesDir -Force | Out-Null
        $themeDst = Join-Path $MiosThemesDir 'mios.omp.json'
        Copy-Item -Path $miosThemeSrc -Destination $themeDst -Force
        try {
            $_pwRight = Get-MiosTomlValue -Section 'theme.prompt' -Key 'powerline_right'  -Default ''
            $_pwLeft  = Get-MiosTomlValue -Section 'theme.prompt' -Key 'powerline_left'   -Default ''
            $_ldDia   = Get-MiosTomlValue -Section 'theme.prompt' -Key 'leading_diamond'  -Default ''
            $_trDia   = Get-MiosTomlValue -Section 'theme.prompt' -Key 'trailing_diamond' -Default ''
            $_omp = Get-Content -LiteralPath $themeDst -Raw -Encoding UTF8
            # Map each TOML glyph to its JSON-escaped \uXXXX equivalent
            # so the on-disk file remains ASCII-safe (the source omp.json
            # explicitly notes "Nerd Font private-use-area glyphs are
            # encoded as \uXXXX so the file roundtrips through any editor
            # without losing the U+E000..F8FF code points").
            function _Esc([string]$s) {
                if (-not $s) { return $null }
                $cp = [int][char]$s[0]
                return ('\u{0:x4}' -f $cp)
            }
            $_eR = _Esc $_pwRight; $_eL = _Esc $_pwLeft; $_eLD = _Esc $_ldDia; $_eTD = _Esc $_trDia
            # Replace every powerline_symbol occurrence by VALUE -- the
            # current vendor default is [U+E0B4] (right) or [U+E0B6] (left);
            # we don't know which segments use which without parsing,
            # so we substitute by current literal in two passes.
            if ($_eR -and $_eR -ne "$([char]0xE0B4)") { $_omp = $_omp -replace '\\ue0b4', $_eR }
            if ($_eL -and $_eL -ne "$([char]0xE0B6)") { $_omp = $_omp -replace '\\ue0b6', $_eL }
            # leading_diamond / trailing_diamond appear only on diamond-
            # style segments (the leading text + trailing time caps).
            # Patch by JSON key: "leading_diamond": "[U+E0B6]" -> the new
            # value. Same for trailing_diamond.
            if ($_eLD -and $_eLD -ne "$([char]0xE0B6)") {
                $_omp = $_omp -replace '("leading_diamond"\s*:\s*")\\u[0-9a-fA-F]{4}', ('${1}' + $_eLD)
            }
            if ($_eTD -and $_eTD -ne "$([char]0xE0B4)") {
                $_omp = $_omp -replace '("trailing_diamond"\s*:\s*")\\u[0-9a-fA-F]{4}', ('${1}' + $_eTD)
            }
            $_palette = @(
                @{ Token='accent';  VendorHex='#1A407F' }
                @{ Token='fg';      VendorHex='#E7DFD3' }
                @{ Token='bg';      VendorHex='#282262' }
                @{ Token='cursor';  VendorHex='#F35C15' }
                @{ Token='success'; VendorHex='#3E7765' }
                @{ Token='error';   VendorHex='#DC271B' }
                @{ Token='muted';   VendorHex='#948E8E' }
                @{ Token='subtle';  VendorHex='#B7C9D7' }
                @{ Token='earth';   VendorHex='#734F39' }
            )
            foreach ($_pe in $_palette) {
                $_resolved = Get-MiosTomlValue -Section 'colors' -Key $_pe.Token -Default $_pe.VendorHex
                if ($_resolved -and $_resolved -ne $_pe.VendorHex -and $_resolved -match '^#[0-9A-Fa-f]{3,8}$') {
                    $_omp = [regex]::Replace($_omp, [regex]::Escape($_pe.VendorHex), $_resolved, 'IgnoreCase')
                }
            }
            Set-Content -LiteralPath $themeDst -Value $_omp -Encoding UTF8 -NoNewline
            Log-Ok "omp.json glyphs + palette synced from mios.toml [theme.prompt] + [colors]"
        } catch {
            Log-Warn "omp.json [theme.prompt] substitution failed: $($_.Exception.Message) -- shipped defaults retained"
        }
        Log-Ok "MiOS oh-my-posh theme staged at $themeDst"

        $profilePath = $PROFILE.CurrentUserAllHosts
        if (-not $profilePath) { $profilePath = $PROFILE }
        $profileDir  = Split-Path $profilePath -Parent
        if (-not (Test-Path $profileDir)) { New-Item -ItemType Directory -Path $profileDir -Force | Out-Null }
        $existing = if (Test-Path $profilePath) { Get-Content $profilePath -Raw } else { '' }
        $marker   = '# >>> MiOS oh-my-posh init >>>'
        $endMark  = '# <<< MiOS oh-my-posh init <<<'
        # The same body Get-MiOS.ps1's redirector loads: the installed layout's profile.
        $miosProfilePath = (Get-MiosInstalledLayout).ProfileBody.Replace("'", "''")
        $block = @"
$marker
# Auto-generated redirector. The MiOS profile body (PSReadLine reload +
# oh-my-posh init + fastfetch MOTD + dashboard) lives in the installed
# layout; this block is replaced on every re-run between the markers.
`$_miosProfile = '$miosProfilePath'
if (Test-Path `$_miosProfile) { . `$_miosProfile }
$endMark
"@
        # Marker-delimited block replace (idempotent across re-runs).
        # The replacement string is fed to .NET Regex.Replace which
        # treats $0/$1/$& specially -- escape any literal $ inside the
        # block content so a `$miosTheme` template substring doesn't
        # accidentally turn into a backreference.
        if ($existing -match [regex]::Escape($marker)) {
            $pattern  = "(?s)$([regex]::Escape($marker)).*?$([regex]::Escape($endMark))"
            $safeRepl = $block -replace '\$', '$$$$'
            $existing = [regex]::Replace($existing, $pattern, $safeRepl)
        } else {
            $existing = ($existing.TrimEnd() + "`n`n" + $block + "`n").TrimStart()
        }
        Set-Content -Path $profilePath -Value $existing -Encoding UTF8 -NoNewline
        Log-Ok "PowerShell profile updated: $profilePath"
    } else {
        Log-Warn "MiOS oh-my-posh theme not found in cloned repos -- profile not updated"
    }

    Log-Ok "Windows-side branding installed (open a NEW pwsh window to see the MiOS prompt)"
}

function New-MiosIcon {
    param(
        [Parameter(Mandatory)] [string] $Path,
        [ValidateSet('plain','dev','pull','dash','build','update','config','help')] [string] $Badge = 'plain'
    )
    Add-Type -AssemblyName System.Drawing -ErrorAction Stop
    $sizes = @(16, 32, 48, 64, 256)
    $bitmaps = @()
    foreach ($s in $sizes) {
        $bmp = New-Object System.Drawing.Bitmap $s, $s
        $g   = [System.Drawing.Graphics]::FromImage($bmp)
        $g.SmoothingMode      = 'AntiAlias'
        $g.TextRenderingHint  = 'AntiAlias'
        $g.InterpolationMode  = 'HighQualityBicubic'
        $g.PixelOffsetMode    = 'HighQuality'

        $bg     = [System.Drawing.Color]::FromArgb(40, 34, 98)
        $fg     = [System.Drawing.Color]::FromArgb(231, 223, 211)
        $accent = [System.Drawing.Color]::FromArgb(243, 92, 21)
        $shade  = [System.Drawing.Color]::FromArgb(20, 17, 49)
        $green  = [System.Drawing.Color]::FromArgb(62, 119, 101)
        $g.Clear($bg)

        # -- Iso cube vertices ----------------------------------------
        # Six visible vertices of an isometric cube silhouette, plus
        # the front (vMid) corner. The cube is centered at (cx, cy)
        # with extent $r. All face polygons share these vertices so
        # edges line up exactly.
        $cx = $s / 2.0
        $cy = $s / 2.0
        $r  = $s * 0.36
        $cos30 = 0.866
        $hH = $r * 0.55          # half-height (vertical)
        $hW = $r * $cos30        # half-width (horizontal)
        $vTop  = [System.Drawing.PointF]::new($cx,        $cy - $hH * 1.10)
        $vTopR = [System.Drawing.PointF]::new($cx + $hW,  $cy - $hH * 0.55)
        $vBotR = [System.Drawing.PointF]::new($cx + $hW,  $cy + $hH * 0.55)
        $vBot  = [System.Drawing.PointF]::new($cx,        $cy + $hH * 1.10)
        $vBotL = [System.Drawing.PointF]::new($cx - $hW,  $cy + $hH * 0.55)
        $vTopL = [System.Drawing.PointF]::new($cx - $hW,  $cy - $hH * 0.55)
        $vMid  = [System.Drawing.PointF]::new($cx,        $cy)

        # Cast to PointF[] explicitly: PowerShell's overload resolver
        # otherwise picks DrawPolygon(Pen, Point[]) (the int variant)
        # and tries to coerce PointF -> Point, which throws.
        [System.Drawing.PointF[]] $topPts   = @($vTop,  $vTopR, $vMid,  $vTopL)
        [System.Drawing.PointF[]] $leftPts  = @($vTopL, $vMid,  $vBot,  $vBotL)
        [System.Drawing.PointF[]] $rightPts = @($vTopR, $vBotR, $vBot,  $vMid)

        # Fill the three faces.
        $brushTop   = New-Object System.Drawing.SolidBrush($accent)
        $brushLeft  = New-Object System.Drawing.SolidBrush($fg)
        $brushRight = New-Object System.Drawing.SolidBrush($shade)
        $g.FillPolygon($brushTop,   $topPts)
        $g.FillPolygon($brushLeft,  $leftPts)
        $g.FillPolygon($brushRight, $rightPts)
        $brushTop.Dispose(); $brushLeft.Dispose(); $brushRight.Dispose()

        # -- Hatch marks (`/:\` echoes of the ASCII art) --------------
        # Skip at 16 px -- the lines turn to mush. At 32+ each face
        # gets two parallel diagonal strokes to mimic the wireframe
        # `/:\` cross-hatching of the dashboard letters.
        if ($s -ge 32) {
            $hatchPen = New-Object System.Drawing.Pen($bg, [math]::Max(1, $s / 64))
            # Left face: lines parallel to the top-left -> bottom edge.
            for ($i = 1; $i -le 2; $i++) {
                $t = $i / 3.0
                $a = [System.Drawing.PointF]::new(
                    $vTopL.X + ($vMid.X  - $vTopL.X) * $t,
                    $vTopL.Y + ($vMid.Y  - $vTopL.Y) * $t)
                $b = [System.Drawing.PointF]::new(
                    $vBotL.X + ($vBot.X  - $vBotL.X) * $t,
                    $vBotL.Y + ($vBot.Y  - $vBotL.Y) * $t)
                $g.DrawLine($hatchPen, $a, $b)
            }
            # Right face: lines parallel to the top-right -> bottom edge.
            for ($i = 1; $i -le 2; $i++) {
                $t = $i / 3.0
                $a = [System.Drawing.PointF]::new(
                    $vTopR.X + ($vMid.X  - $vTopR.X) * $t,
                    $vTopR.Y + ($vMid.Y  - $vTopR.Y) * $t)
                $b = [System.Drawing.PointF]::new(
                    $vBotR.X + ($vBot.X  - $vBotR.X) * $t,
                    $vBotR.Y + ($vBot.Y  - $vBotR.Y) * $t)
                $g.DrawLine($hatchPen, $a, $b)
            }
            # Top face: a single cross-stroke from top-left corner
            # to mid (just a hint -- two lines clutter the small face).
            $tA = [System.Drawing.PointF]::new(
                $vTopL.X + ($vTop.X - $vTopL.X) * 0.5,
                $vTopL.Y + ($vTop.Y - $vTopL.Y) * 0.5)
            $tB = [System.Drawing.PointF]::new(
                $vTopR.X + ($vMid.X - $vTopR.X) * 0.5,
                $vTopR.Y + ($vMid.Y - $vTopR.Y) * 0.5)
            $g.DrawLine($hatchPen, $tA, $tB)
            $hatchPen.Dispose()
        }

        # -- Edge strokes (cube outline) ------------------------------
        $edgePen = New-Object System.Drawing.Pen($bg, [math]::Max(1, $s / 36))
        $g.DrawPolygon($edgePen, $topPts)
        $g.DrawPolygon($edgePen, $leftPts)
        $g.DrawPolygon($edgePen, $rightPts)
        # Inner spine (top-vertex -> mid) for the iso "Y" silhouette.
        $g.DrawLine($edgePen, $vTop, $vMid)
        $edgePen.Dispose()

        # -- Badge (verb-specific glyph in bottom-right) --------------
        if ($Badge -ne 'plain' -and $s -ge 32) {
            $bSize = [int]($s * 0.36)
            $bX    = $s - $bSize - 1
            $bY    = $s - $bSize - 1
            # Green for read-only verbs (dev shell, dashboard, config-edit);
            # orange for state-mutating verbs (build, pull, update).
            $badgeFill = if ($Badge -in @('dev','dash','config')) { $green } else { $accent }
            $badgeBrush = New-Object System.Drawing.SolidBrush($badgeFill)
            $g.FillEllipse($badgeBrush, $bX, $bY, $bSize, $bSize)
            $badgeBrush.Dispose()
            $glyphFont = New-Object System.Drawing.Font("Segoe UI Symbol", [int]($bSize * 0.65), [System.Drawing.FontStyle]::Bold)
            $glyphChar = switch ($Badge) {
                'dev'    { [char]0x276F }   # > chevron right
                'pull'   { [char]0x2193 }   # v down arrow
                'dash'   { [char]0x25A6 }   # # grid
                'build'  { [char]0x2699 }   # * gear
                'update' { [char]0x21BB }   # @ clockwise
                'config' { [char]0x2699 }   # * gear
                'help'   { [char]0x003F }   # ? question mark
            }
            $sf = New-Object System.Drawing.StringFormat
            $sf.Alignment = 'Center'; $sf.LineAlignment = 'Center'
            $glyphBrush = New-Object System.Drawing.SolidBrush($fg)
            $g.DrawString([string]$glyphChar, $glyphFont, $glyphBrush,
                [System.Drawing.RectangleF]::FromLTRB($bX, $bY, $bX + $bSize, $bY + $bSize), $sf)
            $glyphFont.Dispose(); $glyphBrush.Dispose()
        }
        $g.Dispose()
        $bitmaps += ,$bmp
    }
    # Multi-image .ico writer (ICONDIR header + ICONDIRENTRY[] + per-image PNG blocks).
    $fs = [System.IO.File]::Create($Path)
    $bw = New-Object System.IO.BinaryWriter($fs)
    $bw.Write([UInt16]0)                    # reserved
    $bw.Write([UInt16]1)                    # type = icon
    $bw.Write([UInt16]$bitmaps.Count)
    $icoBlocks = @()
    foreach ($bmp in $bitmaps) {
        $ms = New-Object System.IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $icoBlocks += ,$ms.ToArray()
    }
    $offset = 6 + (16 * $bitmaps.Count)
    for ($i = 0; $i -lt $bitmaps.Count; $i++) {
        $b = $bitmaps[$i]; $p = $icoBlocks[$i]
        $bw.Write([byte]($(if ($b.Width  -ge 256) { 0 } else { $b.Width  })))
        $bw.Write([byte]($(if ($b.Height -ge 256) { 0 } else { $b.Height })))
        $bw.Write([byte]0)              # palette
        $bw.Write([byte]0)              # reserved
        $bw.Write([UInt16]1)            # color planes
        $bw.Write([UInt16]32)           # bpp
        $bw.Write([UInt32]$p.Length)
        $bw.Write([UInt32]$offset)
        $offset += $p.Length
    }
    foreach ($p in $icoBlocks) { $bw.Write($p) }
    $bw.Flush(); $bw.Close(); $fs.Close()
    foreach ($bmp in $bitmaps) { $bmp.Dispose() }
}

function Set-MiosGuestKeepAlive {
    # [wsl2].keep_alive: the guest starts at this account's logon and stays open. The staged script does all of it in the
    # account's own profile, so a standard account's install gets it too.
    param([Parameter(Mandatory)][string]$Root)
    $script = Join-Path $Root 'usr\share\mios\windows\mios-wsl-keepalive.ps1'.Replace('\', [string][IO.Path]::DirectorySeparatorChar)
    if (-not (Test-Path -LiteralPath $script)) { Log-Warn "MiOS-DEV keep-alive: $script is missing; WSL stops the guest when it is idle"; return }
    $keepAlive = [bool](Get-MiosTomlValue -Section 'wsl2' -Key 'keep_alive' -Default $true)
    $result = if ($keepAlive) { & $script -Install -FromConfig -Distro (Resolve-MiosBuilderDistribution $DevDistro) }
              else { & $script -Uninstall -FromConfig }
    Log-Ok "MiOS-DEV keep-alive: $($result -join ' ')"
}

function Install-MiosLauncher {
    if ($env:MIOS_SKIP_LAUNCHER -in @('1','true','TRUE','yes')) {
        Log-Warn "MIOS_SKIP_LAUNCHER set -- launcher install skipped"
        return
    }
    Set-Step "Installing MiOS desktop launcher under $MiosInstallDir..."

    foreach ($d in @($MiosInstallDir, $MiosBinDir, $MiosIconsDir, $MiosThemesDir, $StartMenuDir)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
    # Every login this launcher writes (the generated verbs, the shortcuts, the terminal profile) is the MiOS login,
    # resolved once here through Get-MiosLinuxLogin; the guest exists by now. Re-running the installer re-resolves it.
    $miosLogin = Get-MiosLinuxLogin (Resolve-MiosBuilderDistribution $DevDistro)

    # -- 1. Generate the icon family (one .ico per verb) ---------------
    $iconMap = @{
        'mios'         = 'plain'
        'mios-dev'     = 'dev'
        'mios-pull'    = 'pull'
        'mios-dash'    = 'dash'
        'mios-build'   = 'build'
        'mios-update'  = 'update'
        'mios-config'  = 'config'
        'mios-help'    = 'help'
    }
    $icoPaths = @{}
    foreach ($name in $iconMap.Keys) {
        $p = Join-Path $MiosIconsDir "$name.ico"
        try {
            New-MiosIcon -Path $p -Badge $iconMap[$name]
            $icoPaths[$name] = $p
        } catch {
            Log-Warn "icon $name : $($_.Exception.Message)"
        }
    }
    $icoPath = $icoPaths['mios']
    if ($icoPath) { Log-Ok "Generated $($iconMap.Count) MiOS icons under $MiosIconsDir" }
    else          { Log-Warn "icon generation failed -- shortcuts will use default WT icon"; $icoPath = "" }

    $dashPath = Join-Path $MiosBinDir 'mios-dash.ps1'
    $dashScript = @'
$ErrorActionPreference = 'SilentlyContinue'

$Global:MiosProfileMotdRendered = $true

$_miosProfile = Join-Path (Split-Path -Parent $PSScriptRoot) 'powershell\profile.ps1'
if (Test-Path -LiteralPath $_miosProfile) {
    . $_miosProfile
    if (Get-Command Show-MiosDashboard -ErrorAction SilentlyContinue) {
        Show-MiosDashboard
        return
    }
}
Write-Host "  [!] $_miosProfile missing or Show-MiosDashboard not defined." -ForegroundColor Yellow
Write-Host "      Re-run irm | iex Get-MiOS.ps1 to refresh the profile." -ForegroundColor DarkGray
return
'@
    Set-Content -Path $dashPath -Value $dashScript -Encoding UTF8
    Log-Ok "Windows mios-dash staged at $dashPath (delegates to profile Show-MiosDashboard for unified compact rendering)"

    $devResolveBlock = @"
`$Global:MiosDevCandidates = @('$DevDistro', 'podman-$DevDistro', '$LegacyDevName', 'podman-$LegacyDevName')
function Resolve-MiosDevDistro {
    `$wslList = @()
    try { `$wslList = (& wsl.exe -l -q 2>`$null) -split "``r?``n" | ForEach-Object { (`$_ -replace [char]0, '').Trim() } | Where-Object { `$_ } } catch {}
    `$match = `$Global:MiosDevCandidates | Where-Object { `$wslList -contains `$_ } | Select-Object -First 1
    if (-not `$match) { `$match = '$DevDistro' }
    return `$match
}
"@
    $devPath = Join-Path $MiosBinDir 'mios-dev.ps1'
    Set-Content -Path $devPath -Value @"
$devResolveBlock
`$distro = Resolve-MiosDevDistro
if (`$args.Count -eq 0) {
    & (Join-Path `$PSScriptRoot 'mios.cmd') terminal
} else {
    wsl.exe -d `$distro @args
}
"@ -Encoding UTF8

    $userTomlHelperPath = @(
        (Join-Path $Script:MiosEntryRoot 'Get-MiOS.ps1')
        (Join-Path $MiosBootstrapShadow 'Get-MiOS.ps1')
        (Join-Path $MiosRepoDir 'Get-MiOS.ps1')
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $userTomlHelperPath) { throw 'The canonical MiOS private user configuration helpers are unavailable.' }
    $userTomlHelperBlock = Get-MiosUserTomlHelperSource -Path $userTomlHelperPath
    $windowsRefreshBlock = Get-MiosUserTomlHelperSource -Path $userTomlHelperPath -Names @('Update-MiosWindowsBuildCheckout')
    $losslessPullShellHelper = Get-MiosUserTomlHelperSource -Path $userTomlHelperPath -Names @('Get-MiosLosslessPullShell')
    $losslessPullShell = & ([scriptblock]::Create($losslessPullShellHelper + "`nGet-MiosLosslessPullShell"))
    $miosBuildRefLiteral = "'" + ([string]$MiosRef).Replace("'", "''") + "'"
    $miosBootstrapRefLiteral = "'" + ([string]$MiosBootstrapRef).Replace("'", "''") + "'"

    # The installed layout's MiOS checkout, baked into the verb scripts instead of a guessed drive root (C:\, C:\MiOS, M:\).
    $miosRepoLiteral = "'" + $MiosRepoDir.Replace("'", "''") + "'"
    $_repoTrim = $MiosRepoDir.TrimEnd('\')
    $miosRepoWsl = '/mnt/' + $_repoTrim.Substring(0, 1).ToLower() + ($_repoTrim.Substring(2) -replace '\\', '/')
    $pullPath = Join-Path $MiosBinDir 'mios-pull.ps1'
    $pullScript = @"
$devResolveBlock
$windowsRefreshBlock
`$ErrorActionPreference = 'Continue'
`$sysLetter = if (`$env:SystemDrive) { `$env:SystemDrive } else { 'C:' }
`$miosRoot = $miosRepoLiteral
if ((Test-Path (Join-Path `$miosRoot '.git')) -and (Get-Command git -ErrorAction SilentlyContinue)) {
    Update-MiosWindowsBuildCheckout -Path `$miosRoot -Ref $miosBuildRefLiteral
} else {
    Write-Host '  [mios-pull] Windows checkout is unavailable -- preserving the staged tree.' -ForegroundColor Yellow
}
# END WINDOWS CHECKOUT REFRESH

# The contained native companion follows the same preservation contract.
# External native pull implementations are not part of this generated entrypoint.
`$inlinePull = @'
$losslessPullShell
'@
`$inlinePullLf = `$inlinePull.Replace("``r``n", "``n")
`$inlinePullLf | wsl.exe -d (Resolve-MiosDevDistro) --user $miosLogin -- sh -s -- / $miosBuildRefLiteral --sudo
if (`$LASTEXITCODE -ne 0) { throw 'The native checkout refused a safe refresh; local work was preserved.' }
"@
    Set-Content -Path $pullPath -Value $pullScript -Encoding UTF8

    $bootstrapBuild = Join-Path $MiosBootstrapShadow 'build-mios.ps1'
    $bootstrapFallback = Join-Path $MiosRepoDir 'build-mios.ps1'
    $updatePath = Join-Path $MiosBinDir 'mios-update.ps1'
    $updateScript = @"
# <MiOSRoot>\bin\mios-update.ps1 -- self-updating bootstrap re-runner.
# Advances a clean bootstrap checkout safely, then runs its current build script.
$windowsRefreshBlock
`$ErrorActionPreference = 'Continue'
`$shadow      = "$MiosBootstrapShadow"
`$bootstrapBs = "$bootstrapBuild"

if (Test-Path (Join-Path `$shadow '.git')) {
    Update-MiosWindowsBuildCheckout -Path `$shadow -Ref $miosBootstrapRefLiteral
} else {
    Write-Host '  [mios update] Bootstrap checkout is unavailable -- running the current staged build script.' -ForegroundColor Yellow
}
# END BOOTSTRAP CHECKOUT REFRESH

# Re-run the preserved bootstrap checkout with all forwarded args.
if (-not (Test-Path -LiteralPath `$bootstrapBs -PathType Leaf)) { `$bootstrapBs = "$bootstrapFallback" }
if (Test-Path `$bootstrapBs) {
    & pwsh.exe -NoProfile -File `$bootstrapBs @args
} else {
    Write-Host "  [mios update] build-mios.ps1 not found at `$bootstrapBs" -ForegroundColor Red
    Write-Host "  [mios update] Re-paste the canonical irm|iex one-liner to recover:" -ForegroundColor Yellow
    Write-Host '    powershell -ExecutionPolicy Bypass -Command "irm $($MiosBootstrapRaw)/Get-MiOS.ps1 | iex"' -ForegroundColor DarkGray
}
"@
    Set-Content -Path $updatePath -Value $updateScript -Encoding UTF8

    $cfgPath = Join-Path $MiosBinDir 'mios-config.ps1'
    $_shadowCfg = (Join-Path $MiosBootstrapShadow 'usr\share\mios\configurator\mios.html') -replace '\\','\\'
    $_legacyCfg = (Join-Path $MiosShareDir 'mios\usr\share\mios\configurator\mios.html') -replace '\\','\\'
    $cfgScript = @"
`$_candidates = @(
    'C:\usr\share\mios\configurator\mios.html',
    'C:\MiOS\usr\share\mios\configurator\mios.html',
    'M:\usr\share\mios\configurator\mios.html',
    "$_shadowCfg",
    "$_legacyCfg"
)
`$_html = `$null
foreach (`$_c in `$_candidates) { if (`$_c -and (Test-Path -LiteralPath `$_c)) { `$_html = `$_c; break } }
if (`$_html) { Start-Process `$_html }
else {
    Write-Host "MiOS configurator HTML not found. Tried:" -ForegroundColor Yellow
    foreach (`$_c in `$_candidates) { Write-Host "  `$_c" -ForegroundColor DarkGray }
    Write-Host "Run 'mios update' to refresh the overlay." -ForegroundColor DarkGray
}
"@
    Set-Content -Path $cfgPath -Value $cfgScript -Encoding UTF8

    # mios-help.ps1 -- comprehensive help / verb listing. Standalone
    # script (not just the M:\ profile's mios-help function) so the
    # `MiOS Help.lnk` Start Menu shortcut can target it. The script
    # uses the same MiOS palette as the rest of the surface.
    $helpPath   = Join-Path $MiosBinDir 'mios-help.ps1'
    $helpScript = @'
# <MiOSRoot>\bin\mios-help.ps1 -- the `mios help` verb.
# Comprehensive verb + functionality listing. Run from any MiOS
# terminal (`mios help` or click the MiOS Help Start Menu shortcut).
$ErrorActionPreference = 'SilentlyContinue'

# Color palette -- mirrors mios.toml [colors]. Hardcoded fallbacks
# so this script works even when mios.toml isn't yet on disk.
$accent = 'Cyan'      # operator blue (#1A407F)
$muted  = 'DarkGray'  # silver
$ok     = 'Green'     # wave green
$warn   = 'Yellow'    # sunset orange

function Header {
    param([string]$T, [string]$Sub = '')
    Write-Host ''
    Write-Host "  $T" -ForegroundColor $accent
    Write-Host ('  ' + ((([char]0x2500).ToString()) * [math]::Min(76, $T.Length + 4))) -ForegroundColor $muted
    if ($Sub) { Write-Host "  $Sub" -ForegroundColor $muted; Write-Host '' }
}

function Verb {
    param([string]$V, [string]$D)
    Write-Host ('  {0,-12} {1}' -f $V, $D) -ForegroundColor White
}

function Note {
    param([string]$T)
    Write-Host "  $T" -ForegroundColor $muted
}

try { Clear-Host } catch {}
Write-Host ''
Write-Host ("  $([char]0x256D)" + ("$([char]0x2500)" * 74) + "$([char]0x256E)") -ForegroundColor $accent
Write-Host "  $([char]0x2502)                   MiOS  --  Help / Verb Reference                        $([char]0x2502)" -ForegroundColor $accent
# Tagline resolves through mios.toml [branding].tagline_long at runtime
# (SSOT). No hardcoding -- per operator: "no hardcoding ANYWHERE".
$_helpTagline = 'Immutable Fedora AI Workstation  --  Self-replicating bootc OS'
foreach ($_tcand in @("$env:USERPROFILE\.config\mios\mios.toml",'C:\etc\mios\mios.toml','C:\usr\share\mios\mios.toml','C:\MiOS\usr\share\mios\mios.toml','M:\etc\mios\mios.toml','M:\usr\share\mios\mios.toml')) {
    if (Test-Path -LiteralPath $_tcand) {
        try {
            $_tt = [IO.File]::ReadAllText($_tcand, (New-Object System.Text.UTF8Encoding($false)))
            $_m = [regex]::Match($_tt, '(?ms)^\[branding\].*?^\s*tagline_long\s*=\s*"([^"]+)"')
            if ($_m.Success) { $_helpTagline = $_m.Groups[1].Value; break }
        } catch {}
    }
}
$_helpTagPad = $_helpTagline.PadRight(72).Substring(0, [math]::Min(72, $_helpTagline.Length))
Write-Host ("  $([char]0x2502)   " + $_helpTagPad.PadRight(72) + "   $([char]0x2502)") -ForegroundColor $accent
Write-Host ("  $([char]0x2570)" + ("$([char]0x2500)" * 74) + "$([char]0x256F)") -ForegroundColor $accent

Header 'Core verbs' 'Type any of these in a MiOS terminal, OR click the matching Start Menu shortcut.'
Verb 'mios'         '(no arg) -- open this help; runs `mios help` by default'
Verb 'mios build'   'Promote Downloads edits, sync the overlay, SSH into MiOS-DEV,'
Note '               ignite mios-build-driver -- the full OCI build pipeline.'
Verb 'mios code'    'Open code-server (VS Code in a browser) at http://localhost:8800/.'
Note '               Login: mios. Terminal pre-rooted at your home; `git clone'
Note '               http://mios-forge:3000/<user>/<repo>.git` works in-browser.'
Verb 'mios config'  'Open the HTML configurator (mios.toml editor) in your browser.'
Note '               Edit identity, AI, packages, ports, services, theme, etc.'
Verb 'mios dash'    'Render the framed MiOS dashboard (banner + fastfetch + verbs).'
Verb 'mios dev'     'Drop into the MiOS-DEV podman machine as user `mios` at /.'
Verb 'mios pull'    'Refresh the native root overlay (no rebuild).'
Verb 'mios update'  'Re-run the bootstrap (cache-busted) -- refresh terminal + dev VM.'
Verb 'mios help'    'This list.'
Note ''
Verb 'mios <Q>'     'Chat through MiOS. Anything that is not a known'
Note '               verb is sent to the native SSOT-resolved MIOS_AI_ENDPOINT;'
Note '               the response is printed in the terminal.'
Note '               Example: mios what kargs do I need for VFIO passthrough'

Header 'Native Windows apps' 'The five-app MiOS surface (Start Menu + Desktop).'
Verb 'MiOS'         'The MiOS terminal. Themed Windows Terminal MiOS profile, 80x20,'
Note '                acrylic 50%%, MiOS color palette, oh-my-posh + dashboard on'
Note '                every launch. Right-click -> Pin to Start / Pin to Taskbar.'
Verb 'MiOS-DEV'     'Drops you into the MiOS-DEV podman machine immediately.'
Verb 'MiOS Config'  'Opens mios.html (the configurator) in the default browser.'
Note '                Edit identity, AI, packages, ports, services, theme. Save'
Note '                writes mios.toml to %USERPROFILE%\Downloads; `mios build`'
Note '                step 2 imports it into the private user configuration tier.'
Verb 'MiOS Help'    'This help screen, as a clickable app.'
Verb 'Uninstall MiOS' 'Remove MiOS (preserves per-user config).'

Header 'How MiOS is laid out' 'Every operator-tunable value lives in mios.toml.'
Note '   C:\                            System drive (MiOS root overlay)'
Note '   C:\MiOS                        The mios.git sub-repo tree (`.git IS /` on deploy)'
Note '   C:\mios-bootstrap              The mios-bootstrap.git sub-repo tree'
Note '   C:\mios-micro                  The mios-micro.git sub-repo tree'
Note '   C:\MiOS-RnD                    The MiOS-RnD.git sub-repo tree'
Note '   C:\-dev-loop                   The -dev-loop.git sub-repo tree'
Note '   ~/.config/mios/mios.toml        Private operator configuration (Windows and MiOS-DEV)'
Note '   C:\etc\mios\mios.toml          Credential-free host overrides'
Note '   C:\usr\share\mios\mios.toml    Vendor SSOT (default values)'
Note '   C:\MiOS\bin\                   Verb scripts (mios-build, mios-dev, mios-help, ...)'
Note '   C:\MiOS\themes\mios.omp.json   oh-my-posh theme (MiOS palette)'
Note '   C:\MiOS\powershell\profile.ps1 PowerShell profile (dashboard + oh-my-posh init)'
Note '   C:\MiOS\fastfetch\config.jsonc fastfetch theme (banner + system info)'

Header 'The Day-0 -> Day-N self-replication flow'
Note '   Day-0 (Windows host): irm | iex Get-MiOS.ps1'
Note '          -> ack + Podman Desktop + MiOS-DEV machine'
Note '          -> install Windows Terminal + pwsh 7 + Geist Mono + oh-my-posh'
Note '          -> register MiOS as a native Windows app (Start Menu + Desktop)'
Note '          -> STOP. Operator opens the MiOS app and types `mios build`.'
Note ''
Note '   `mios build` (operator-typed) -- triggers the full build pipeline:'
Note '          -> import Downloads/mios.toml privately into both user configuration tiers'
Note '          -> clean-only Windows fast-forward, then mios-pull for the native root'
Note '          -> SSH into MiOS-DEV -> /usr/libexec/mios/mios-build-driver'
Note '          -> overlay -> account -> install -> smoketest -> build -> deploy'
Note '          -> bootc switch + reboot -> MiOS-DEV IS MiOS (full parity)'
Note ''
Note '   Day-N (inside MiOS-DEV / any Fedora bootc host):'
Note '          -> dev environment runs INSIDE MiOS-DEV (Epiphany via WSLg)'
Note '          -> dual-push: local Forgejo + GitHub -> CI/CD -> bootc switch'
Note '          -> test deployments: Hyper-V, WSL2/g, QEMU, OCI, ISO, USB, RAW'

Header 'Architectural laws (every contribution obeys these)'
Note '   1. USR-OVER-ETC          static config in /usr/lib, /etc is admin-override only'
Note '   2. NO /VAR WRITES AT BUILD   tmpfiles.d realises /var at first boot'
Note '   3. GIT-MANAGED ROOT      `.git` IS `/` on every deployed host'
Note '   4. BOOTC-CONTAINER-LINT  every build ends with `bootc container lint`'
Note '   5. UNIFIED-AI-REDIRECTS  every OpenAI-API client targets MIOS_AI_ENDPOINT'
Note '                            (the native SSOT resolver selects the agent front door)'
Note '   6. UNPRIVILEGED-QUADLETS every Quadlet declares User=, Group=, Delegate=yes'

Header 'Where to dig deeper'
Note '   mios.html    /usr/share/mios/configurator/mios.html   (HTML editor for mios.toml)'
Note '   AGENTS.md    C:\MiOS\AGENTS.md                        (canonical agents.md doc)'
Note '   README.md    C:\MiOS\README.md                        (project overview)'
Note "   GitHub       $($MiosRepoUrl -replace '\.git$','')"
Note ''
Note '   Press any key to close...'
[void]([System.Console]::ReadKey($true))
'@
    Set-Content -Path $helpPath -Value $helpScript -Encoding UTF8
    Log-Ok "mios-help.ps1 (full verb + functionality reference) staged at $helpPath"

    $buildPath = Join-Path $MiosBinDir 'mios-build.ps1'
    $buildScript = @"
$devResolveBlock
$userTomlHelperBlock
$windowsRefreshBlock
`$ErrorActionPreference = 'Stop'
# Saved operator TOML remains in the private USER tier on both hosts.
# Do not refresh any overlay or archive the download before both private writes succeed.
`$downloads = Join-Path `$env:USERPROFILE 'Downloads'
`$tomlDst = Join-Path `$env:USERPROFILE '.config\mios\mios.toml'
`$tomlSrc = Get-ChildItem -LiteralPath `$downloads -Filter 'mios*.toml' -File -ErrorAction SilentlyContinue |
    Where-Object { `$_.Name -notmatch '\.imported-' } |
    Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
try {
    `$distro = Resolve-MiosDevDistro
    if (`$tomlSrc) { `$tomlDst = Import-MiosUserToml -SourcePath `$tomlSrc.FullName -DestinationPath `$tomlDst }
    if (Test-Path -LiteralPath `$tomlDst -PathType Leaf) {
        Sync-MiosUserTomlToBuilder -Path `$tomlDst -Distro `$distro -User '$miosLogin'
    }
    if (`$tomlSrc) {
        `$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
        `$archive = Join-Path `$tomlSrc.DirectoryName (`$tomlSrc.BaseName + '.imported-' + `$stamp + '.toml')
        Move-Item -LiteralPath `$tomlSrc.FullName -Destination `$archive -ErrorAction Stop
        Write-Host '  [promote] saved config imported into the private Windows and MiOS-DEV user tiers.' -ForegroundColor Green
    } else {
        Write-Host '  [promote] no saved mios*.toml in Downloads -- using the current user configuration.' -ForegroundColor DarkGray
    }
} catch {
    throw 'Private MiOS user configuration import or builder handoff failed; any saved download is preserved. Build stopped.'
}
# END PRIVATE USER CONFIGURATION HANDOFF
`$ErrorActionPreference = 'Continue'

`$sysLetter = if (`$env:SystemDrive) { `$env:SystemDrive } else { 'C:' }
`$miosRoot = $miosRepoLiteral
if ((Test-Path (Join-Path `$miosRoot '.git')) -and (Get-Command git -ErrorAction SilentlyContinue)) {
    Update-MiosWindowsBuildCheckout -Path `$miosRoot -Ref $miosBuildRefLiteral
} else {
    Write-Host '  [pull] Windows source checkout or git is unavailable -- using the current staged tree.' -ForegroundColor Yellow
}

# Now refresh the dev VM root (/) via mios-pull.ps1.
`$pull = Join-Path `$PSScriptRoot 'mios-pull.ps1'
if (Test-Path `$pull) {
    Write-Host '  [pull] dev VM: syncing / overlay to origin/main...' -ForegroundColor Cyan
    & pwsh.exe -NoProfile -File `$pull
} else {
    Write-Host '  [pull] mios-pull.ps1 not found -- skipping dev VM pull, build will run against staged dev tree' -ForegroundColor Yellow
}

`$distro = Resolve-MiosDevDistro
`$podmanMachine = `$distro -replace '^podman-', ''
Write-Host ''
Write-Host ('  [build] pre-warming WSL distro {0} ...' -f `$distro) -ForegroundColor DarkGray
try {
    & wsl.exe -d `$distro --user $miosLogin -- true 2>&1 | Out-Null
} catch {}

Write-Host ('  [build] starting WSL-Podman machine: {0} ...' -f `$podmanMachine) -ForegroundColor Cyan
try {
    & podman machine start `$podmanMachine 2>&1 | ForEach-Object {
        `$line = `$_.ToString()
        # Filter noise. "already running" is happy-path; "machine did
        # not transition into running state" is a known false-positive
        # on WSL-backed machines when the api-proxy pipe is slow to
        # surface -- the distro is up, the daemon is reachable,
        # podman's own state cache just hasn't caught up yet.
        if (`$line -match 'is already running') {
            Write-Host '    (machine already running)' -ForegroundColor DarkGray
        } elseif (`$line -match 'machine did not transition into running state' -or
                  `$line -match 'could not start api proxy since expected pipe is not available' -or
                  `$line -match 'API forwarding for Docker API clients is not available') {
            Write-Host ('    (non-fatal: ' + `$line + ')') -ForegroundColor DarkGray
        } else {
            Write-Host ('    ' + `$line) -ForegroundColor DarkGray
        }
    }
} catch {
    Write-Host ('  [build] podman machine start threw: ' + `$_.Exception.Message) -ForegroundColor Yellow
    Write-Host '  [build] continuing -- wsl.exe -d already has the distro live; podman daemon should be reachable inside it.' -ForegroundColor Yellow
}

# Brief settling pause so podman API socket is reachable before the
# build driver's first `podman ...` invocation.
Start-Sleep -Milliseconds 800

# The driver comes from the installed MiOS checkout only, so the build runs the checked-out source, never a download.
`$driverSrc = '$miosRepoWsl/usr/libexec/mios/mios-build-driver'
Write-Host ('  [build] staging mios-build-driver into {0}:/usr/libexec/mios/' -f `$distro) -ForegroundColor DarkGray
& wsl.exe -d `$distro --user root -- bash -c "mkdir -p /usr/libexec/mios && if [ -r '`$driverSrc' ]; then cp '`$driverSrc' /usr/libexec/mios/mios-build-driver && chmod +x /usr/libexec/mios/mios-build-driver && echo '[stage] driver staged from `$driverSrc'; else echo '[stage] ERROR: `$driverSrc is not readable inside `$distro'; exit 1; fi"
if (`$LASTEXITCODE -ne 0) {
    Write-Host '  [build] mios-build-driver could not be staged from the installed MiOS checkout; build stopped.' -ForegroundColor Red
    exit 1
}

Write-Host ''
Write-Host ('  [build] handing off to {0}:/usr/libexec/mios/mios-build-driver' -f `$distro) -ForegroundColor Cyan
Write-Host '  [build] (this builds the OCI image inside MiOS-DEV; first run takes 10-30 min)' -ForegroundColor DarkGray
Write-Host ''
& wsl.exe -d `$distro --user $miosLogin --cd / -- bash -lc '/usr/libexec/mios/mios-build-driver'
`$_drc = `$LASTEXITCODE
if (`$_drc -ne 0) {
    Write-Host ('  [build] OCI image build FAILED inside {0} (exit {1}) -- MiOS AI will NOT be operational until this build succeeds; see the log above.' -f `$distro, `$_drc) -ForegroundColor Red
    exit `$_drc
}
Write-Host '  [build] OCI image build completed OK.' -ForegroundColor Green
# Install-robustness run the post-bootstrap acceptance smoke now that
# the image built -- it was authored to run "at the end of mios build" but was
# never wired in, so the AI-plane "is it operational?" check never executed. The
# smoke is best-effort here (non-fatal): a still-warming AI plane warns rather
# than failing the build verb; `mios smoke` re-runs it on demand.
`$_smoke = '$miosRepoWsl/tests/post-bootstrap-smoke.sh'
if ((& wsl.exe -d `$distro --user root -- bash -lc "test -f `$_smoke && echo y" 2>`$null) -eq 'y') {
    Write-Host '  [build] running post-bootstrap acceptance smoke (AI-plane + parity)...' -ForegroundColor Cyan
    & wsl.exe -d `$distro --user root -- bash `$_smoke
    if (`$LASTEXITCODE -ne 0) { Write-Host '  [build] smoke reported issues (see above) -- re-run with: mios smoke' -ForegroundColor Yellow }
} else {
    Write-Host '  [build] smoke script not found at tests -- skipping (run: mios smoke)' -ForegroundColor DarkGray
}
"@
    Set-Content -Path $buildPath -Value $buildScript -Encoding UTF8
    Log-Ok "mios-build.ps1 (the `mios build` verb) staged at $buildPath"

    $hubPath   = Join-Path $MiosBinDir 'mios.ps1'
    $hubScript = @'
$ErrorActionPreference = 'SilentlyContinue'
$Script:MiOSBin  = $PSScriptRoot
$Script:MiOSRoot = Split-Path -Parent $Script:MiOSBin

# The native entry hands verbs it does not own back to this hub, so a hub reached from its own dispatch is a loop.
if ($env:MiosHubActive) {
    Write-Host "  [!] mios verb '$($args -join ' ')' has no handler (the native entry returned it to the hub)." -ForegroundColor Yellow
    exit 64
}

# Canonical profile body (Show-MiosDashboard + mios <verb> dispatcher), loaded for its functions only: dispatching a
# verb must not open the host terminal the body starts for an interactive session.
$_miosProfile = Join-Path $Script:MiOSRoot 'powershell\profile.ps1'
if (Test-Path -LiteralPath $_miosProfile) {
    $_skipMotd = $env:MIOS_SKIP_MOTD
    $env:MIOS_SKIP_MOTD = '1'
    try { . $_miosProfile } catch {
        Write-Host "  [!] Failed to load $_miosProfile : $($_.Exception.Message)" -ForegroundColor Yellow
    } finally { $env:MIOS_SKIP_MOTD = $_skipMotd }
}

if ($args.Count -gt 0) {
    $verb = $args[0]
    $rest = if ($args.Count -gt 1) { $args[1..($args.Count - 1)] } else { @() }
    # Only a function is a dispatcher here: a command named mios may be this very script on PATH.
    $dispatcher = Get-Command mios -CommandType Function -ErrorAction SilentlyContinue
    $vScript = Join-Path $Script:MiOSBin "mios-$verb.ps1"
    $nativeEntry = Join-Path $Script:MiOSBin 'mios-native-entry.ps1'
    if (-not $dispatcher -and (Test-Path -LiteralPath $vScript)) {
        & $vScript @rest
    } elseif ($dispatcher -or (Test-Path -LiteralPath $nativeEntry)) {
        # Both of these may hand an unowned verb back to this hub; the guard turns that into one refusal.
        $env:MiosHubActive = '1'
        try {
            if ($dispatcher) { & $dispatcher $verb @rest } else { & $nativeEntry $verb @rest }
        } finally { Remove-Item Env:MiosHubActive -ErrorAction SilentlyContinue }
    } else {
        Write-Host "  [!] mios verb '$verb' not found ($vScript)." -ForegroundColor Yellow
    }
}
'@
    Set-Content -Path $hubPath -Value $hubScript -Encoding UTF8
    Log-Ok "MiOS app staged at $hubPath"
    # CMD is also the default Windows OpenSSH shell. A machine-PATH .cmd must
    # exist independently of the user's PowerShell profile, including Xbox.
    $_nativeSetup = Join-Path $MiosRepoDir 'usr\share\mios\windows\mios-native-client-setup.ps1'
    if (-not (Test-Path -LiteralPath $_nativeSetup)) { throw "Native MiOS CMD setup missing: $_nativeSetup" }
    # Phase 3 built the catalog before the Quadlet realize stage; this process does not build it twice.
    if (-not $script:MiosNativeCatalogInstalled) { $null = Install-MiosNativeCatalog -Root $MiosRepoDir -Machine $DevDistro }
    $_setupArgs = Get-MiosClientSetupArguments -Setup $_nativeSetup -Distro $DevDistro -SourceRoot $MiosRepoDir
    # The client setup probes the native MiOS-MCP payload; nothing else installs it outside the image build.
    Install-MiosNativeMcp -Machine $DevDistro
    & $_nativeSetup @_setupArgs
    if (-not $?) { throw 'Native MiOS CMD/client setup failed' }

    # mios-code.ps1 -- `mios code` verb. Opens code-server in the
    # operator's default browser.
    $codePath = Join-Path $MiosBinDir 'mios-code.ps1'
    $codeScript = @'
# <MiOSRoot>\bin\mios-code.ps1 -- the `mios code` verb.
# Opens code-server (VS Code in a browser) in the default browser.
# Resolves the URL via mios.toml [ports].code_server (default 8800).
param([Parameter(ValueFromRemainingArguments)] $Args)
$ErrorActionPreference = 'SilentlyContinue'
$port = 8800
foreach ($_t in @("$env:USERPROFILE\.config\mios\mios.toml",'C:\etc\mios\mios.toml','C:\usr\share\mios\mios.toml','C:\MiOS\usr\share\mios\mios.toml','M:\etc\mios\mios.toml','M:\usr\share\mios\mios.toml')) {
    if (Test-Path -LiteralPath $_t) {
        try {
            $_txt = [IO.File]::ReadAllText($_t, (New-Object System.Text.UTF8Encoding($false)))
            $_m = [regex]::Match($_txt, '(?ms)^\[ports\].*?^\s*code_server\s*=\s*(\d+)')
            if ($_m.Success) { $port = [int]$_m.Groups[1].Value; break }
        } catch {}
    }
}
$url = "http://localhost:$port/"
Write-Host "  Opening $url (login: mios)" -ForegroundColor DarkGray
Start-Process $url | Out-Null
'@
    Set-Content -Path $codePath -Value $codeScript -Encoding UTF8

    # mios-ai.ps1 -- enter the native workspace in this terminal.
    $aiPath = Join-Path $MiosBinDir 'mios-ai.ps1'
    $aiScript = @'
# AI-hint: Legacy Windows mios-ai command enters the native AI workspace in the invoking terminal.
# AI-related: usr/share/mios/windows/mios-native-client-setup.ps1, build-mios.ps1
param([Parameter(ValueFromRemainingArguments=$true)][string[]]$Arguments)
$nativeBin = if ($env:MIOS_NATIVE_BIN) { $env:MIOS_NATIVE_BIN } else { $PSScriptRoot }
$entry = Join-Path $nativeBin 'mios-native-entry.ps1'
if (-not (Test-Path -LiteralPath $entry)) { throw 'MiOS native terminal entrypoint is missing; run the MiOS native client setup.' }
& $entry ai @Arguments
'@
    Set-Content -Path $aiPath -Value $aiScript -Encoding UTF8

    # mios-mon.ps1 -- the `mios mon` verb.
    $monPath = Join-Path $MiosBinDir 'mios-mon.ps1'
    $monScript = @'
# <MiOSRoot>\bin\mios-mon.ps1 -- the `mios mon` verb.
param([Parameter(ValueFromRemainingArguments)][string[]] $Arguments)
if (-not $Arguments) { $Arguments = @('--monitor') }
$bins = @($env:MIOS_NATIVE_BIN, $PSScriptRoot, "$env:SystemDrive\MiOS\bin", "$env:LOCALAPPDATA\MiOS\bin") | Where-Object { $_ }
# By full path: the bare name would find this script again.
$mon = $bins | ForEach-Object { Join-Path $_ 'mios-mon.exe' } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if ($mon) { & $mon @Arguments; exit $LASTEXITCODE }
# Not installed yet: the monitor inside the MiOS distro, when that runs already. It is never started for this. Without
# a binding it is the distro this script was written for.
$binding = $bins | ForEach-Object { Join-Path $_ 'native-binding.json' } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
$guest = if ($binding) { Get-Content -Raw -LiteralPath $binding | ConvertFrom-Json } else { [pscustomobject]@{ distro = '@DISTRO@'; linuxUser = '@LOGIN@' } }
$running = @(& wsl.exe --list --running --quiet) -replace "`0", '' | ForEach-Object { $_.Trim() }
if ($guest.distro -and $guest.linuxUser -and $running -contains $guest.distro) {
    & wsl.exe -d $guest.distro -u $guest.linuxUser -- /usr/bin/mios mon @Arguments
    exit $LASTEXITCODE
}
Write-Host "  [!] MiOS monitor is not installed yet ($($bins[0])\mios-mon.exe)." -ForegroundColor Yellow
exit 1
'@
    $monScript = $monScript.Replace('@DISTRO@', (Resolve-MiosBuilderDistribution $DevDistro)).Replace('@LOGIN@', $miosLogin)
    Set-Content -Path $monPath -Value $monScript -Encoding UTF8

    $monitorPath = Join-Path $MiosBinDir 'mios-monitor.ps1'
    $monitorScript = @'
# <MiOSRoot>\bin\mios-monitor.ps1 -- alias for `mios mon` verb.
param([Parameter(ValueFromRemainingArguments)] $Args)
& (Join-Path $PSScriptRoot 'mios-mon.ps1') @Args
'@
    Set-Content -Path $monitorPath -Value $monitorScript -Encoding UTF8

    # System verbs -- forward to the dev VM via wsl.exe.
    $systemVerbs = @('xbox','virt','vfio','tune','summary','profile','assess','iommu','theme','user')
    foreach ($v in $systemVerbs) {
        $vPath = Join-Path $MiosBinDir "mios-$v.ps1"
        $vScript = @"
# <MiOSRoot>\bin\mios-$v.ps1 -- the `mios $v` verb.
# Forwards the command to the MiOS-DEV WSL distro.
param([Parameter(ValueFromRemainingArguments)] `$Args)
`$_distro = 'podman-MiOS-DEV'
try {
    `$_wsl = (& wsl.exe -l -q 2>`$null) -split "``r?`n" | ForEach-Object { (`$_ -replace [char]0,'').Trim() } | Where-Object { `$_ }
    foreach (`$_cand in @('podman-MiOS-DEV','MiOS-DEV')) {
        if (`$_wsl -contains `$_cand) { `$_distro = `$_cand; break }
    }
} catch {}
& wsl.exe -d `$_distro --user $miosLogin -- mios $v @Args
"@
        Set-Content -Path $vPath -Value $vScript -Encoding UTF8
    }

    # mios-ask.ps1 -- chat through the configured MiOS agent surface from the Windows
    # PowerShell terminal. Invoked by the `mios` dispatcher whenever
    # the first arg isn't a known verb. POSTs to MIOS_AI_ENDPOINT
    # resolved by the native SSOT runtime, then prints the response.
    $askPath = Join-Path $MiosBinDir 'mios-ask.ps1'
    $askScript = @'
# <MiOSRoot>\bin\mios-ask.ps1 -- chat through the SSOT OpenAI-compatible agent surface.
param([Parameter(ValueFromRemainingArguments)] [string[]] $Q)
$ErrorActionPreference = 'Stop'
if (-not $Q -or $Q.Count -eq 0) {
    Write-Host '  Usage: mios <question or instruction>' -ForegroundColor Yellow
    return
}
$query = ($Q -join ' ').Trim()
if (-not $query) { return }

# Use the same native six-tier resolver as the terminal and installed clients.
# The agent model is the public gateway model, not the inference backend model.
$resolver = Join-Path $PSScriptRoot 'mios-resolver.exe'
if (-not (Test-Path -LiteralPath $resolver -PathType Leaf)) {
    $command = Get-Command mios-resolver.exe -CommandType Application -ErrorAction SilentlyContinue
    if (-not $command) { throw 'MiOS native SSOT resolver is missing; repair the native runtime.' }
    $resolver = $command.Source
}
$resolvedText = @(& $resolver --emit=json 2>$null)
if ($LASTEXITCODE -ne 0) { throw 'MiOS native SSOT resolution failed; repair the configuration before asking.' }
try { $resolved = ($resolvedText -join "`n") | ConvertFrom-Json -ErrorAction Stop }
catch { throw 'MiOS native SSOT resolver returned invalid JSON.' }
$resolvedText = $null
$exports = $resolved.exports
if (-not $exports) { throw 'MiOS native SSOT resolver returned no resolved exports.' }
$endpoint = if ($env:MIOS_AI_ENDPOINT) { [string]$env:MIOS_AI_ENDPOINT } else { [string]$exports.MIOS_AI_ENDPOINT }
$model = if ($env:MIOS_AI_GATEWAY_MODEL) { [string]$env:MIOS_AI_GATEWAY_MODEL } else { [string]$exports.MIOS_AI_AGENT_MODEL }
$apiKey = if ($env:MIOS_AI_KEY) { [string]$env:MIOS_AI_KEY } else { [string]$exports.MIOS_AI_KEY }
$resolved = $null
$exports = $null
foreach ($setting in @($endpoint, $model)) {
    if ([string]::IsNullOrWhiteSpace($setting) -or $setting.Contains('${') -or $setting -match '[\x00-\x1f\x7f]') {
        throw 'MiOS agent endpoint or model is missing, invalid or unresolved.'
    }
}
$endpoint = $endpoint.TrimEnd('/')
$uri = $null
if (-not [Uri]::TryCreate($endpoint, [UriKind]::Absolute, [ref]$uri) -or
    $uri.Scheme -notin @('http', 'https') -or -not $uri.Host -or
    $uri.UserInfo -or $uri.Query -or $uri.Fragment -or $uri.AbsolutePath -ne '/v1') {
    throw 'MiOS agent endpoint must be an HTTP(S) /v1 address without embedded credentials.'
}
if ($apiKey.Contains('${') -or $apiKey -match '[\x00-\x1f\x7f]') {
    throw 'MiOS API credential is invalid or unresolved.'
}
$headers = @{ 'Content-Type' = 'application/json' }
if ($apiKey) { $headers['Authorization'] = "Bearer $apiKey" }
$body = @{
    model = $model
    messages = @(@{ role = 'user'; content = $query })
    stream = $false
} | ConvertTo-Json -Depth 8 -Compress
try {
    $resp = Invoke-RestMethod -Method Post -Uri "$endpoint/chat/completions" -Headers $headers -Body $body -TimeoutSec 120 -ErrorAction Stop
    $content = $resp.choices[0].message.content
    if (-not $content) { throw 'MiOS agent returned an empty response.' }
    Write-Host $content
} finally {
    $apiKey = $null
    $headers.Clear()
}
'@
    Set-Content -Path $askPath -Value $askScript -Encoding UTF8

    Log-Ok "Bin scripts staged: mios (app), mios-dash, mios-dev, mios-pull, mios-update, mios-config, mios-code, mios-ask"

    # Also drop a VERSION file so mios-dash can render the current ver.
    Set-Content -Path (Join-Path $MiosInstallDir 'VERSION') -Value $MiosVersion.TrimStart('v') -Encoding UTF8

    # -- 3. PowerShell profile: mios-* functions (idempotent block) ----
    $profilePath = $PROFILE.CurrentUserAllHosts
    if (-not $profilePath) { $profilePath = $PROFILE }
    $profileDir  = Split-Path $profilePath -Parent
    if (-not (Test-Path $profileDir)) { New-Item -ItemType Directory -Path $profileDir -Force | Out-Null }
    $existing = if (Test-Path $profilePath) { Get-Content $profilePath -Raw } else { '' }
    $marker   = '# >>> MiOS dash function >>>'
    $endMark  = '# <<< MiOS dash function <<<'
    $miosBinForProfile = $MiosBinDir -replace '\\', '\\'
    $dashFn = @"
$marker
`$Global:MiosBin = "$miosBinForProfile"
function mios-dev     { & (Join-Path `$Global:MiosBin 'mios-dev.ps1')     @args }
function mios-pull    { & (Join-Path `$Global:MiosBin 'mios-pull.ps1')    @args }
function mios-update  { & (Join-Path `$Global:MiosBin 'mios-update.ps1')  @args }
function mios-config  { & (Join-Path `$Global:MiosBin 'mios-config.ps1')  @args }
function mios-code    { & (Join-Path `$Global:MiosBin 'mios-code.ps1')    @args }
function mios-mon     { & (Join-Path `$Global:MiosBin 'mios-mon.ps1')     @args }
function mios-monitor { & (Join-Path `$Global:MiosBin 'mios-monitor.ps1') @args }
function mios-ask     { & (Join-Path `$Global:MiosBin 'mios-ask.ps1')     @args }

function Set-MiosWindow {
    [CmdletBinding()]
    param([ValidateSet('portal','reading')][string]`$Mode = 'portal')
    `$_section = if (`$Mode -eq 'reading') { 'terminal.reading' } else { 'terminal' }
    # Read dims from mios.toml (host overlay > vendor SSOT > hardcoded).
    `$_cols = 80; `$_rows = 20
    if (`$Mode -eq 'reading') { `$_cols = 100; `$_rows = 50 }
    foreach (`$_t in @('C:\etc\mios\mios.toml','C:\usr\share\mios\mios.toml','C:\MiOS\usr\share\mios\mios.toml','M:\etc\mios\mios.toml','M:\usr\share\mios\mios.toml')) {
        if (-not (Test-Path -LiteralPath `$_t)) { continue }
        try {
            `$_txt  = [IO.File]::ReadAllText(`$_t, (New-Object System.Text.UTF8Encoding(`$false)))
            `$_secRx = '(?ms)^\[' + [regex]::Escape(`$_section) + '\][ \t]*\r?\n(?<body>.*?)(?=^\[[^\]]+\]|\z)'
            `$_m = [regex]::Match(`$_txt, `$_secRx)
            if (-not `$_m.Success) { continue }
            `$_body = `$_m.Groups['body'].Value
            `$_mc = [regex]::Match(`$_body, '(?m)^[ \t]*cols[ \t]*=[ \t]*(\d+)')
            `$_mr = [regex]::Match(`$_body, '(?m)^[ \t]*rows[ \t]*=[ \t]*(\d+)')
            if (`$_mc.Success) { `$_cols = [int]`$_mc.Groups[1].Value }
            if (`$_mr.Success) { `$_rows = [int]`$_mr.Groups[1].Value }
            break
        } catch {}
    }
    # Cell + chrome metrics from mios.toml [theme.font] (defaulted to
    # the Geist Mono Nerd Font 12pt baseline if the toml is unreadable
    # at this point).
    `$_cellW = 10; `$_cellH = 20; `$_chromeW = 20; `$_chromeH = 12
    foreach (`$_t in @('C:\etc\mios\mios.toml','C:\usr\share\mios\mios.toml','C:\MiOS\usr\share\mios\mios.toml','M:\etc\mios\mios.toml','M:\usr\share\mios\mios.toml')) {
        if (-not (Test-Path -LiteralPath `$_t)) { continue }
        try {
            `$_txt = [IO.File]::ReadAllText(`$_t, (New-Object System.Text.UTF8Encoding(`$false)))
            `$_m = [regex]::Match(`$_txt, '(?ms)^\[theme\.font\][ \t]*\r?\n(?<body>.*?)(?=^\[[^\]]+\]|\z)')
            if (-not `$_m.Success) { continue }
            `$_b = `$_m.Groups['body'].Value
            foreach (`$_kv in @(@('cell_w_px','_cellW'),@('cell_h_px','_cellH'),@('chrome_w_px','_chromeW'),@('chrome_h_px','_chromeH'))) {
                # Build the regex from string concat. Earlier attempt
                # used dollar-paren interpolation but the outer build-
                # mios.ps1 heredoc evaluated it at install time -- it
                # tried to look up _kv at build-time scope and crashed
                # the bootstrap. Concat avoids any subexpression form.
                `$_pat = '(?m)^[ \t]*' + `$_kv[0] + '[ \t]*=[ \t]*(\d+)'
                `$_x   = [regex]::Match(`$_b, `$_pat)
                if (`$_x.Success) { Set-Variable -Name `$_kv[1] -Value ([int]`$_x.Groups[1].Value) }
            }
            break
        } catch {}
    }
    `$_winW = `$_cols * `$_cellW + `$_chromeW
    `$_winH = `$_rows * `$_cellH + `$_chromeH

    # Win32 helpers + Cursor.Position + Screen.FromPoint for centering
    # on the monitor that currently hosts the cursor.
    try {
        Add-Type -Namespace 'MiOSResize' -Name 'W' -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern bool SetWindowPos(System.IntPtr hWnd, System.IntPtr h, int x, int y, int cx, int cy, uint flags);
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern bool IsWindowVisible(System.IntPtr hWnd);
'@ -ErrorAction SilentlyContinue
    } catch {}
    Add-Type -AssemblyName System.Windows.Forms -ErrorAction SilentlyContinue
    `$_cur  = [System.Windows.Forms.Cursor]::Position
    `$_work = [System.Windows.Forms.Screen]::FromPoint(`$_cur).WorkingArea
    `$_x = [int](`$_work.X + (`$_work.Width  - `$_winW) / 2); if (`$_x -lt `$_work.X) { `$_x = `$_work.X }
    `$_y = [int](`$_work.Y + (`$_work.Height - `$_winH) / 2); if (`$_y -lt `$_work.Y) { `$_y = `$_work.Y }

    # Resolve the WT process hosting THIS pwsh. Walk up the parent
    # chain via WMI since pwsh runs as a CHILD of WindowsTerminal.exe;
    # Get-Process -Name WindowsTerminal could return any WT window,
    # not necessarily ours.
    `$_hwnd = [IntPtr]::Zero
    try {
        `$_pid = `$PID
        for (`$_i = 0; `$_i -lt 6; `$_i++) {
            `$_proc = Get-CimInstance Win32_Process -Filter "ProcessId=`$_pid" -ErrorAction SilentlyContinue
            if (-not `$_proc) { break }
            if (`$_proc.Name -match '^WindowsTerminal') {
                `$_p = Get-Process -Id `$_proc.ProcessId -ErrorAction SilentlyContinue
                if (`$_p -and `$_p.MainWindowHandle -ne [IntPtr]::Zero) { `$_hwnd = `$_p.MainWindowHandle; break }
            }
            `$_pid = `$_proc.ParentProcessId
        }
    } catch {}
    if (`$_hwnd -eq [IntPtr]::Zero) {
        # Fallback: newest visible WT window. Acceptable for the
        # common case (one MiOS window open).
        `$_p = Get-Process -Name 'WindowsTerminal' -ErrorAction SilentlyContinue |
               Where-Object { `$_.MainWindowHandle -ne [IntPtr]::Zero -and [MiOSResize.W]::IsWindowVisible(`$_.MainWindowHandle) } |
               Sort-Object StartTime -Descending | Select-Object -First 1
        if (`$_p) { `$_hwnd = `$_p.MainWindowHandle }
    }
    if (`$_hwnd -ne [IntPtr]::Zero) {
        # 0x40 = SWP_SHOWWINDOW. No NOZORDER so window comes to front.
        [void][MiOSResize.W]::SetWindowPos(`$_hwnd, [IntPtr]::Zero, `$_x, `$_y, `$_winW, `$_winH, 0x40)
        Write-Host ("  [+] MiOS window: {0} mode ({1}x{2})" -f `$Mode, `$_cols, `$_rows) -ForegroundColor DarkGray
    } else {
        Write-Host '  [!] Could not resolve current WT window handle; resize skipped.' -ForegroundColor Yellow
    }
}

# Verb shorthands for Set-MiosWindow.
function mios-portal  { Set-MiosWindow -Mode portal }
function mios-reading { Set-MiosWindow -Mode reading }

# btop on Windows -> prefer native btop.exe (btop4win) if available;
# otherwise resize window to reading mode and run the dev VM's Linux btop via WSL (UNIFIED).
function btop {
    `$_native = (Get-Command btop.exe -CommandType Application -ErrorAction SilentlyContinue)
    if (`$_native) {
        if (-not `$env:BTOP_CONFIG_DIR) {
            foreach (`$_bDir in @('C:\MiOS\btop', 'M:\MiOS\btop', (Join-Path `$env:LOCALAPPDATA 'btop'))) {
                if (Test-Path -LiteralPath `$_bDir) { `$env:BTOP_CONFIG_DIR = `$_bDir; break }
            }
        }
        & `$_native.Source @args
        return
    }
    `$_devCandidates = @('podman-MiOS-DEV','MiOS-DEV','podman-MiOS-BUILDER','MiOS-BUILDER')
    `$_wslList = @()
    try { `$_wslList = (& wsl.exe -l -q 2>`$null) -split "``r?``n" | ForEach-Object { (`$_ -replace [char]0,'').Trim() } | Where-Object { `$_ } } catch {}
    `$_dev = `$null
    foreach (`$_c in `$_devCandidates) {
        if (`$_wslList -contains `$_c) { `$_dev = `$_c; break }
    }
    if (-not `$_dev) {
        Write-Host '  [!] No native btop.exe or MiOS-DEV WSL distro found -- cannot run btop.' -ForegroundColor Yellow
        return
    }
    Set-MiosWindow -Mode reading
    Start-Sleep -Milliseconds 200   # let WT settle the new dims
    try {
        & wsl.exe -d `$_dev --user $miosLogin -- btop @args
    } finally {
        Set-MiosWindow -Mode portal
    }
}

# Windows tmux dispatch is rendered and enforced by the native Rust SSOT launcher.
function tmux {
    `$_nativeBin = if (`$env:MIOS_NATIVE_BIN) { `$env:MIOS_NATIVE_BIN } else { `$Global:MiosBin }
    & (Join-Path `$_nativeBin 'mios-launch.exe') --tmux @args
}
$endMark
"@
    if ($existing -match [regex]::Escape($marker)) {
        $pattern  = "(?s)$([regex]::Escape($marker)).*?$([regex]::Escape($endMark))"
        $safeRepl = $dashFn -replace '\$', '$$$$'
        $existing = [regex]::Replace($existing, $pattern, $safeRepl)
    } else {
        $existing = ($existing.TrimEnd() + "`n`n" + $dashFn + "`n").TrimStart()
    }
    Set-Content -Path $profilePath -Value $existing -Encoding UTF8 -NoNewline
    Log-Ok "PowerShell profile updated with mios-* functions"

    $wtSettings = Join-Path $env:LOCALAPPDATA 'Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json'
    if (-not (Test-Path $wtSettings)) {
        $wtSettings = Join-Path $env:LOCALAPPDATA 'Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json'
    }
    $hubPathForJson = $hubPath -replace '\\', '\\'
    if (Test-Path $wtSettings) {
        try {
            $wtRaw = Get-Content $wtSettings -Raw
            $wtRaw = [regex]::Replace($wtRaw, '(?ms)/\*.*?\*/', '')
            $wtRaw = [regex]::Replace($wtRaw, '(?m)^\s*//.*$', '')
            $wtRaw = [regex]::Replace($wtRaw, ',(\s*[}\]])', '$1')
            $wtJson = $wtRaw | ConvertFrom-Json

            $miosGuid    = '{a8b5c2d3-e4f5-6789-abcd-ef0123456789}'
            $miosDevGuid = '{a8b5c2d3-e4f5-6789-abcd-ef0123456790}'
            if ($wtJson.profiles -and $wtJson.profiles.list) {
                foreach ($p in $wtJson.profiles.list) {
                    if ($p.guid -eq $miosGuid -or $p.guid -eq $miosDevGuid) {
                        # ICON ONLY -- commandline + startingDirectory
                        # owned by Get-MiOS.ps1's Pass-1 patcher.
                        if ($icoPath -and (-not $p.PSObject.Properties['icon'])) {
                            $p | Add-Member -NotePropertyName icon -NotePropertyValue $icoPath -Force
                        } elseif ($icoPath) {
                            $p.icon = $icoPath
                        }
                    }
                }
                $wtJson | ConvertTo-Json -Depth 32 | Set-Content -Path $wtSettings -Encoding UTF8
                Log-Ok "Windows Terminal MiOS + MiOS-DEV profile icons refreshed (commandline left untouched)"
            } else {
                Log-Warn "Windows Terminal MiOS profile not found (Get-MiOS.ps1 entry didn't run?) -- skipping rebind"
            }
        } catch {
            Log-Warn "Windows Terminal settings.json rebind failed: $($_.Exception.Message)"
        }
    } else {
        Log-Warn "Windows Terminal not installed (no settings.json found) -- launcher will fall back to bare pwsh"
    }

    # -- 5. Desktop primary launcher + Start Menu MiOS folder ----------
    $desktopDir = [Environment]::GetFolderPath('Desktop')
    $shell      = New-Object -ComObject WScript.Shell

    # Resolve toolchain paths once.
    $wtExe   = (Get-Command wt.exe   -ErrorAction SilentlyContinue).Source
    $pwshExe = (Get-Command pwsh.exe -ErrorAction SilentlyContinue).Source
    if (-not $pwshExe) { $pwshExe = (Get-Command powershell.exe -ErrorAction SilentlyContinue).Source }
    if (-not $pwshExe) {
        Log-Warn "pwsh.exe / powershell.exe not found -- launcher shortcuts skipped"
        return
    }


    $_stagingDrive = if ($env:MIOS_DATA_DISK_LETTER) { $env:MIOS_DATA_DISK_LETTER } else { Get-MiosTomlValue -Section 'bootstrap.host_storage' -Key 'drive_letter' -Default 'M' }

    $hubResizePrelude = "try { `$H=Get-Host; `$H.UI.RawUI.WindowSize=(New-Object Management.Automation.Host.Size 80,30) } catch {}"
    $miosLauncher = Join-Path $MiosBinDir 'mios-launch.ps1'
    $_psSrcCandidates = @(
        (Join-Path $MiosRepoDir 'src\mios-launch.ps1'),
        (Join-Path $MiosBootstrapShadow 'src\mios-launch.ps1')
    )
    $_psSrc = $null
    foreach ($_c in $_psSrcCandidates) {
        if (Test-Path -LiteralPath $_c) { $_psSrc = $_c; break }
    }
    $launcherSrc = $null
    if ($_psSrc) {
        try { $launcherSrc = [IO.File]::ReadAllText($_psSrc, (New-Object System.Text.UTF8Encoding($false))) } catch {
            Log-Warn "mios-launch.ps1 read failed at ${_psSrc}: $($_.Exception.Message)"
        }
    } else {
        Log-Warn "mios-launch.ps1 source not found in repo (probed: $($_psSrcCandidates -join ', ')) -- launcher will not be staged"
    }
    if ($launcherSrc) {
        # Substitute __MIOS_COLS__ / __MIOS_ROWS__ placeholders from mios.toml
        # [terminal].cols /.rows (SSOT) -- "Toml is the
        # total reference for all functions and calls".
        $_lnchCols = [int](Get-MiosTomlValue -Section 'terminal' -Key 'cols' -Default 80)
        $_lnchRows = [int](Get-MiosTomlValue -Section 'terminal' -Key 'rows' -Default 20)
        $_lnchCellW = [int](Get-MiosTomlValue -Section 'theme.font' -Key 'cell_w_px' -Default 10)
        $_lnchCellH = [int](Get-MiosTomlValue -Section 'theme.font' -Key 'cell_h_px' -Default 20)
        $_lnchChromeW = [int](Get-MiosTomlValue -Section 'theme.font' -Key 'chrome_w_px' -Default 20)
        $_lnchChromeH = [int](Get-MiosTomlValue -Section 'theme.font' -Key 'chrome_h_px' -Default 12)
        $_lnchScheme = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'scheme_name' -Default 'MiOS')
        $launcherSrc = $launcherSrc -replace '__MIOS_COLS__', [string]$_lnchCols
        $launcherSrc = $launcherSrc -replace '__MIOS_ROWS__', [string]$_lnchRows
        $launcherSrc = $launcherSrc -replace '__MIOS_CELL_W__', [string]$_lnchCellW
        $launcherSrc = $launcherSrc -replace '__MIOS_CELL_H__', [string]$_lnchCellH
        $launcherSrc = $launcherSrc -replace '__MIOS_CHROME_W__', [string]$_lnchChromeW
        $launcherSrc = $launcherSrc -replace '__MIOS_CHROME_H__', [string]$_lnchChromeH
        $launcherSrc = $launcherSrc -replace '__MIOS_SCHEME__', $_lnchScheme
        $launcherSrc = $launcherSrc -replace '__MIOS_DRIVE__', $_stagingDrive
        if (-not (Test-Path $MiosBinDir)) { New-Item -ItemType Directory -Path $MiosBinDir -Force | Out-Null }
        Set-Content -Path $miosLauncher -Value $launcherSrc -Encoding UTF8
        Log-Ok "MiOS native launcher staged: $miosLauncher (cols=$_lnchCols rows=$_lnchRows from mios.toml [terminal])"
    }
    # -- mios-wallpaperd (Rust native living wallpaper + gui-watch daemon, task_3425) --
    $wallpaperd_exe = Join-Path $MiosBinDir 'mios-wallpaperd.exe'
    $svcName = 'MiOS-Wallpaper-Service'
    # User installs stage their verified binary without controlling a machine service.
    $wallpaperServiceName = if ($script:IsAdmin) { $svcName } else { '' }
    $null = Install-MiosNativeWindowsArtifact -Root $MiosRepoDir -Machine $DevDistro -Binary 'mios-wallpaperd' -Destination $wallpaperd_exe -ServiceName $wallpaperServiceName
    Log-Ok "SSOT Windows wallpaper release verified and installed: $wallpaperd_exe"
    if ($script:IsAdmin) {
        if (-not (Get-Service -Name $svcName -ErrorAction SilentlyContinue)) {
            & sc.exe create $svcName binPath= "`"$wallpaperd_exe`"" start= auto displayname= 'MiOS Wallpaper Service' | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Could not register the verified MiOS wallpaper service' }
        }
        Start-Service -Name $svcName -ErrorAction Stop
    } else {
        Log-Warn 'User scope: MiOS wallpaper service setup deferred (requires elevation); verified per-user binary retained; existing machine service unchanged'
    }

    # Register MiOS-Autostart (MiOS-DEV starts at each logon and stays open: [wsl2].keep_alive).
    try { Set-MiosGuestKeepAlive -Root $MiosRepoDir } catch { Log-Warn "MiOS-DEV keep-alive: $($_.Exception.Message)" }

    # Native client setup builds the Rust Windows-subsystem launcher inside
    # MiOS-DEV before creating shortcuts. Its startup renders the runtime SSOT.
    $miosLauncherExe = Join-Path $MiosBinDir 'mios-launch.exe'
    if (-not (Test-Path -LiteralPath $miosLauncherExe)) {
        throw 'The native Rust Windows launcher was not staged by MiOS-DEV'
    }

    if ($miosLauncherExe -and (Test-Path -LiteralPath $miosLauncherExe)) {
        # Native .exe launcher with subsystem:Windows -- ZERO console
        # flash + post-launch SetWindowPos centering. Best of both worlds.
        $hubTarget = $miosLauncherExe
        $hubArgs   = "`"$($script:MiosProfileName)`" $($script:MiosAppCols) $($script:MiosAppRows) `"$($script:MiosSchemeName)`""
    } elseif ($wtExe) {
        # Fallback: wt.exe direct (no flash but no centering).
        $hubTarget = $wtExe
        $hubArgs   = "-w MiOS --size $($script:MiosAppCols),$($script:MiosAppRows) --focus new-tab --profile `"$($script:MiosProfileName)`" --colorScheme `"$($script:MiosSchemeName)`" --title MiOS"
    } else {
        $hubTarget = $pwshExe
        $hubArgs   = "-NoExit -ExecutionPolicy Bypass -Command `"& { $hubResizePrelude; & '$hubPath' }`""
    }

    $smLnk = Join-Path $StartMenuDir 'MiOS.lnk'

    $verbShortcuts = @()
    $miosLaunchPs1 = Join-Path $MiosBinDir 'mios-launch.ps1'

    $staleLnks = @(
        # Redundant-with-MiOS.lnk + typed-verb apps:
        'MiOS-DEV.lnk', 'MiOS Config.lnk',
        'MiOS Build.lnk', 'MiOS Configurator.lnk', 'MiOS Dashboard.lnk',
        'MiOS Update.lnk', 'MiOS Pull.lnk',
        # Legacy names from older revisions:
        'Build MiOS.lnk', 'MiOS Dev VM.lnk', 'MiOS Rebuild.lnk',
        'MiOS Setup.lnk', 'MiOS Terminal.lnk', 'MiOS Dev Shell.lnk',
        'MiOS Podman Shell.lnk',
        # Per-action shortcuts consolidated into canonical MiOS.lnk:
        'MiOS Agents.lnk', 'MiOS AI.lnk', 'MiOS System Monitor.lnk'
    )
    foreach ($legacy in $staleLnks) {
        foreach ($dir in @($StartMenuDir, $desktopDir)) {
            if (-not $dir) { continue }
            $stale = Join-Path $dir $legacy
            if (Test-Path $stale) {
                try { Remove-Item $stale -Force -ErrorAction SilentlyContinue; Log-Ok "Removed stale shortcut: $stale" } catch {}
            }
        }
    }

    try {
        $linuxAppsDir = Join-Path $StartMenuDir 'Linux Apps'
        if (-not (Test-Path -LiteralPath $linuxAppsDir)) {
            New-Item -ItemType Directory -Path $linuxAppsDir -Force | Out-Null
        }

        # Resolve WSL distro that actually exists (podman-prefixed or bare).
        $linuxDistro = $null
        try {
            $_wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" |
                ForEach-Object { ($_ -replace [char]0, '').Trim() } |
                Where-Object { $_ }
            foreach ($_cand in @("podman-$DevDistro", $DevDistro, "podman-$LegacyDevName", $LegacyDevName)) {
                if ($_wslList -contains $_cand) { $linuxDistro = $_cand; break }
            }
        } catch {}
        if (-not $linuxDistro) { $linuxDistro = "podman-$DevDistro" }

        $wslExe = $null
        foreach ($_c in @(
            "$env:ProgramFiles\WSL\wslg.exe",
            "$env:WINDIR\System32\wslg.exe"
        )) {
            if (Test-Path -LiteralPath $_c) { $wslExe = $_c; break }
        }
        if (-not $wslExe) {
            $wslExe = (Get-Command wsl.exe -ErrorAction SilentlyContinue).Source
            if (-not $wslExe) { $wslExe = "$env:WINDIR\System32\wsl.exe" }
        }

        $linuxAppMap = @{
            'org.gnome.Nautilus.Devel'         = 'Files'
            'org.gnome.Nautilus'               = 'Files'
            'org.gnome.Epiphany'               = 'Web'
            'app.devsuite.Ptyxis'              = 'Ptyxis'
            'com.github.tchx84.Flatseal'       = 'Flatseal'
            'com.mattjakeman.ExtensionManager' = 'Extension Manager'
            'com.vscodium.codium'              = 'VSCodium'
            'org.gnome.Software'               = 'Software'
        }

        $_fpList = @()
        try {
            $_tomlTextForFp = Resolve-MiosTomlText
            if ($_tomlTextForFp) {
                $_fpMatch = [regex]::Match($_tomlTextForFp,
                    '(?ms)^\[desktop\]\s*$.*?^\s*flatpaks\s*=\s*\[(?<arr>.*?)\]\s*$')
                if ($_fpMatch.Success) {
                    $_fpArrBody = ($_fpMatch.Groups['arr'].Value -split "`n" |
                        ForEach-Object { ($_ -replace '#.*$', '').Trim() }) -join ' '
                    $_fpList = @($_fpArrBody -split ',' |
                        ForEach-Object { $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n") } |
                        Where-Object { $_ })
                }
            }
        } catch {
            Log-Warn "Linux Apps: mios.toml [desktop].flatpaks parse failed: $($_.Exception.Message)"
        }

        $linuxShortcutsCreated = 0
        foreach ($_ref in $_fpList) {
            $_r = $_ref.Trim().Trim('"').Trim("'")
            if (-not $_r) { continue }
            if ($_r -like '#*') { continue }
            # Strip <remote>: prefix if present.
            $_appId = if ($_r -match ':') { $_r -split ':', 2 | Select-Object -Last 1 } else { $_r }
            # Skip GTK theme extensions (not launchable apps).
            if ($_appId -like 'org.gtk.Gtk*theme*') { continue }
            $_friendly = $linuxAppMap[$_appId]
            if (-not $_friendly) {
                # Fallback: last dotted segment, capitalized.
                $_last = ($_appId -split '\.')[-1]
                $_friendly = (Get-Culture).TextInfo.ToTitleCase($_last)
            }
            $_lnk = Join-Path $linuxAppsDir ("{0}.lnk" -f $_friendly)
            $_isWslg = $wslExe -match 'wslg\.exe$'
            # mios-gui dispatches through flatpak-launch, which arms the
            # SSOT Windows window-centering observer before mapping WSLg UI.
            $_args   = if ($_isWslg) {
                ("-d {0} --user {2} --cd `"~`" -- /usr/libexec/mios/mios-gui {1}" -f $linuxDistro, $_appId, $miosLogin)
            } else {
                ("-d {0} --user {2} -- /usr/libexec/mios/mios-gui {1}" -f $linuxDistro, $_appId, $miosLogin)
            }
            try {
                New-Shortcut -Path $_lnk `
                    -Target $wslExe `
                    -ArgList $_args `
                    -Desc ("MiOS Linux app: {0} ({1}) on {2}" -f $_friendly, $_appId, $linuxDistro) `
                    -Dir ([Environment]::GetFolderPath('Desktop'))
                $linuxShortcutsCreated++
            } catch {
                Log-Warn "Linux app shortcut failed for ${_appId}: $($_.Exception.Message)"
            }
        }

        # System apps that aren't flatpaks but should still appear in
        # the Linux Apps folder (control center, system monitor).
        $sysApps = @(
            @{ Name = 'Settings'; Cmd = 'gnome-control-center' }
        )
        foreach ($_sa in $sysApps) {
            $_lnk = Join-Path $linuxAppsDir ("{0}.lnk" -f $_sa.Name)
            $_isWslg = $wslExe -match 'wslg\.exe$'
            $_sysArgs = if ($_isWslg) {
                ("-d {0} --user {2} --cd `"~`" -- /usr/libexec/mios/mios-gui {1}" -f $linuxDistro, $_sa.Cmd, $miosLogin)
            } else {
                ("-d {0} --user {2} -- /usr/libexec/mios/mios-gui {1}" -f $linuxDistro, $_sa.Cmd, $miosLogin)
            }
            try {
                New-Shortcut -Path $_lnk `
                    -Target $wslExe `
                    -ArgList $_sysArgs `
                    -Desc ("MiOS Linux app: {0} ({1}) on {2}" -f $_sa.Name, $_sa.Cmd, $linuxDistro) `
                    -Dir ([Environment]::GetFolderPath('Desktop'))
                $linuxShortcutsCreated++
            } catch {}
        }

        # btop is a TUI. Run its existing Windows-side MiOS verb in the
        # centered, SSOT-themed Windows Terminal profile instead of WSLg.
        $_btopLnk = Join-Path $linuxAppsDir 'System Monitor.lnk'
        $_btopProfile = [string](Get-MiosTomlValue -Section 'theme.terminal' -Key 'profile_name' -Default 'MiOS-WIN')
        $_btopArgs = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$miosLauncher`" -Profile `"$_btopProfile`" -Verb btop"
        New-Shortcut -Path $_btopLnk -Target $pwshExe -ArgList $_btopArgs -Desc 'MiOS System Monitor (btop)' -Dir ([Environment]::GetFolderPath('Desktop'))
        $linuxShortcutsCreated++

        Log-Ok ("MiOS Linux Apps: {0} Start Menu shortcuts -> {1}" -f $linuxShortcutsCreated, $linuxAppsDir)
    } catch {
        Log-Warn "MiOS Linux Apps Start Menu seeding failed: $($_.Exception.Message)"
    }

    try {
        $servicesDir = Join-Path $StartMenuDir 'Services'
        if (-not (Test-Path -LiteralPath $servicesDir)) {
            New-Item -ItemType Directory -Path $servicesDir -Force | Out-Null
        }
        $_defaultPorts = [ordered]@{
            forge_http       = 8300
            open_webui       = 8033
            code_server      = 8800
            guacamole_web    = 8080
            ceph_dashboard   = 8444
            cockpit          = 8090
        }
        # HTTPS for Cockpit + Ceph (self-signed; click through once). All
        # logins default to the global MiOS password (mios.toml [identity].
        # default_password = "mios"). Open WebUI is the default
        # chat front-end; code-server pairs with mios-forge for an
        # in-browser dev workflow.
        $_webLinks = @(
            @{ Key='open_webui';       Name='MiOS Chat (Open WebUI)';       Scheme='http';  Path='/' }
            @{ Key='code_server';      Name='MiOS Code (code-server)';      Scheme='http';  Path='/' }
            @{ Key='cockpit';          Name='MiOS Cockpit';                 Scheme='https'; Path='/' }
            @{ Key='forge_http';       Name='MiOS Forge';                   Scheme='http';  Path='/' }
            @{ Key='searxng';          Name='MiOS Search (SearXNG)';        Scheme='http';  Path='/' }
            @{ Key='guacamole_web';    Name='MiOS Guacamole';               Scheme='http';  Path='/guacamole/' }
            @{ Key='ceph_dashboard';   Name='MiOS Ceph Dashboard';          Scheme='https'; Path='/' }
        )
        # An earlier install listed these, which are behind MiOS AI and no page of their own.
        foreach ($_old in 'MiOS Hermes API', 'MiOS LLM Light API') {
            Remove-Item -LiteralPath (Join-Path $servicesDir "$_old.url") -Force -ErrorAction SilentlyContinue
        }
        $_svcCreated = 0
        foreach ($_w in $_webLinks) {
            if ($_defaultPorts.Contains($_w.Key)) {
                $_port = [int](Get-MiosTomlValue -Section 'ports' -Key $_w.Key -Default $_defaultPorts[$_w.Key])
            } else {
                # SearXNG: the one [ports].searxng key, with no vendor literal.
                $_port = Get-MiosSsotPort -Key $_w.Key
                if (-not $_port) {
                    Log-Warn "MiOS Services: mios.toml [ports].$($_w.Key) does not resolve from any layer; no '$($_w.Name)' shortcut"
                    continue
                }
            }
            if ($_port -lt 1 -or $_port -gt 65535) { continue }
            $_url = "{0}://localhost:{1}{2}" -f $_w.Scheme, $_port, $_w.Path
            $_urlFile = Join-Path $servicesDir ("{0}.url" -f $_w.Name)
            try {
                $_lines = @(
                    '[InternetShortcut]'
                    "URL=$_url"
                    '[{000214A0-0000-0000-C000-000000000046}]'
                    'Prop3=19,2'
                )
                Set-Content -Path $_urlFile -Value $_lines -Encoding ASCII -Force
                $_svcCreated++
            } catch {
                Log-Warn "MiOS Services: $($_w.Name) shortcut failed: $($_.Exception.Message)"
            }
        }
        Log-Ok ("MiOS Services: {0} Start Menu .url shortcuts -> {1}" -f $_svcCreated, $servicesDir)
    } catch {
        Log-Warn "MiOS Services Start Menu seeding failed: $($_.Exception.Message)"
    }

    [System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell) | Out-Null

    # -- 6. Verify the dev distro is registered (or warn) --------------
    # Phase 3 ("MiOS-DEV distro") provisions the dev distro as
    # "podman-$DevDistro" (= "podman-MiOS-DEV"); the post-Phase-13
    # Rename-PodmanDevDistro pass drops that prefix to plain
    # "$DevDistro" (= "MiOS-DEV"). Probe canonical-first.
    $wslList = @()
    try { $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" | ForEach-Object { ($_ -replace [char]0, '').Trim() } | Where-Object { $_ } } catch {}
    $devCandidates = @($DevDistro, "podman-$DevDistro", $LegacyDevName, "podman-$LegacyDevName")
    $matched = $wslList | Where-Object { $devCandidates -contains $_ } | Select-Object -First 1
    if ($matched) {
        Log-Ok "$matched distro registered -- launcher ready"
    } else {
        Log-Warn "$DevDistro distro not registered yet (Phase 3 should have provisioned it). The launcher's mios-dash will show 'not registered'; rerun this script or `podman machine init` to create it."
    }

    Log-Ok "MiOS launcher binaries staged at $MiosBinDir (mios-launch.ps1 + mios-launch.exe). Shortcut creation deferred to FINAL STEP of Get-MiOS.ps1 after bootstrap completes successfully."

    $_getMiosCandidates = @(
        (Join-Path ${env:SystemDrive} 'Get-MiOS.ps1')
        (Join-Path $MiosRepoDir 'Get-MiOS.ps1')
        (Join-Path $MiosBootstrapShadow 'Get-MiOS.ps1')
        'M:\Get-MiOS.ps1'
    )
    $_getMios = $_getMiosCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($_getMios) {
        try {
            $env:MIOS_GETMIOS_FUNCTIONS_ONLY = '1'
            $_gmSrc = [System.IO.File]::ReadAllText($_getMios, [System.Text.UTF8Encoding]::new($false))
            $_gmBlock = [scriptblock]::Create($_gmSrc)
            . $_gmBlock
            Remove-Item env:\MIOS_GETMIOS_FUNCTIONS_ONLY -ErrorAction SilentlyContinue
            if (Get-Command Install-MiOSPowerShellProfile -ErrorAction SilentlyContinue) {
                Install-MiOSPowerShellProfile | Out-Null
                Log-Ok "Get-MiOS Install-MiOSPowerShellProfile re-substituted (powershell\profile.ps1 from current mios.toml)"
            } else {
                Log-Warn "Install-MiOSPowerShellProfile not defined after Get-MiOS.ps1 dot-source -- gate may have triggered too early"
            }
            if (Get-Command Install-MiOSTerminalProfile -ErrorAction SilentlyContinue) {
                Install-MiOSTerminalProfile -LinuxLogin $miosLogin | Out-Null
                Log-Ok "Get-MiOS Install-MiOSTerminalProfile re-substituted (WT settings.json from current mios.toml)"
            }
            if (Get-Command Install-MiOSTmuxProfile -ErrorAction SilentlyContinue) {
                Install-MiOSTmuxProfile | Out-Null
                Log-Ok "Get-MiOS Install-MiOSTmuxProfile re-substituted (`$env:USERPROFILE\.tmux.conf from current mios.toml)"
            }
        } catch {
            Remove-Item env:\MIOS_GETMIOS_FUNCTIONS_ONLY -ErrorAction SilentlyContinue
            Log-Warn "Get-MiOS.ps1 functions-only dot-source failed: $($_.Exception.Message). Dashboard + WT settings.json may be stale -- run 'irm $($MiosBootstrapRaw)/Get-MiOS.ps1 | iex' to refresh."
        }
    } else {
        Log-Warn "Get-MiOS.ps1 not found in any candidate path ($($_getMiosCandidates -join ', ')) -- dashboard + WT settings.json patches skipped. Run 'irm $($MiosBootstrapRaw)/Get-MiOS.ps1 | iex' to refresh."
    }
}

# =============================================================================
# MAIN -- wrapped so the window NEVER closes on error
# =============================================================================
$ExitCode = 0
# While this exists, the keep-alive (mios-wsl-keepalive.ps1) does not start the guest again: the install stops, exports and replaces it.
$_installerRunning = New-Object Threading.Mutex($false, 'Global\MiOS-Installer')
try {

Try-ResizeConsole -Cols 80 -Rows 30
$script:DashboardMode = if ($env:MIOS_DASHBOARD_MODE -eq 'interactive' -and (Test-DashboardCanRedraw)) {
    'interactive'
} else {
    'log'
}

# -- Banner -------------------------------------------------------------------
try { Clear-Host } catch {}
$bTop = [char]0x256D + (([char]0x2500).ToString() * ($script:DW - 2)) + [char]0x256E
$bBot = [char]0x2570 + (([char]0x2500).ToString() * ($script:DW - 2)) + [char]0x256F

function _BoxRow {
    param([string]$Inner)
    $maxInner = $script:DW - 4
    if ($Inner.Length -gt $maxInner) {
        $Inner = $Inner.Substring(0, $maxInner)
    }
    [char]0x2502 + " " + $Inner.PadRight($maxInner) + " " + [char]0x2502
}

$_bannerTitle    = Get-MiosTomlValue -Section 'messages.installer_banner' -Key 'title'    -Default "'MiOS' {version}  --  Unified Windows Installer"
$_bannerTaglines = @(Get-MiosTomlValue -Section 'messages.installer_banner' -Key 'taglines' -Default @(
    'Immutable Fedora AI Workstation',
    "WSL2 + Podman  $([char]0x2502)  Offline Build Pipeline"
))
$_bannerTitle = $_bannerTitle -replace '\{version\}', $MiosVersion
Write-Host $bTop -ForegroundColor Cyan
Write-Host (_BoxRow $_bannerTitle) -ForegroundColor Cyan
foreach ($_tg in $_bannerTaglines) {
    Write-Host (_BoxRow ($_tg -replace '\{version\}', $MiosVersion)) -ForegroundColor Cyan
}
Write-Host $bBot -ForegroundColor Cyan
Write-Host ""

if ($script:DashboardMode -eq 'log') {
    # Resolve linear-log mode header lines from mios.toml
    # [messages.build_pipeline] (SSOT).  Vendor fallback below
    # preserves the existing wording when no toml is reachable.
    $_llNote = Get-MiosTomlValue -Section 'messages.build_pipeline' -Key 'linear_log_note' -Default "Note: console doesn't support in-place repaint -- running in linear log mode."
    $_llHint = Get-MiosTomlValue -Section 'messages.build_pipeline' -Key 'linear_log_hint' -Default "      Phase transitions + throttled step updates print sequentially below."
    Write-Host $_llNote -ForegroundColor Yellow
    Write-Host $_llHint -ForegroundColor DarkYellow
    Write-Host ""
}

# Capture the row where the dashboard will be drawn (right after banner)
$script:DashRow = try { [Console]::CursorTop } catch { 0 }

# -- Background heartbeat (interactive mode only) -----------------------------
# Runs on a dedicated runspace so the spinner animates even when the
# main render loop is blocked on a long sub-process. Skipped in log
# mode -- without working SetCursorPosition the heartbeat would just
# stamp characters at the bottom of the buffer forever.
if ($script:DashboardMode -eq 'interactive') {
    $script:BgRs = [runspacefactory]::CreateRunspace()
    $script:BgRs.Open()
    $script:BgRs.SessionStateProxy.SetVariable('dashSync', $script:DashSync)
    $script:BgPs = [powershell]::Create()
    $script:BgPs.Runspace = $script:BgRs
    $null = $script:BgPs.AddScript({
        $chars = @('|', '/', '-', [char]92)
        $i = 0
        while ($dashSync.Running) {
            [System.Threading.Thread]::Sleep(120)
            if ($dashSync.Rendering) { continue }
            $row = $dashSync.SpinnerRow
            $col = $dashSync.SpinnerCol
            if ($row -ge 0) {
                try {
                    $prevTop = [Console]::CursorTop
                    $prevLeft = [Console]::CursorLeft
                    [Console]::SetCursorPosition($col, $row)
                    [Console]::Write($chars[$i % 4])
                    [Console]::SetCursorPosition($prevLeft, $prevTop)
                } catch {}
                $i++
            }
        }
    })
    $script:BgHandle = $script:BgPs.BeginInvoke()
}

# Re-set console size again right before the first Show-Dashboard render.
# The earlier resize (~line 70) is the LOAD-TIME resize that fixes the $DW
# computation. This second resize is defensive: if some other code in the
# load path between line 70 and here changed the window size, this restores
# it. Idempotent. Dims source from mios.toml [terminal] (script:Mios* vars).
try {
    [Console]::SetWindowSize($script:MiosCols, $script:MiosRows)
    [Console]::SetBufferSize($script:MiosCols, $script:MiosScroll)
} catch {}

# Re-call the SAME Get-MiosFrameWidth helper so post-resize $DW is
# computed by ONE function (operator: "I said Unified!!!").
$script:DW = Get-MiosFrameWidth

Show-Dashboard -Force   # draw initial (all phases pending)

# -- Phase 0 -- Hardware + Prerequisites --------------------------------------
Start-Phase 0
$HW = Get-Hardware
Write-Log "hw: CPU=$($HW.Cpus)  RAM=$($HW.RamGB)GB  Disk=$($HW.DiskGB)GB  GPU=$($HW.GpuName)"
Write-Log "hw: Base=$($HW.BaseImage)  Model=$($HW.AiModel)"
$gpuShort = $HW.GpuName -replace 'NVIDIA GeForce ','RTX ' -replace 'NVIDIA Quadro ','Quadro '
$script:HWInfo    = "Host:$($env:COMPUTERNAME)  RAM:$($HW.RamGB)GB  CPU:$($HW.Cpus)c  GPU:$gpuShort  Base:$($HW.BaseImage -replace 'ghcr.io/ublue-os/ucore-hci:','')"
$script:IdentInfo = "Base:$($HW.BaseImage -replace 'ghcr.io/ublue-os/ucore-hci:','')  Model:$($HW.AiModel)"
Show-Dashboard -Force

$preOk = $true

function Install-MiosPrereqDirect {
    param([string]$Cmd, [string]$Label)
    $_root = Join-Path $env:LOCALAPPDATA 'MiOS'
    try {
        switch ($Cmd) {
            'git' {
                # PortableGit self-extracting 7-Zip archive from git-for-windows.
                $rel = Invoke-RestMethod 'https://api.github.com/repos/git-for-windows/git/releases/latest' -Headers @{'User-Agent'='mios-bootstrap'} -ErrorAction Stop
                $asset = $rel.assets | Where-Object { $_.name -match '^PortableGit-.*-64-bit\.7z\.exe$' } | Select-Object -First 1
                if (-not $asset) { Log-Warn 'git: no PortableGit 64-bit asset in latest git-for-windows release'; return $false }
                $sfx = Join-Path $env:TEMP "PortableGit-$(Get-Random).7z.exe"
                Invoke-WebRequest $asset.browser_download_url -OutFile $sfx -UseBasicParsing -ErrorAction Stop
                $gitDir = Join-Path $_root 'PortableGit'
                if (Test-Path $gitDir) { Remove-Item $gitDir -Recurse -Force -ErrorAction SilentlyContinue }
                New-Item -ItemType Directory -Path $gitDir -Force | Out-Null
                & $sfx "-o$gitDir" -y | Out-Null   # 7-Zip SFX: silent extract to -o<dir>
                Remove-Item $sfx -Force -ErrorAction SilentlyContinue
                $gitCmd = Join-Path $gitDir 'cmd'
                if (Test-Path (Join-Path $gitCmd 'git.exe')) {
                    $_u = [Environment]::GetEnvironmentVariable('Path','User')
                    if (-not (($_u -split ';') | Where-Object { $_ -ieq $gitCmd })) {
                        [Environment]::SetEnvironmentVariable('Path', "$_u;$gitCmd", 'User')
                    }
                    $env:PATH = "$env:PATH;$gitCmd"
                    return $true
                }
                return $false
            }
            'wsl' {
                # `wsl --install` ships with Windows 10 2004+/11 -- no download
                # needed; needs admin + likely a reboot before wsl.exe surfaces.
                & wsl.exe --install --no-distribution 2>&1 | ForEach-Object { Write-Log "wsl-install: $_" }
                return ($LASTEXITCODE -eq 0)
            }
            'podman' {
                # No direct Podman download here. The only trusted Podman source is the pinned MSI in [bootstrap.prereqs]
                # (podman_cli_msi_url/_sha256/_signer), which the installer's elevated preparation (Get-MiOS.ps1
                # Install-MiosPodmanClient) runs only after its sha256, Valid Authenticode signature and signer match.
                # An unpinned "latest" setup.exe would bypass that policy, so refuse with the remedy instead.
                $msiUrl = [string](Get-MiosTomlValue -Section 'bootstrap.prereqs' -Key 'podman_cli_msi_url' -Default '')
                $msiSha = [string](Get-MiosTomlValue -Section 'bootstrap.prereqs' -Key 'podman_cli_msi_sha256' -Default '')
                Log-Fail ("Podman: no unverified direct download is attempted. The only trusted Podman is the pinned MSI " +
                    "[bootstrap.prereqs] podman_cli_msi_url '$msiUrl' (sha256 '$msiSha', Authenticode signer podman_cli_msi_signer). " +
                    "Remedy: re-run the MiOS installer (Get-MiOS.ps1) and approve its UAC prompt; its elevated preparation verifies " +
                    "and installs that MSI. Nothing was downloaded or installed.")
                return $false
            }
        }
    } catch { Log-Warn ("{0} direct-install failed: {1}" -f $Label, $_.Exception.Message) }
    return $false
}

$_prereqs = @(
    @{ Cmd = 'git';    Pkg = (Get-MiosTomlValue -Section 'bootstrap.prereqs' -Key 'git_pkg'    -Default 'Git.Git');                 Label = 'Git';    Required = $true  }
    @{ Cmd = 'wsl';    Pkg = (Get-MiosTomlValue -Section 'bootstrap.prereqs' -Key 'wsl_pkg'    -Default 'Microsoft.WSL');           Label = 'WSL2';   Required = $true  }
    @{ Cmd = 'podman'; Pkg = (Get-MiosTomlValue -Section 'bootstrap.prereqs' -Key 'podman_pkg' -Default 'RedHat.Podman-Desktop');   Label = 'Podman'; Required = $true  }
)
foreach ($_pq in $_prereqs) {
    if (Get-Command $_pq.Cmd -EA SilentlyContinue) {
        $_ver = ''
        try {
            switch ($_pq.Cmd) {
                'git'    { $_ver = ((& git --version 2>&1) -replace 'git version ','') }
                'wsl'    { $_ver = 'available' }
                'podman' { $_ver = ((& podman --version 2>&1) -replace 'podman version ','') }
            }
        } catch {}
        Log-Ok ("{0} {1}" -f $_pq.Label, $_ver)
        continue
    }
    $_done = $false
    # 1) winget -- OPTIONAL accelerator, only if present.
    if (Get-Command winget -EA SilentlyContinue) {
        Log-Ok ("{0} not found -- winget installing {1}..." -f $_pq.Label, $_pq.Pkg)
        & winget install --id $_pq.Pkg --silent --accept-package-agreements --accept-source-agreements --source winget 2>&1 |
            ForEach-Object { Write-Log ("winget[{0}]: {1}" -f $_pq.Cmd, $_) }
        $_rc = $LASTEXITCODE
        try {
            $_machPath = [System.Environment]::GetEnvironmentVariable('PATH','Machine')
            $_userPath = [System.Environment]::GetEnvironmentVariable('PATH','User')
            $env:PATH  = (@($_machPath, $_userPath) | Where-Object { $_ }) -join ';'
        } catch {}
        if (Get-Command $_pq.Cmd -EA SilentlyContinue) {
            Log-Ok ("{0} installed via winget" -f $_pq.Label); $_done = $true
        } elseif ($_pq.Cmd -eq 'wsl' -and $_rc -eq 0) {
            Log-Warn ("{0} installed via winget -- a reboot may be required for wsl.exe to surface" -f $_pq.Label); $_done = $true
            $script:WslJustInstalled = $true   # install-robustness: WSL2 substrate not live until reboot
        }
    }
    # 2) NO-LOCAL-DEPS direct install -- winget absent OR failed.
    if (-not $_done) {
        Log-Ok ("{0}: installing via direct download (no winget dependency)..." -f $_pq.Label)
        if (Install-MiosPrereqDirect -Cmd $_pq.Cmd -Label $_pq.Label) {
            if ($_pq.Cmd -eq 'wsl') {
                Log-Warn ("{0} installed direct -- a reboot may be required for wsl.exe to surface" -f $_pq.Label)
                $script:WslJustInstalled = $true   # install-robustness: reboot before WSL2 substrate is live
            } else {
                Log-Ok ("{0} installed direct" -f $_pq.Label)
            }
            $_done = $true
        }
    }
    if (-not $_done) {
        Log-Fail ("{0} could not be installed (winget + direct both unavailable/failed) -- bootstrap needs {1}" -f $_pq.Label, $_pq.Cmd)
        if ($_pq.Required) { $preOk = $false }
    }
}

# Install-robustness (B3): if WSL2 was JUST installed this run, the
# WSL2 substrate (and thus `podman machine init` in Phase 3) is NOT live until
# Windows reboots. Falling through to Phase 1/3 here dies with a cryptic podman
# error. HALT cleanly with an actionable, idempotent-re-run banner instead.
if ($script:WslJustInstalled) {
    End-Phase 0 -Fail
    Log-Fail "WSL2 was just installed -- Windows MUST reboot before the WSL2 substrate (podman machine) is live."
    Log-Fail "  -> Reboot Windows, then re-run the MiOS bootstrap (it is idempotent and resumes from here)."
    throw "Reboot required after WSL2 install -- reboot Windows, then re-run the bootstrap."
}

# Install-robustness (B2): hardware-virtualization preflight. WSL2 +
# `podman machine init` cannot start without VT-x/AMD-V (SVM) enabled in BIOS/
# UEFI; without this check Phase 3 dies with a cryptic HCS 0x80370102 / "not in
# running state after 90s". Probe firmware + hypervisor presence and fail CLEANLY
# with remediation. (Best-effort: a CIM query failure must not block a capable box.)
try {
    $_virtFw = $true; $_hyperv = $true
    try { $_virtFw = [bool](Get-CimInstance Win32_Processor -EA Stop | Select-Object -First 1 -Expand VirtualizationFirmwareEnabled) } catch {}
    try { $_hyperv = [bool](Get-CimInstance Win32_ComputerSystem -EA Stop).HypervisorPresent } catch {}
    if (-not $_virtFw -and -not $_hyperv) {
        Log-Fail "Hardware virtualization is DISABLED -- WSL2 + podman machine cannot start."
        Log-Fail "  -> Enable Intel VT-x / AMD-V (SVM) in BIOS/UEFI, then re-run the bootstrap."
        $preOk = $false
    }
} catch {}

if (-not $preOk) { End-Phase 0 -Fail; throw "Prerequisites missing -- see log: $LogFile" }

# Pre-flight: scrub misplaced /etc/wsl.conf keys from .wslconfig's [wsl2]
# section BEFORE Phase 3 (podman machine init) talks to wsl.exe. A stale
# `systemd=true` here would otherwise crash Phase 3 with the FATAL
# "wsl: Unknown key 'wsl2.systemd' in <path>" surfaced as the last
# captured stderr line of the podman pipeline.
Repair-WslConfig

End-Phase 0

function Invoke-GitFetchWithRetry {
    param(
        [string]$RepoPath,
        [string]$Ref
    )
    $exitCode = 1
    Push-Location $RepoPath
    try {
        for ($retry = 1; $retry -le 3; $retry++) {
            $exitCode = Invoke-NativeQuiet { git fetch --depth=1 origin $Ref }
            if ($exitCode -eq 0) { return 0 }
            # Fallback to full fetch if depth=1 fails (e.g. on commit SHAs or tags)
            $exitCode = Invoke-NativeQuiet { git fetch origin $Ref }
            if ($exitCode -eq 0) { return 0 }

            if ($retry -lt 3) {
                Log-Warn "git fetch failed for ref $Ref (exit $exitCode). Retrying in 5 seconds ($retry/3)..."
                Start-Sleep -Seconds 5
            }
        }
    } finally {
        Pop-Location
    }
    return $exitCode
}

function Update-MiosCheckout([string]$RepoPath, [string]$Ref) {
    # Only tracked changes are local contributions. The mios-bootstrap overlay below copies untracked files into the
    # mios.git work tree on every run; counting them deferred every later update forever. A fast-forward that would
    # overwrite an untracked file still refuses (merge --ff-only), so nothing untracked is ever lost.
    $changes = @(& git -C $RepoPath status --porcelain --untracked-files=no)
    if ($LASTEXITCODE -ne 0) { throw "Cannot inspect checkout $RepoPath; refusing to update it." }
    if ($changes.Count) {
        Log-Warn "Preserving local contributions at $RepoPath; remote update deferred."
        return
    }
    $fetchExit = Invoke-GitFetchWithRetry -RepoPath $RepoPath -Ref $Ref
    if ($fetchExit -ne 0) { throw "Cannot fetch $Ref at $RepoPath (exit $fetchExit)" }
    # The fetch is depth 1, so in a shallow checkout HEAD and FETCH_HEAD are separate shallow roots and a fast-forward
    # refuses them as "unrelated histories". Deepen until HEAD is reachable from FETCH_HEAD; a HEAD that never becomes
    # reachable is a local commit, and it stays preserved.
    $deepened = 0
    foreach ($depth in @(8, 64, 512)) {
        & git -C $RepoPath merge-base --is-ancestor HEAD FETCH_HEAD 2>$null
        if ($LASTEXITCODE -eq 0) { break }
        if ((& git -C $RepoPath rev-parse --is-shallow-repository 2>$null) -ne 'true') { break }
        & git -C $RepoPath fetch -q "--deepen=$depth" origin $Ref 2>&1 | ForEach-Object { Write-Log "git-update: $_" }
        if ($LASTEXITCODE -ne 0) { throw "Cannot deepen $RepoPath to find HEAD in $Ref (exit $LASTEXITCODE)" }
        $deepened = $depth
    }
    & git -C $RepoPath merge-base --is-ancestor HEAD FETCH_HEAD 2>$null
    if ($LASTEXITCODE -ne 0) { throw "Cannot fast-forward $RepoPath to ${Ref}: HEAD is not in its history; local commits are preserved." }
    if ($deepened) { Write-Log "git-update: deepened to $deepened; HEAD is an ancestor of $Ref" }
    & git -C $RepoPath merge --ff-only FETCH_HEAD | ForEach-Object { Write-Log "git-update: $_" }
    if ($LASTEXITCODE -ne 0) { throw "Cannot fast-forward $RepoPath to $Ref; local commits and untracked files are preserved." }
}

function Publish-MiosEntryScripts([string]$ShadowDir, [string]$BinDir) {
    # Entry scripts come from the mios-bootstrap shadow checkout, the published bytes. The mios.git work tree also tracks
    # older root copies of Get-MiOS.ps1 and build-mios.ps1 that the missing-files-only overlay never refreshes, so it is
    # never the source. Each staged copy must hash equal to its shadow source.
    foreach ($script in @('Get-MiOS.ps1', 'build-mios.ps1', 'build-mios.sh', 'bootstrap.ps1', 'bootstrap.sh')) {
        $srcFile = Join-Path $ShadowDir $script
        if (-not (Test-Path -LiteralPath $srcFile -PathType Leaf)) { continue }
        $destFile = Join-Path $BinDir $script
        Copy-Item -LiteralPath $srcFile -Destination $destFile -Force
        $want = (Get-FileHash -LiteralPath $srcFile -Algorithm SHA256).Hash
        $have = (Get-FileHash -LiteralPath $destFile -Algorithm SHA256).Hash
        if ($have -ne $want) { throw "Staged $destFile (sha256 $have) does not match the mios-bootstrap shadow $srcFile (sha256 $want)." }
    }
}

# -- Phase 1 -- Detecting existing build environment --------------------------
Start-Phase 1
Start-MiosBuildMonitor
$activeDistro = Find-ActiveDistro

if ($activeDistro) {
    Log-Ok "MiOS repo found in $activeDistro"
}

# mios.git is overlaid AT $MiosRepoDir root (M:\). Per.
if ($SourceRoot) {
    $script:MiosRepoDir = (Resolve-Path -LiteralPath $SourceRoot -ErrorAction Stop).Path
    $MiosRepoDir = $script:MiosRepoDir
}
$miosRepo = $MiosRepoDir
    if (Test-Path (Join-Path $MiosRepoDir ".git")) {
        if (-not $SourceRoot) { Update-MiosCheckout -RepoPath $MiosRepoDir -Ref $MiosRef }
    } else {
        Set-Step (Get-MiosTomlValue -Section 'messages.steps' -Key 'mios_git_init' -Default "Initializing mios.git as the $MiosRepoDir working tree")
        & git config --global --add safe.directory '*' 2>&1 | ForEach-Object { Write-Log "git-safe-dir: $_" }
        & git config --global --add safe.directory $MiosRepoDir 2>&1 | ForEach-Object { Write-Log "git-safe-dir: $_" }
        Push-Location $MiosRepoDir
        try {
            $null = Invoke-NativeQuiet { git init -q }
            $null = Invoke-NativeQuiet { git config --unset core.worktree }
            $null = Invoke-NativeQuiet { git remote add origin $MiosRepoUrl }

            $fetchExit = Invoke-GitFetchWithRetry -RepoPath $MiosRepoDir -Ref $MiosRef
            if ($fetchExit -ne 0) {
                throw "mios.git: git fetch from $MiosRepoUrl failed (exit $fetchExit) at $MiosRepoDir"
            }
            $null = Invoke-NativeQuiet { git checkout --detach FETCH_HEAD }
            if ($MiosRef -match '^[0-9a-fA-F]{7,40}$') {
                $null = Invoke-NativeQuiet { git checkout -q FETCH_HEAD }
            } else {
                $null = Invoke-NativeQuiet { git branch $MiosRef FETCH_HEAD }
                $null = Invoke-NativeQuiet { git checkout -q $MiosRef }
            }
        } finally { Pop-Location }
    }
    Push-Location $MiosRepoDir
    try {
        $existingWt = & git config --get core.worktree 2>$null
        if ($existingWt -and ($existingWt -match '^[A-Za-z]:[\/]')) {
            Log-Warn "Scrubbing stale Windows-shaped core.worktree '$existingWt' from $MiosRepoDir\.git\config"
            $null = Invoke-NativeQuiet { git config --unset core.worktree }
        }
    } finally { Pop-Location }
    Log-Ok (Get-MiosTomlValue -Section 'messages.steps' -Key 'mios_git_overlaid' -Default "mios.git overlaid at $MiosRepoDir")

    # -- Step 2: mios-bootstrap.git in shadow checkout, files overlaid ------
    if (Test-Path (Join-Path $MiosBootstrapShadow ".git")) {
        Update-MiosCheckout -RepoPath $MiosBootstrapShadow -Ref $MiosBootstrapRef
    } else {
        if (-not (Test-Path $MiosBootstrapShadow)) {
            New-Item -ItemType Directory -Path $MiosBootstrapShadow -Force | Out-Null
        }
        Set-Step (Get-MiosTomlValue -Section 'messages.steps' -Key 'mios_bootstrap_clone' -Default "Cloning mios-bootstrap.git -> shadow $MiosBootstrapShadow")
        Push-Location $MiosBootstrapShadow
        try {
            $null = Invoke-NativeQuiet { git init -q }
            $null = Invoke-NativeQuiet { git remote add origin $MiosBootstrapUrl }
            $fetchExit = Invoke-GitFetchWithRetry -RepoPath $MiosBootstrapShadow -Ref $MiosBootstrapRef
            if ($fetchExit -ne 0) {
                throw "mios-bootstrap.git: git fetch from $MiosBootstrapUrl failed (exit $fetchExit) at $MiosBootstrapShadow"
            }
            $null = Invoke-NativeQuiet { git checkout --detach FETCH_HEAD }
            if ($MiosBootstrapRef -match '^[0-9a-fA-F]{7,40}$') {
                $null = Invoke-NativeQuiet { git checkout -q FETCH_HEAD }
            } else {
                $null = Invoke-NativeQuiet { git branch $MiosBootstrapRef FETCH_HEAD }
                $null = Invoke-NativeQuiet { git checkout -q $MiosBootstrapRef }
            }
        } finally { Pop-Location }
    }

    Set-Step (Get-MiosTomlValue -Section 'messages.steps' -Key 'mios_bootstrap_overlay' -Default "Overlaying mios-bootstrap files onto $MiosRepoDir")
    $robocopyExit = Invoke-NativeQuiet {
        robocopy $MiosBootstrapShadow $MiosRepoDir `
            /E /XC /XN /XO /XD .git /XF mios.toml /NJH /NJS /NFL /NDL /NP
    }
    if ($robocopyExit -ge 8) {
        throw "mios-bootstrap overlay failed: robocopy exit $robocopyExit"
    }
    Log-Ok "mios-bootstrap files overlaid at $MiosRepoDir (shadow at $MiosBootstrapShadow)"

    if (-not (Test-Path $MiosInstallDir)) { New-Item -ItemType Directory -Path $MiosInstallDir -Force | Out-Null }
    if (-not (Test-Path $MiosBinDir)) { New-Item -ItemType Directory -Path $MiosBinDir -Force | Out-Null }

    # Drop a VERSION marker at the Windows install dir so external tools
    # (and the uninstaller) can identify the installed release without
    # a git query.
    Set-Content -Path (Join-Path $MiosInstallDir "VERSION") -Value $MiosVersion -Encoding ASCII -Force

    # Stage entry-point scripts under $MiosBinDir for Start Menu shortcuts /
    # PATH integration that target a stable non-git location, from the
    # mios-bootstrap shadow (never the mios.git work tree's stale root copies).
    Publish-MiosEntryScripts -ShadowDir $MiosBootstrapShadow -BinDir $MiosBinDir
    Log-Ok (Get-MiosTomlValue -Section 'messages.steps' -Key 'entry_scripts_staged' -Default "Entry scripts staged at $MiosBinDir")
    End-Phase 2

    # -- Phase 3 -- MiOS-DEV distro (formerly MiOS-BUILDER) -------------------
    Start-Phase 3

    $devVmTomlCands = @(
        'M:\etc\mios\mios.toml',
        (Join-Path $script:MiosRepoDir 'usr\share\mios\mios.toml'),
        'M:\usr\share\mios\mios.toml'
    )
    # Preflight, before the machine is touched: the realize stage renders with the native catalog's renderer.
    if (Test-MiosDevOverlayFullDisabled $devVmTomlCands) {
        Log-Fail "[bootstrap].dev_overlay_full=false: the native catalog needs the Rust toolchain from the full dev overlay ([packages.build-toolchain]); MiOS-DEV was not changed"
        throw "[bootstrap].dev_overlay_full=false leaves no Rust toolchain for the native catalog; set it to true and re-run"
    }

    try { Set-MiosWslConfig -RamGB $HW.RamGB -Cpus $HW.Cpus -Force } catch { Log-Warn "Set-MiosWslConfig (pre-Phase-3): $($_.Exception.Message)" }
    $script:ResolvedBuilderDistribution = Ensure-MiosBuilder -Machine $BuilderDistro -Hardware $HW
    Log-Ok "Using preserved MiOS builder $script:ResolvedBuilderDistribution"

    Invoke-MiosQuadletOverlay -Stage checkout

    $_wslDistroForTerm = $script:ResolvedBuilderDistribution
    Set-Step "Layering MiOS build essentials onto $_wslDistroForTerm..."
    $miosEssentials  = ''
    $essentialsSource = ''
    foreach ($p in $devVmTomlCands) {
        if (-not (Test-Path -LiteralPath $p)) { continue }
        try {
            $tomlText = [IO.File]::ReadAllText($p, (New-Object System.Text.UTF8Encoding($false)))
            $rx = '(?ms)^\[packages\.dev_vm_essentials\]\s*$.*?^\s*pkgs\s*=\s*\[(?<list>.*?)\]\s*$'
            $m  = [regex]::Match($tomlText, $rx)
            if ($m.Success) {
                # Strip TOML inline comments per line FIRST, then split.
                # PS regex without (?m) makes `$` match end-of-string, which
                # would let `# comment` text bleed across newlines into the
                # next package entry.
                $stripped = ($m.Groups['list'].Value -split "`n" |
                             ForEach-Object { ($_ -replace '#.*$', '').Trim() }) -join ' '
                $pkgs = @(
                    $stripped -split ',' |
                    ForEach-Object {
                        $s = $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n")
                        if ($s) { $s }
                    }
                )
                if ($pkgs.Count -gt 0) {
                    $miosEssentials  = ($pkgs -join ' ')
                    $essentialsSource = $p
                    Log-Ok "Sourced $($pkgs.Count) dev-VM essentials from $p [packages.dev_vm_essentials]"
                    break
                }
            }
        } catch {
            Log-Warn "Failed to parse $p for [packages.dev_vm_essentials]: $($_.Exception.Message)"
        }
    }
    if (-not $miosEssentials) {
        $miosEssentials = 'mkpasswd whois openssl python3-passlib bootc git iptables nftables fastfetch oh-my-posh python3-rich python3-textual python3-psutil bash-completion'
        Log-Warn "Using fallback dev-VM essentials list (mios.toml [packages.dev_vm_essentials] not found / unparseable)"
    }
    $essentialsRc = -1
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "dnf install -y --quiet $miosEssentials" 2>&1 |
            ForEach-Object { Write-Log "mios-essentials: $_" }
        $script:_essentialsRc = $LASTEXITCODE
    }
    $checkPkgs = ($miosEssentials -split ' ' | Where-Object { $_ } | ForEach-Object { $_ })
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        $rpmCmd = "rpm -q --whatprovides $($checkPkgs -join ' ') 2>&1; echo '---'; rpm -q $($checkPkgs -join ' ') 2>&1"
        $script:_rpmCheck = (& wsl.exe -d $_wslDistroForTerm --user root -- bash -c $rpmCmd 2>&1) -join "`n"
    }
    # Count how many of our requested packages have a verified provider on the
    # system. `rpm -q --whatprovides foo` prints lines like "foo-1.2-3.fc44.x86_64"
    # for installed providers, "no package provides foo" for missing.
    $missing = @()
    foreach ($p in $checkPkgs) {
        if ($script:_rpmCheck -notmatch [regex]::Escape("provides $p")) {
            # whatprovides returned a real package; only flag if BOTH queries
            # come up empty.
            if ($script:_rpmCheck -match "package $([regex]::Escape($p)) is not installed" -and
                $script:_rpmCheck -match "no package provides $([regex]::Escape($p))") {
                $missing += $p
            }
        }
    }
    if ($missing.Count -eq 0) {
        Log-Ok "MiOS build essentials layered onto $_wslDistroForTerm ($($checkPkgs.Count) packages verified)"
    } else {
        Log-Warn "MiOS build essentials partial: missing [$($missing -join ', ')] -- driver may fail when it tries to use those"
    }

    $_doFull = $true
    if ($_devOverlayTomlText -or ($miosEssentials -and (Test-Path -LiteralPath ($devVmTomlCands | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1)))) {
        try {
            $_topPath = $devVmTomlCands | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
            if ($_topPath) {
                $_topToml = [IO.File]::ReadAllText($_topPath, (New-Object System.Text.UTF8Encoding($false)))
                $_bsM = [regex]::Match($_topToml, '(?ms)^\[bootstrap\]\s*$.*?^\s*dev_overlay_full\s*=\s*(?<v>true|false)\s*$')
                if ($_bsM.Success -and $_bsM.Groups['v'].Value -eq 'false') { $_doFull = $false }
            }
        } catch {}
    }
    if (-not $_doFull) {
        Log-Ok "[packages.dev_overlay] full layer SKIPPED ([bootstrap].dev_overlay_full=false)"
    } else {
        $_devOverlayTomlText2 = $null
        foreach ($p in $devVmTomlCands) {
            if (-not (Test-Path -LiteralPath $p)) { continue }
            try { $_devOverlayTomlText2 = [IO.File]::ReadAllText($p, (New-Object System.Text.UTF8Encoding($false))); break } catch {}
        }
        if ($_devOverlayTomlText2) {
            # Pull section list from [packages.dev_overlay].sections
            $_doSec = [regex]::Match($_devOverlayTomlText2, '(?ms)^\[packages\.dev_overlay\]\s*$.*?^\s*sections\s*=\s*\[(?<arr>.*?)\]\s*$')
            $_allOverlayPkgs = @()
            $_secList = @()
            if ($_doSec.Success) {
                $_secStripped = ($_doSec.Groups['arr'].Value -split "`n" |
                                ForEach-Object { ($_ -replace '#.*$', '').Trim() }) -join ' '
                $_secList = @($_secStripped -split ',' | ForEach-Object { $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n") } | Where-Object { $_ })
                Log-Ok "[packages.dev_overlay].sections -> $($_secList -join ', ')"
                # Enable repos FIRST so packages from rpmfusion / fedora-workstation
                # resolve. Insert the repos section if it's not already first.
                if ($_secList -notcontains 'repos') { $_secList = @('repos') + $_secList }
                foreach ($_sec in $_secList) {
                    $_rxSec = '(?ms)^\[packages\.' + [regex]::Escape($_sec) + '\]\s*$.*?^\s*pkgs\s*=\s*\[(?<list>.*?)\]\s*$'
                    $_secM  = [regex]::Match($_devOverlayTomlText2, $_rxSec)
                    if (-not $_secM.Success) { continue }
                    $_stripped = ($_secM.Groups['list'].Value -split "`n" |
                                  ForEach-Object { ($_ -replace '#.*$', '').Trim() }) -join ' '
                    $_secPkgs = @($_stripped -split ',' | ForEach-Object { $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n") } | Where-Object { $_ })
                    if ($_secPkgs.Count -gt 0) {
                        $_allOverlayPkgs += $_secPkgs
                    }
                }
            }
            $_allOverlayPkgs = @($_allOverlayPkgs | Select-Object -Unique)
            if ($_allOverlayPkgs.Count -gt 0) {
                Log-Ok "Layering $($_allOverlayPkgs.Count) packages from [packages.dev_overlay].sections (full MiOS OCI parity, est. 20-40 min)..."
                # Chunk to keep wsl.exe argv under Windows' command-line cap.
                $_chunkSize = 60
                $_chunkN = 0
                $_chunkTotal = [math]::Ceiling($_allOverlayPkgs.Count / $_chunkSize)
                for ($i = 0; $i -lt $_allOverlayPkgs.Count; $i += $_chunkSize) {
                    $_chunkN++
                    $_endIdx = [math]::Min($i + $_chunkSize - 1, $_allOverlayPkgs.Count - 1)
                    $_chunk = $_allOverlayPkgs[$i..$_endIdx]
                    Set-Step ("[overlay] dnf chunk {0}/{1} ({2} pkgs)..." -f $_chunkN, $_chunkTotal, $_chunk.Count)
                    & {
                        $ErrorActionPreference = 'Continue'
                        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                            $PSNativeCommandUseErrorActionPreference = $false
                        }
                        & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "dnf install -y --skip-unavailable --skip-broken --quiet $($_chunk -join ' ')" 2>&1 |
                            ForEach-Object { Write-Log "mios-overlay: $_" }
                    }
                }
                Log-Ok "[packages.dev_overlay] full layer complete ($($_allOverlayPkgs.Count) requested)"
            }
            # Flatpaks from [desktop].flatpaks
            $_fpSec = [regex]::Match($_devOverlayTomlText2, '(?ms)^\[desktop\]\s*$.*?^\s*flatpaks\s*=\s*\[(?<arr>.*?)\]\s*$')
            if ($_fpSec.Success) {
                $_fpStripped = ($_fpSec.Groups['arr'].Value -split "`n" |
                                ForEach-Object { ($_ -replace '#.*$', '').Trim() }) -join ' '
                $_flatpaks = @($_fpStripped -split ',' | ForEach-Object { $_.Trim().Trim('"', "'", ' ', "`t", "`r", "`n") } | Where-Object { $_ })
                if ($_flatpaks.Count -gt 0) {
                    Log-Ok "Installing $($_flatpaks.Count) flatpak refs from [desktop].flatpaks..."
                    # Add flathub remote first (idempotent).
                    & {
                        $ErrorActionPreference = 'Continue'
                        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                            $PSNativeCommandUseErrorActionPreference = $false
                        }
                        & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "command -v flatpak >/dev/null 2>&1 && flatpak remote-add --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo 2>&1 || echo 'flatpak not installed -- skipping flathub remote'" 2>&1 |
                            ForEach-Object { Write-Log "mios-flatpak: $_" }
                    }
                    $_flatpakInstalled = $false
                    & {
                        $ErrorActionPreference = 'Continue'
                        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                            $PSNativeCommandUseErrorActionPreference = $false
                        }
                        $_probe = & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "command -v flatpak >/dev/null 2>&1 && echo OK || echo MISS" 2>&1
                        if ($_probe -match 'OK') { $script:_flatpakInstalledRef = $true }
                    }
                    if (-not $script:_flatpakInstalledRef) {
                        Log-Warn "flatpak binary not present in $_wslDistroForTerm -- all $($_flatpaks.Count) [desktop].flatpaks deferred to bootc-switch (full MiOS OCI image has flatpak baked in)"
                    } else {
                        & {
                            $ErrorActionPreference = 'Continue'
                            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                                $PSNativeCommandUseErrorActionPreference = $false
                            }
                            & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "command -v dbus-launch >/dev/null 2>&1 || dnf install -y --quiet dbus-x11 xorg-x11-xauth 2>&1 | tail -5" 2>&1 |
                                ForEach-Object { Write-Log "mios-flatpak-dbus-prereq: $_" }
                        }
                        & {
                            $ErrorActionPreference = 'Continue'
                            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                                $PSNativeCommandUseErrorActionPreference = $false
                            }
                            '' | & wsl.exe -d $_wslDistroForTerm --user root --exec env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 dbus-run-session -- flatpak update --system --appstream flathub 2>&1 |
                                ForEach-Object { Write-Log "mios-flatpak-runtime: $_" }
                        }
                        # Ensure ALL configured remotes are added before the
                        # install loop runs (flathub is added separately
                        # elsewhere; fedora + gnome-nightly land here so
                        # entries with "fedora:" / "gnome-nightly:" prefixes
                        # in [desktop].flatpaks can install).
                        & {
                            $ErrorActionPreference = 'Continue'
                            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                                $PSNativeCommandUseErrorActionPreference = $false
                            }
                            # build-mios.ps1 is a CRLF file, so a multi-line `bash -c "..."` string
                            # carries \r on every line -> wsl bash chokes "$'\r': command not found".
                            # Strip CR before handing it to bash.
                            $_remotesScript = ("
                                sudo flatpak remote-add --system --if-not-exists flathub-beta https://flathub.org/beta-repo/flathub-beta.flatpakrepo 2>/dev/null || true
                                sudo flatpak remote-add --system --if-not-exists fedora oci+https://registry.fedoraproject.org 2>/dev/null || true
                                sudo flatpak remote-add --system --if-not-exists gnome-nightly https://nightly.gnome.org/gnome-nightly.flatpakrepo 2>/dev/null || true
                                sudo dnf config-manager setopt updates-testing.enabled=1 2>/dev/null || true
                                echo '[appstream] updating flathub-beta'
                                sudo env FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 flatpak update --system --appstream flathub-beta 2>&1 || echo '[appstream] WARN: flathub-beta update failed'
                                echo '[appstream] updating fedora'
                                sudo env FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 flatpak update --system --appstream fedora 2>&1 || echo '[appstream] WARN: fedora update failed'
                                echo '[appstream] updating gnome-nightly'
                                sudo env FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 flatpak update --system --appstream gnome-nightly 2>&1 || echo '[appstream] WARN: gnome-nightly update failed'
                            ") -replace "`r", ""
                            & wsl.exe -d $_wslDistroForTerm --user root -- bash -c $_remotesScript 2>&1 | ForEach-Object { Write-Log "mios-flatpak-remotes: $_" }
                        }
                        $_fpOk = 0; $_fpFail = 0
                        foreach ($_fpEntry in $_flatpaks) {
                            if ($_fpEntry -match '^([a-zA-Z0-9_-]+):(.+)$') {
                                $_fpRemote = $matches[1]
                                $_fp       = $matches[2]
                            } else {
                                $_fpRemote = 'flathub'
                                $_fp       = $_fpEntry
                            }
                            Set-Step ("[overlay] flatpak install {0}:{1}..." -f $_fpRemote, $_fp)
                            & {
                                $ErrorActionPreference = 'Continue'
                                if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                                    $PSNativeCommandUseErrorActionPreference = $false
                                }
                                # --noninteractive selects Flatpak's quiet transaction and
                                # suppresses progress. --assumeyes plus closed stdin keeps
                                # automation unattended; plain output emits progress lines.
                                # Root must not inherit WSLg's uid-1000 runtime/session bus.
                                '' | & wsl.exe -d $_wslDistroForTerm --user root --exec env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 dbus-run-session -- flatpak install --system --assumeyes --or-update $_fpRemote $_fp 2>&1 |
                                    ForEach-Object { Write-Log "mios-flatpak: $_" }
                                $script:_fpLastRc = $LASTEXITCODE
                            }
                            if ($script:_fpLastRc -eq 0) {
                                Log-Ok "[overlay] flatpak install OK: $_fpRemote/$_fp"
                                $_fpOk++
                            } else {
                                $_fpRetryLog = New-Object System.Collections.Generic.List[string]
                                Log-Warn "[overlay] flatpak install attempt 1 failed (exit $($script:_fpLastRc)): $_fpRemote/$_fp -- retrying with --arch=x86_64 -v"
                                & {
                                    $ErrorActionPreference = 'Continue'
                                    if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                                        $PSNativeCommandUseErrorActionPreference = $false
                                    }
                                    '' | & wsl.exe -d $_wslDistroForTerm --user root --exec env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS FLATPAK_FANCY_OUTPUT=0 FLATPAK_TTY_PROGRESS=0 dbus-run-session -- flatpak install --assumeyes --or-update --system --arch=x86_64 -v $_fpRemote $_fp 2>&1 |
                                        ForEach-Object { Write-Log "mios-flatpak-retry: $_"; [void]$_fpRetryLog.Add($_) }
                                    $script:_fpRetryRc = $LASTEXITCODE
                                }
                                if ($script:_fpRetryRc -eq 0) {
                                    Log-Ok "[overlay] flatpak install OK on retry: $_fp"
                                    $_fpOk++
                                } else {
                                    $_fpTail = ($_fpRetryLog | Select-Object -Last 5) -join ' | '
                                    Log-Warn "[overlay] flatpak install FAILED both attempts (last exit $($script:_fpRetryRc)): $_fp"
                                    Log-Warn "  diagnostic tail: $_fpTail"
                                    Log-Warn "  full output is in the unified log: $LogFile"
                                    Log-Warn "  OCI image build (mios build -> automation/61-flatpak-bake.sh) retries at bake time; first-boot service mios-flatpak-install also retries on every host boot."
                                    $_fpFail++
                                }
                            }
                        }
                        $_fpSummary = "[desktop].flatpaks install pass: $_fpOk OK / $_fpFail failed (of $($_flatpaks.Count) total)"
                        if ($_fpFail -gt 0) { Log-Warn $_fpSummary } else { Log-Ok $_fpSummary }
                    }
                }
            }
        }
    }

    Set-Step "Installing NVIDIA WSL userland in $_wslDistroForTerm (Vulkan ICD + GLX/EGL libs)..."
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        $_nvScript = '/usr/libexec/mios/install-nvidia-wsl-userland.sh'
        $_nvOut = & wsl.exe -d $_wslDistroForTerm --user root -- bash $_nvScript 2>&1
        $_nvVerdict = Get-MiosDistroStepVerdict -Exit $LASTEXITCODE -Script $_nvScript
        $_nvOut | ForEach-Object { Write-Log "nvidia-wsl: $_" }
        if ($_nvVerdict.Ok) {
            $_nvSummary = ($_nvOut | Where-Object { $_ -match '^\s*\[(ok|skip|warn)\]' } | Select-Object -Last 3) -join ' / '
            if (-not $_nvSummary) { $_nvSummary = '(silent - see install log if needed)' }
            Log-Ok "NVIDIA WSL userland: $_nvSummary"
        } else {
            Log-Warn "NVIDIA WSL userland not installed ($($_nvVerdict.Detail)); GUI apps may fall back to dzn-only Vulkan path"
        }
    }

    Set-Step "Configuring podman netavark for WSL2..."
    # firewall_driver = "none" left every bridged container on MiOS-DEV without
    # internet (podman never added its masquerade rule), so the Portal builder's
    # package step hung. Current WSL2 kernels carry nf_tables (measured on
    # 6.18.58.1-microsoft-standard-WSL2 with netavark 2.1.0: nftables gives
    # bridged containers internet; netavark 2.x no longer offers iptables), so the
    # drop-in picks nftables whenever `nft list tables` works and keeps "none"
    # only on a kernel without it. With firewalld active, podman0 joins the
    # trusted zone, as netavark does on stock Fedora, so firewalld's forward
    # chain does not reject container traffic.
    # Existing WSL2 installations may retain firewall_driver = "none". The
    # Portal producer validates configured repositories inside its isolated
    # network; repair approved bridge egress before retrying, not by sharing
    # host networking or changing repository verification.
    $confDropIn = "/etc/containers/containers.conf.d/mios-wsl2.conf"
    $netavarkScript = @"
set -u
if nft list tables >/dev/null 2>&1; then driver=nftables; else driver=none; fi
mkdir -p /etc/containers/containers.conf.d
printf '[network]\nfirewall_driver = "%s"\n' "`$driver" > $confDropIn
if [ "`$driver" = nftables ] && systemctl is-active -q firewalld 2>/dev/null; then
    firewall-cmd -q --permanent --zone=trusted --add-interface=podman0 || true
    firewall-cmd -q --reload || true
fi
echo "firewall_driver=`$driver"
"@
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        # Piped to bash -s so the [section] brackets need no escaping through bash -c.
        $script:_netavarkOut = ($netavarkScript -replace "`r", '') | & wsl.exe -d $_wslDistroForTerm --user root -- bash -s 2>&1
        $script:_netavarkRc = $LASTEXITCODE
        $script:_netavarkOut | ForEach-Object { Write-Log "netavark-conf: $_" }
    }
    if ($script:_netavarkRc -eq 0) {
        $_driverLine = ($script:_netavarkOut | Where-Object { "$_" -match '^firewall_driver=' } | Select-Object -Last 1)
        Log-Ok "netavark configured for WSL2 ($_driverLine in $confDropIn)"
    } else {
        Log-Warn "Failed to write netavark drop-in (exit $($script:_netavarkRc)) -- podman build may fail at first network step"
    }

    Set-Step "Seeding MiOS terminal experience inside $_wslDistroForTerm..."
    $miosSeedScript = @'
set -e
# Symlink the canonical MiOS dirs to the M:\ overlay so existing
# profile.d scripts (mios-prompt.sh, zz-mios-motd.sh) resolve their
# dependencies. -e check skips re-symlinking if the path is already
# real (post-bootc-switch state).
if [ -d /mnt/m/usr/libexec/mios ] && [ ! -e /usr/libexec/mios ]; then
    ln -snf /mnt/m/usr/libexec/mios /usr/libexec/mios
fi
if [ -d /mnt/m/usr/share/mios ] && [ ! -e /usr/share/mios ]; then
    ln -snf /mnt/m/usr/share/mios /usr/share/mios
fi
if ! id mios >/dev/null 2>&1; then
    set +e
    # The uid and gid of every MiOS machine (mios.git usr/lib/sysusers.d/50-mios.conf), before the overlay brings that file.
    groupadd -g 798 mios 2>/dev/null
    useradd -r -u 799 -g mios -M -d /var/lib/mios -s /usr/sbin/nologin mios 2>/dev/null
    _useradd_rc=$?
    set -e
    if id mios >/dev/null 2>&1; then
        # No password: the account is locked. The operator's credential goes to the MiOS login (the realize stage).
        # No root either: mios is a service account, outside wheel and with no sudoers rule.
        usermod -L mios 2>/dev/null || true
        echo "[mios-seed] mios user created (uid=$(id -u mios), groups=$(id -Gn mios))"
    else
        echo "[mios-seed] WARN: useradd mios failed (rc=$_useradd_rc)"
    fi
fi
if [ ! -f /etc/wsl.conf ]; then
    printf '[boot]\nsystemd=true\n' > /etc/wsl.conf
    echo "[mios-seed] /etc/wsl.conf created with [boot] systemd=true"
elif ! grep -q '^\[boot\]' /etc/wsl.conf 2>/dev/null; then
    printf '\n[boot]\nsystemd=true\n' >> /etc/wsl.conf
    echo "[mios-seed] /etc/wsl.conf: appended [boot] systemd=true"
elif ! grep -qE '^[[:space:]]*systemd[[:space:]]*=[[:space:]]*true[[:space:]]*$' /etc/wsl.conf 2>/dev/null; then
    if grep -qE '^[[:space:]]*systemd[[:space:]]*=' /etc/wsl.conf 2>/dev/null; then
        sed -i 's|^[[:space:]]*systemd[[:space:]]*=.*|systemd=true|' /etc/wsl.conf
        echo "[mios-seed] /etc/wsl.conf: rewrote systemd=<other> to systemd=true"
    else
        sed -i '/^\[boot\]/a systemd=true' /etc/wsl.conf
        echo "[mios-seed] /etc/wsl.conf: inserted systemd=true under existing [boot]"
    fi
else
    echo "[mios-seed] /etc/wsl.conf: [boot] systemd=true already set"
fi
# The default login is the vendor/host [identity].username through MiOS's identity guard (no literal name). Before
# the overlay lays down /usr/lib/mios the guard cannot run; the realize stage sets the default login then.
mios_login=$(python3 -c "import sys,pwd; sys.path.insert(0,'/usr/lib/mios'); import mios_toml as m; n=str((m.base_view().get('identity') or {}).get('username') or '').strip(); p={e.pw_name: e for e in pwd.getpwall()}.get(n); print(n) if p and p.pw_uid != 0 and p.pw_uid >= m._uid_min() and not p.pw_shell.endswith(('nologin', 'false')) else sys.exit('MiOS identity: the vendor/host [identity].username %r is not a login account here (missing, root, a system uid below UID_MIN, or no login shell)' % n)" 2>/dev/null) || mios_login=""
if [ -n "$mios_login" ]; then
    if ! grep -q '^\[user\]' /etc/wsl.conf 2>/dev/null; then
        printf '\n[user]\ndefault=%s\n' "$mios_login" >> /etc/wsl.conf
        echo "[mios-seed] /etc/wsl.conf: appended [user].default=$mios_login"
    elif ! grep -qE '^[[:space:]]*default[[:space:]]*=' /etc/wsl.conf 2>/dev/null; then
        sed -i "/^\[user\]/a default=$mios_login" /etc/wsl.conf
        echo "[mios-seed] /etc/wsl.conf: inserted default=$mios_login under existing [user]"
    else
        # Fill only: an existing default is never rewritten here, so mios.git's tracked etc/wsl.conf stays clean (R5).
        echo "[mios-seed] /etc/wsl.conf: [user] default already set; left as it is"
    fi
else
    echo "[mios-seed] no usable MiOS login for [identity].username yet; the realize stage sets wsl.conf [user].default"
fi
# Pre-bootc bridge: source mios.git profile.d scripts from /mnt/m/ on
# every interactive bash login, IF the canonical /etc/profile.d/mios-*
# scripts aren't installed yet (pre-bootc-switch). After bootc switch,
# the canonical scripts exist and this bridge skips silently.
mkdir -p /etc/profile.d
cat > /etc/profile.d/00-mios-pre-bootc.sh <<'EOPROFILE'
# /etc/profile.d/00-mios-pre-bootc.sh
# Pre-bootc-switch MiOS terminal-experience bridge.
# Sources mios.git's profile.d scripts from /mnt/m/ until the OCI
# image's bootc-switch lands them at the canonical /etc/profile.d/.
# Auto-disables once /etc/profile.d/mios-prompt.sh exists at root.
if [ ! -e /etc/profile.d/mios-prompt.sh ] && [ -d /mnt/m/etc/profile.d ]; then
    for _miosf in /mnt/m/etc/profile.d/mios-*.sh /mnt/m/etc/profile.d/zz-mios-*.sh; do
        [ -r "$_miosf" ] && . "$_miosf"
    done
    unset _miosf
fi
EOPROFILE
chmod 0644 /etc/profile.d/00-mios-pre-bootc.sh
echo "[mios-seed] symlinks + pre-bootc bridge installed"
if [ -d /mnt/m/MiOS/btop ]; then
    mkdir -p /etc/btop/themes
    if [ -f /mnt/m/MiOS/btop/btop.conf ]; then
        cp -f /mnt/m/MiOS/btop/btop.conf /etc/btop/btop.conf
        chmod 0644 /etc/btop/btop.conf
    fi
    if [ -f /mnt/m/MiOS/btop/themes/mios.theme ]; then
        cp -f /mnt/m/MiOS/btop/themes/mios.theme /etc/btop/themes/mios.theme
        chmod 0644 /etc/btop/themes/mios.theme
    fi
    echo "[mios-seed] btop system-wide config staged at /etc/btop/"

    # Per-user copies (kept for operators who customize per-user).
    for _u in mios root; do
        if id "$_u" >/dev/null 2>&1; then
            _uhome=$(getent passwd "$_u" | cut -d: -f6)
            if [ -n "$_uhome" ] && [ -d "$_uhome" ]; then
                mkdir -p "$_uhome/.config/btop/themes"
                if [ -f /mnt/c/MiOS/btop/btop.conf ]; then
                    cp -f /mnt/c/MiOS/btop/btop.conf "$_uhome/.config/btop/btop.conf"
                elif [ -f /mnt/m/MiOS/btop/btop.conf ]; then
                    cp -f /mnt/m/MiOS/btop/btop.conf "$_uhome/.config/btop/btop.conf"
                fi
                if [ -f /mnt/c/MiOS/btop/themes/mios.theme ]; then
                    cp -f /mnt/c/MiOS/btop/themes/mios.theme "$_uhome/.config/btop/themes/mios.theme"
                elif [ -f /mnt/m/MiOS/btop/themes/mios.theme ]; then
                    cp -f /mnt/m/MiOS/btop/themes/mios.theme "$_uhome/.config/btop/themes/mios.theme"
                fi
                chown -R "$_u":"$_u" "$_uhome/.config/btop" 2>/dev/null || true
                echo "[mios-seed] btop config + mios.theme staged for $_u at $_uhome/.config/btop/"
            fi
        fi
    done
fi
if [ -d /var/lib/flatpak/exports/bin ]; then
    mkdir -p /usr/local/bin
    # short-name -> full-app-id pairs (mirrors mios.toml [desktop].flatpaks)
    while IFS='|' read -r _short _appid; do
        _wrapper="/var/lib/flatpak/exports/bin/$_appid"
        _link="/usr/local/bin/$_short"
        if [ -x "$_wrapper" ] && [ ! -e "$_link" ]; then
            ln -snf "$_wrapper" "$_link"
            echo "[mios-seed] flatpak symlink: $_short -> $_appid"
        fi
    done <<EOFLATPAK
epiphany|org.gnome.Epiphany
nautilus|org.gnome.Nautilus
flatseal|com.github.tchx84.Flatseal
gnome-software|org.gnome.Software
extension-manager|com.mattjakeman.ExtensionManager
codium|com.vscodium.codium
code|com.vscodium.codium
EOFLATPAK
fi
'@
    $sysLetter = if ($env:SystemDrive) { $env:SystemDrive.TrimEnd(':') } else { 'C' }
    $sysDriveUpper = $sysLetter.ToUpper()
    $sysDriveLower = $sysLetter.ToLower()
    $seedTmpWin = Join-Path $env:TEMP 'mios-seed.sh'
    $miosTmpDir = Join-Path "${sysDriveUpper}:\" 'MiOS'
    $seedTmpFileWin = Join-Path $miosTmpDir '.tmp-seed.sh'
    $seedTmpWsl = "/mnt/${sysDriveLower}/MiOS/.tmp-seed.sh"
    # Write LF-only via [System.IO.File]::WriteAllText with no-BOM UTF-8;
    # also drop a copy at /mnt/c/MiOS/.tmp-seed.sh so bash inside the
    # dev VM has a known automounted path.
    $utf8NoBom    = New-Object System.Text.UTF8Encoding($false)
    $miosSeedLF   = $miosSeedScript -replace "`r`n", "`n"
    if (-not (Test-Path -LiteralPath $miosTmpDir)) { New-Item -ItemType Directory -Path $miosTmpDir -Force | Out-Null }
    [System.IO.File]::WriteAllText($seedTmpFileWin, $miosSeedLF, $utf8NoBom)
    [System.IO.File]::WriteAllText($seedTmpWin,     $miosSeedLF, $utf8NoBom)
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        & wsl.exe -d $_wslDistroForTerm --user root -- bash $seedTmpWsl 2>&1 |
            ForEach-Object { Write-Log "mios-seed: $_" }
        $script:_seedRc = $LASTEXITCODE
    }
    Remove-Item -LiteralPath $seedTmpFileWin -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $seedTmpWin -Force -ErrorAction SilentlyContinue
    if ($script:_seedRc -eq 0) {
        Log-Ok "MiOS terminal experience seeded onto $_wslDistroForTerm"
    } else {
        Log-Warn "MiOS terminal experience seed failed (exit $($script:_seedRc)) -- bare bash login until bootc switch"
    }

    # The native catalog installs /usr/libexec/mios/mios-render-quadlets, which the realize stage renders with. Both run
    # here: after the dev overlay brought the Rust toolchain, and before anything restarts the guest (a guest boot
    # would start the checked-out Quadlets unrendered).
    Set-Step "Building the MiOS native catalog in $_wslDistroForTerm (it includes the Quadlet renderer)..."
    $null = Install-MiosNativeCatalog -Root $MiosRepoDir -Machine $DevDistro
    $script:MiosNativeCatalogInstalled = $true
    Log-Ok "MiOS native catalog installed in $_wslDistroForTerm"
    Invoke-MiosQuadletOverlay -Stage realize

    Set-Step "Compiling MiOS dconf system-db in $_wslDistroForTerm..."
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        & wsl.exe -d $_wslDistroForTerm --user root -- bash -c 'command -v dconf >/dev/null 2>&1 && dconf update 2>&1 || echo dconf-binary-missing-skipped; ls /etc/dconf/db/local 2>&1 | head -1' 2>&1 |
            ForEach-Object { Write-Log "mios-dconf: $_" }
    }
    Log-Ok "MiOS dconf system-db compiled (adw-gtk3-dark + prefer-dark active for all user-bus sessions)"

    Set-Step "Installing Bibata-Modern-Classic cursor in $_wslDistroForTerm..."
    # Up to 3 attempts -- the first wsl.exe call right after a fresh
    # dev-VM provision occasionally returns 127 (transient distro-ready
    # race; the next call succeeds). Use $script: scope so the exit
    # code propagates out of the & { ... } block.
    $script:_bibataExit = 1
    $script:_bibataOutput = @()
    for ($_try = 1; $_try -le 3 -and $script:_bibataExit -ne 0; $_try++) {
        if ($_try -gt 1) {
            Write-Log "mios-bibata: attempt $_try after exit=$($script:_bibataExit)"
            Start-Sleep -Seconds 5
        }
        & {
            $ErrorActionPreference = 'Continue'
            if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
                $PSNativeCommandUseErrorActionPreference = $false
            }
            $_bibataScript = @'
export PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
set -e
if [ -d /usr/share/icons/Bibata-Modern-Classic ] && [ -n "$(ls -A /usr/share/icons/Bibata-Modern-Classic/cursors 2>/dev/null)" ]; then
    echo "Bibata already installed -- skipping"
    exit 0
fi
command -v curl >/dev/null || { echo "curl missing in dev VM"; exit 127; }
command -v tar  >/dev/null || { echo "tar missing in dev VM";  exit 127; }
VER=$(curl -sSL -H "Accept: application/vnd.github+json" https://api.github.com/repos/ful1e5/Bibata_Cursor/releases/latest 2>/dev/null | grep -oE "\"tag_name\":\\s*\"v[0-9.]+\"" | head -1 | grep -oE "v[0-9.]+" | sed "s/^v//") || VER=""
[ -z "$VER" ] && VER="2.0.7"
URL="https://github.com/ful1e5/Bibata_Cursor/releases/download/v${VER}/Bibata-Modern-Classic.tar.xz"
echo "Bibata v${VER}: ${URL}"
TARBALL=$(mktemp --suffix=.tar.xz)
curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$TARBALL" "$URL" || { echo "Bibata download failed"; rm -f "$TARBALL"; exit 1; }
SIZE=$(stat -c %s "$TARBALL" 2>/dev/null || echo 0)
echo "Bibata tarball downloaded: ${SIZE} bytes"
if [ "${SIZE:-0}" -lt 100000 ]; then
    echo "Bibata tarball too small: ${SIZE} bytes - aborting" >&2
    rm -f "$TARBALL"
    exit 1
fi
mkdir -p /usr/share/icons
tar -xJf "$TARBALL" -C /usr/share/icons/ || { echo "Bibata tar extract failed"; rm -f "$TARBALL"; exit 1; }
rm -f "$TARBALL"
if [ ! -d /usr/share/icons/Bibata-Modern-Classic/cursors ] || [ -z "$(ls -A /usr/share/icons/Bibata-Modern-Classic/cursors 2>/dev/null)" ]; then
    echo "Bibata extraction failed -- cursors dir empty" >&2
    exit 1
fi
CURSORN=$(ls /usr/share/icons/Bibata-Modern-Classic/cursors | wc -l)
echo "Bibata installed: ${CURSORN} cursors"
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache /usr/share/icons/Bibata-Modern-Classic 2>&1 || true
exit 0
'@
            $_bibataB64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($_bibataScript -replace "`r`n","`n")))
            $script:_bibataOutput = & wsl.exe -d $_wslDistroForTerm --user root -- bash -c "echo $_bibataB64 | base64 -d | bash" 2>&1
            $script:_bibataExit = $LASTEXITCODE
        }
        foreach ($_line in $script:_bibataOutput) { Write-Log "mios-bibata: $_line" }
    }
    if ($script:_bibataExit -eq 0) {
        Log-Ok "MiOS Bibata cursor theme staged"
    } else {
        Log-Warn ("Bibata cursor install failed after 3 attempts (exit=$($script:_bibataExit)); dconf points at Bibata-Modern-Classic but theme dir is missing -- run ``mios update`` or install manually from https://github.com/ful1e5/Bibata_Cursor/releases")
    }

    Set-Step "Installing MiOS AI CLIs (Claude Code + Gemini CLI) in $_wslDistroForTerm..."
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        $_aiScript = '/usr/libexec/mios/install-ai-clis.sh'
        $_aiOut = & wsl.exe -d $_wslDistroForTerm --user root -- bash $_aiScript 2>&1
        $_aiVerdict = Get-MiosDistroStepVerdict -Exit $LASTEXITCODE -Script $_aiScript
        $_aiOut | ForEach-Object { Write-Log "mios-ai-cli: $_" }
        if ($_aiVerdict.Ok) { Log-Ok "MiOS AI CLIs installed (claude + gemini available on PATH)" }
        else { Log-Warn "MiOS AI CLIs not installed ($($_aiVerdict.Detail))" }
    }

    Set-Step "Setting the locale in $_wslDistroForTerm..."
    & {
        $ErrorActionPreference = 'Continue'
        if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
            $PSNativeCommandUseErrorActionPreference = $false
        }
        # Plain words only in the bash -c (no double-quotes / parens -- PowerShell
        # native-arg quoting mangles them passing to wsl.exe; see the dconf note).
        & wsl.exe -d $_wslDistroForTerm --user root -- bash -c 'echo LANG=C.utf8 > /etc/locale.conf; echo reconcile-done locale=C.utf8' 2>&1 |
            ForEach-Object { Write-Log "mios-reconcile: $_" }
    }
    Log-Ok "dev-VM locale pinned to C.utf8"

    Set-Step "wsl --shutdown so .wslconfig + /etc/wsl.conf take effect on next entry..."
    & wsl.exe --shutdown 2>&1 |
        ForEach-Object { Write-Log "wsl-shutdown-end-phase3: $_" }
    Log-Ok "WSL2 utility VM shutdown -- next entry uses the mios.toml [wsl2] networking mode + mios as default user"

    End-Phase 3

    Start-Phase 4
    try { Set-MiosWslConfig -RamGB $HW.RamGB -Cpus $HW.Cpus -Force } catch { Log-Warn "Set-MiosWslConfig (Phase-4 recheck): $($_.Exception.Message)" }

    Set-Step "Applying the Windows host exposure of MiOS-DEV (firewall rules, port forwards)..."
    try { Invoke-MiosLanExposure } catch { Log-Warn "Windows host exposure: $($_.Exception.Message)" }
    # mios.toml [wsl2.kernel].mode = "kernel" only (the operator's opt-in): .wslconfig boots MiOS-DEV's installed MiOS
    # WSL kernel from the next WSL start, which restarts every distro. Any other mode restores a recorded kernel.
    try { $null = Set-MiosWslKernel -Distribution $DevDistro } catch { Log-Warn "WSL kernel: $($_.Exception.Message)" }

    End-Phase 4

    # -- Phase 5 -- Verify Windows build context ------------------------------
    # Build runs via 'podman build' from the Windows clone -- no machine exec needed.
    Start-Phase 5
    # mios.git is overlaid AT $MiosRepoDir root, per.
    $repoPath = $MiosRepoDir
    if (Test-Path (Join-Path $repoPath "Containerfile")) {
        Log-Ok "Build context ready at $repoPath"
    } else {
        throw "mios.git Containerfile missing at $repoPath -- re-run without -BuildOnly to reclone"
    }
    End-Phase 5

    Restore-PodmanPrefix   # auto-recover from any previous rename
    Install-MiosWindowsTools   # winget install [packages.windows] (fastfetch, btop, pwsh, ...)
    Set-MiosTailnetNode
    Install-WindowsBranding
    Install-MiOSTmuxProfile    # stage .tmux.conf and reload running tmux servers

    Start-MiosDevMachine -Machine $BuilderDistro

    $devHealthy = Test-MiosDevDistroHealthy
    if ($devHealthy -and ($env:MIOS_RENAME_DISTRO -in @('1','true','TRUE','yes'))) {
        Rename-PodmanDevDistro
    }

    Install-MiosLauncher

    if ($BootstrapOnly) {
        Log-Ok "-BootstrapOnly mode: dev VM provisioned, Windows install complete."
        $env:MIOS_NO_AUTO_CHAIN = '1'
        $_dispGb = 256
        try { $v = Get-Volume -DriveLetter M -ErrorAction SilentlyContinue; if ($v) { $_dispGb = [math]::Round($v.Size/1GB,0) } } catch {}
        $_completeTitle = Get-MiosTomlValue -Section 'messages.install_complete' -Key 'title' -Default 'MiOS Windows-side install complete'
        $_completeBullets = @(Get-MiosTomlValue -Section 'messages.install_complete' -Key 'bullets' -Default @(
            'Root overlay on C:\ (converged Windows/Linux layout)',
            'Podman Desktop + podman-MiOS-DEV machine',
            'mios.git + mios-bootstrap nested at C:\',
            'MiOS terminal essentials layered into MiOS-DEV',
            'Native Windows app: Start Menu + Desktop + per-verb shortcuts',
            'MiOS PowerShell profile (oh-my-posh, dashboard, mios <verb>)'
        ))
        # Substitute {disk_gb} placeholder if the operator templated it
        # in a custom mios.toml entry.
        $_completeBullets = @($_completeBullets | ForEach-Object { $_ -replace '\{disk_gb\}', $_dispGb })
        $_fc = Get-MiosTomlValue -Section 'branding.dashboard' -Key 'frame_chars' -Default "$([char]0x256D)$([char]0x2500)$([char]0x256E)$([char]0x2502)$([char]0x2570)$([char]0x256F)"
        if (-not $_fc -or $_fc.Length -lt 6) { $_fc = "$([char]0x256D)$([char]0x2500)$([char]0x256E)$([char]0x2502)$([char]0x2570)$([char]0x256F)" }
        $_TL = $_fc[0]; $_TH = $_fc[1]; $_TR = $_fc[2]
        $_TV = $_fc[3]; $_BL = $_fc[4]; $_BR = $_fc[5]
        # Frame width comes from the SAME Get-MiosFrameWidth helper that
        # drives every other framed surface in this script -- one
        # formula, one source.  Subtract 2 for the 2-cell left-indent
        # the install-complete banner uses ('  +...+').
        $_inner = (Get-MiosFrameWidth) - 2
        if ($_inner -lt 40) { $_inner = 40 }
        $_titlePadded = '  ' + $_TV + ' ' + $_completeTitle.PadRight($_inner - 1) + ' ' + $_TV
        Write-Host ''
        Write-Host ('  ' + $_TL + ([string]$_TH * $_inner) + $_TR) -ForegroundColor DarkCyan
        Write-Host $_titlePadded -ForegroundColor Cyan
        Write-Host ('  ' + $_BL + ([string]$_TH * $_inner) + $_BR) -ForegroundColor DarkCyan
        Write-Host ''
        # Section labels resolve through mios.toml [messages.install_complete]
        # (SSOT). Operators rebrand the installer's end-of-flow narrative via
        # mios.html without touching code.
        $_lblInstalled = Get-MiosTomlValue -Section 'messages.install_complete' -Key 'installed_lead' -Default '    Installed ...............................................................'
        $_lblNextSteps = Get-MiosTomlValue -Section 'messages.install_complete' -Key 'next_steps'     -Default "    What's next? Type any of these in the MiOS terminal:"
        Write-Host $_lblInstalled -ForegroundColor DarkGray
        foreach ($_b in $_completeBullets) {
            Write-Host ('      [+] ' + $_b) -ForegroundColor Green
        }
        Write-Host ''
        Write-Host $_lblNextSteps -ForegroundColor White
        $_verbHints = @(
            @{ name = 'build';  desc = 'open mios.html, save, then build the OCI image' },
            @{ name = 'config'; desc = 'edit mios.toml in the HTML configurator (no build)' },
            @{ name = 'dash';   desc = 'show the MiOS dashboard (framed banner + fastfetch)' },
            @{ name = 'dev';    desc = 'enter the MiOS-DEV podman machine' },
            @{ name = 'pull';   desc = 'sync root overlay to origin/main' },
            @{ name = 'update'; desc = 're-run the bootstrap (cache-busted)' },
            @{ name = 'help';   desc = 'list every verb' }
        )
        $_tomlText = $null
        foreach ($_cand in @('C:\etc\mios\mios.toml','C:\usr\share\mios\mios.toml','C:\MiOS\usr\share\mios\mios.toml','M:\etc\mios\mios.toml','M:\usr\share\mios\mios.toml',(Join-Path $MiosBootstrapShadow 'mios.toml'))) {
            if (Test-Path -LiteralPath $_cand) { try { $_tomlText = [IO.File]::ReadAllText($_cand, (New-Object System.Text.UTF8Encoding($false))); break } catch {} }
        }
        if ($_tomlText) {
            $_verbsBlock = [regex]::Match($_tomlText, '(?ms)^\[verbs\]\s*\r?\n(.*?)(?=^\[|\z)')
            if ($_verbsBlock.Success) {
                $_resolved = @()
                foreach ($_ln in ($_verbsBlock.Groups[1].Value -split "`n")) {
                    $_m = [regex]::Match($_ln, '^\s*([a-z][a-z0-9_-]*)\s*=\s*\{[^}]*description\s*=\s*"([^"]+)"')
                    if ($_m.Success) {
                        $_resolved += @{ name = $_m.Groups[1].Value; desc = $_m.Groups[2].Value }
                    }
                }
                if ($_resolved.Count -gt 0) { $_verbHints = $_resolved }
            }
        }
        $_maxName = ($_verbHints | ForEach-Object { $_.name.Length } | Measure-Object -Maximum).Maximum
        foreach ($_v in $_verbHints) {
            $_pad = ' ' * ($_maxName - $_v.name.Length + 2)
            Write-Host ("      mios {0}{1}-- {2}" -f $_v.name, $_pad, $_v.desc) -ForegroundColor Cyan
        }
        Write-Host ''
        $_lblHubHint = Get-MiosTomlValue -Section 'messages.install_complete' -Key 'hub_hint' -Default '    The MiOS hub shortcut is in your Start Menu / Desktop / Win+Search.'
        Write-Host $_lblHubHint -ForegroundColor DarkGray
        Write-Host ''
        try { [Console]::Out.Flush() } catch {}
        return
    }

    Open-Configurator -RepoDir $MiosRepoDir
    $script:_MiosTomlCache.Clear()  # configurator may have promoted a new layer

    # -- Phase 6 -- Identity ---------------------------------------------------
    Start-Phase 6
    $script:CurStep = "Resolving identity from mios.toml..."
    Show-Dashboard -Force
    $MiosUser     = ([string](Get-MiosTomlValue -Section 'identity' -Key 'username' -Default '')).Trim()
    if (-not $MiosUser) { throw "[identity].username is not set in any mios.toml layer (~\.config\mios\mios.toml, which mios.html writes, C:\etc\mios\mios.toml or C:\usr\share\mios\mios.toml); set it there and re-run the installer" }
    $MiosHostname = [string](Get-MiosTomlValue -Section 'identity' -Key 'hostname' -Default 'mios')
    $loginCredential = Resolve-MiosLoginCredential
    $MiosHash = $loginCredential.Hash
    if (-not $MiosHash) { $MiosHash = Get-PasswordHash $loginCredential.Plain }
    $loginCredential = $null
    # Credentials come from the operator TOML, with environment override for automation.
    $script:GhcrToken = if ($env:MIOS_GITHUB_TOKEN) { $env:MIOS_GITHUB_TOKEN }
                        elseif ($env:GITHUB_TOKEN)   { $env:GITHUB_TOKEN }
                        else { [string](Get-MiosTomlValue -Section 'auth' -Key 'github_pat' -Default '') }
    $tokStatus = if ($script:GhcrToken) { "provided (masked)" } else { "none -- anonymous pull (may fail)" }

    # The layered TOML fixes the model and bake set before installation.
    $aiDefaults = Resolve-MiosTomlAiDefaults -RepoDir $MiosRepoDir
    $defaultModel = if ($aiDefaults.Model) { $aiDefaults.Model } else { $HW.AiModel }
    $MiosAiModel       = $defaultModel
    $MiosAiEmbedModel  = $aiDefaults.EmbedModel
    $MiosBakeModels = if ($aiDefaults.BakeModels) { $aiDefaults.BakeModels } else { "$defaultModel,$($aiDefaults.EmbedModel)" }
    $_bakeList = @($MiosBakeModels -split ',' | ForEach-Object { $_.Trim() })
    Write-Log "SSOT identity/model selected from layered mios.toml (user=$MiosUser host=$MiosHostname model=$MiosAiModel bake_count=$($_bakeList.Count))"

    Log-Ok "Identity: user=$MiosUser  host=$MiosHostname  password=(hashed)  ghcr=$tokStatus  ai=$MiosAiModel"
    $script:IdentInfo = "User:$MiosUser  Host:$MiosHostname  Base:$($HW.BaseImage -replace 'ghcr.io/ublue-os/ucore-hci:','')  Model:$MiosAiModel"
    End-Phase 6

    # -- Phase 7 -- Write identity ---------------------------------------------
    Start-Phase 7
    $MiosLlamacppBakeModels = $aiDefaults.LlamacppBakeModels
    $MiosSglangBakeModel     = $aiDefaults.SglangBakeModel
    # secrets.env also holds what MiOS-DEV generated itself (the Sunshine API logins of [remote.sunshine]):
    # only the password-hash line is replaced, atomically and 0600, never the whole file.
    $identBash = @"
mkdir -p /etc/mios
touch /etc/mios/install.env
if [ -n '$MiosHash' ]; then umask 077; t=`$(mktemp /etc/mios/.secrets.env.XXXXXX) && { if [ -f /etc/mios/secrets.env ]; then grep -v '^MIOS_USER_PASSWORD_HASH=' /etc/mios/secrets.env; fi; printf "MIOS_USER_PASSWORD_HASH='%s'\n" '$MiosHash'; } > "`$t" && chmod 0600 "`$t" && mv -f "`$t" /etc/mios/secrets.env; fi
for p in "MIOS_IDENTITY_USERNAME=$MiosUser" "MIOS_IDENTITY_HOSTNAME=$MiosHostname" "MIOS_AI_MODEL=$MiosAiModel" "MIOS_AI_EMBED_MODEL=$MiosAiEmbedModel" "MIOS_LLAMACPP_BAKE_MODELS=$MiosLlamacppBakeModels" "MIOS_SGLANG_BAKE_MODEL=$MiosSglangBakeModel"; do
    k="`${p%%=*}"; v="`${p#*=}"
    grep -q "^`${k}=" /etc/mios/install.env && sed -i "s|^`${k}=.*|`${k}=`${v}|" /etc/mios/install.env || printf '%s=%s\n' "`$k" "`$v" >> /etc/mios/install.env
done
chmod 0640 /etc/mios/install.env
"@
    # The script carries the password hash, so it travels on stdin, never on a command line that
    # a process listing would show. Each runner decodes base64 from stdin; tr drops the CR/LF a
    # Windows pipe appends.
    $identB64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes(($identBash -replace "`r`n", "`n")))
    $stdinDecode = "tr -d '\r\n' | base64 -d"
    $written = $false

    # Try wsl.exe (works when machine runs 'MiOS' after bootc switch).
    $identB64 | & wsl.exe -d $BuilderDistro --user root --exec bash -c "$stdinDecode | bash" *>$null
    if ($LASTEXITCODE -eq 0) { $written = $true }

    # Try the pre-rename podman machine over ssh.
    if (-not $written) {
        $identB64 | & podman machine ssh $BuilderDistro -- "$stdinDecode | sudo bash" *>$null
        if ($LASTEXITCODE -eq 0) { $written = $true }
    }

    # Fallback: write via privileged container that mounts the machine's host filesystem.
    if (-not $written) {
        Set-Step "Writing identity via privileged container..."
        $identHost = ($identBash -replace "`r`n", "`n") -replace '/etc/mios','/host/etc/mios'
        $hostB64 = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($identHost))
        $hostB64 | & podman run --rm -i --privileged --security-opt label=disable `
            -v /:/host:z `
            docker.io/library/alpine:latest `
            sh -c "$stdinDecode | sh" `
            *>$null
        if ($LASTEXITCODE -eq 0) { $written = $true }
    }

    if ($written) { Log-Ok "/etc/mios/install.env updated and secrets.env secured" } `
    else { Log-Warn "install.env write failed (non-fatal -- firstboot will use default identity; set MIOS_* vars manually)" }
    # The Windows host's Sunshine ([remote.sunshine.windows]) gets MiOS's API login now, from MiOS-DEV's root
    # through interop: a login generated into MiOS-DEV's secrets.env (0600, never printed) claims a Sunshine
    # that has none, so Moonlight pairs with `miosd stream pair` and never through Sunshine's web UI. A
    # Sunshine someone else gave a login is left alone. mios-sunshine-login.timer retries what fails here.
    $_sunLogin = @(& wsl.exe -d $BuilderDistro --user root --exec /usr/bin/miosd stream login --windows 2>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -eq 0) { foreach ($_l in $_sunLogin) { if ($_l.Trim()) { Log-Ok "Sunshine: $($_l.Trim())" } } }
    else { Log-Warn "Sunshine login not claimed yet ($(@($_sunLogin)[-1])); mios-sunshine-login.timer in MiOS-DEV retries it" }
    End-Phase 7

    # -- App registration + Start Menu -----------------------------------------
    # Phase index varies by mode -- 5 in BootstrapOnly (the trimmed
    # 6-phase Windows-side layout) and 8 in -FullBuild / -BuildOnly
    # (the full 14-phase legacy layout).
    Start-Phase $script:AppRegPhaseId
    $pwsh      = if (Get-Command pwsh -EA SilentlyContinue) { (Get-Command pwsh).Source } else { "powershell.exe" }
    # Entry-point scripts live under $MiosBinDir (materialized in Phase 2).
    # Prefer build-mios.ps1 (current canonical entry); fall back to the
    # legacy install.ps1 redirector if an old install is being re-run.
    $selfSc    = if (Test-Path (Join-Path $MiosBinDir "build-mios.ps1")) {
                     Join-Path $MiosBinDir "build-mios.ps1"
                 } elseif (Test-Path (Join-Path $MiosRepoDir "build-mios.ps1")) {
                     # mios-bootstrap is overlaid at $MiosRepoDir root.
                     Join-Path $MiosRepoDir "build-mios.ps1"
                 } else {
                     Join-Path $MiosBootstrapShadow "install.ps1"
                 }
    $uninstSc  = Join-Path $MiosBinDir "uninstall.ps1"
    $uninstCmd = "$pwsh -ExecutionPolicy Bypass -File `"$uninstSc`""

    if (-not (Test-Path $UninstallRegKey)) { New-Item -Path $UninstallRegKey -Force | Out-Null }
    $_arDisplayTagline = Get-MiosTomlValue -Section 'branding' -Key 'tagline_app' -Default (Get-MiosTomlValue -Section 'branding' -Key 'tagline' -Default 'My Personal Operating System')
    $_arPublisher      = Get-MiosTomlValue -Section 'branding' -Key 'publisher' -Default 'MiOS-DEV'
    $_arAboutUrl       = Get-MiosTomlValue -Section 'branding' -Key 'about_url' -Default 'https://github.com/mios-dev/mios'
    @{
        DisplayName="MiOS - $_arDisplayTagline"; DisplayVersion=$MiosVersion
        Publisher=$_arPublisher; InstallLocation=$MiosInstallDir
        UninstallString=$uninstCmd; QuietUninstallString="$uninstCmd -Quiet"
        URLInfoAbout=$_arAboutUrl
        InstallScope=$MiosScope
        NoModify=[int]1; NoRepair=[int]1
    }.GetEnumerator() | ForEach-Object {
        $regType = if ($_.Value -is [int]) { "DWord" } else { "String" }
        Set-ItemProperty -Path $UninstallRegKey -Name $_.Key -Value $_.Value -Type $regType
    }

    if (-not (Test-Path $StartMenuDir)) { New-Item -ItemType Directory -Path $StartMenuDir -Force | Out-Null }

    $cfgScript = Join-Path $MiosInstallDir 'mios-configurator.ps1'
    @"
#Requires -Version 5.1
# Generated by build-mios.ps1. Launches the MiOS HTML configurator
# inside MiOS-DEV via WSLg. Saved mios.toml lands in the dev VM's
# `~/Downloads/mios.toml` and is auto-promoted as the next build's
# source on the next `irm | iex`.
`$ErrorActionPreference = 'SilentlyContinue'
`$d = '$DevDistro'
# Probe canonical name first (post-rename), then podman- prefix
# (pre-rename), then legacy MiOS-BUILDER fallbacks. First responder wins.
foreach (`$cand in @(`$d, "podman-`$d", '$LegacyDevName', "podman-$LegacyDevName")) {
    `$probe = (& wsl.exe -d `$cand --exec bash -c 'echo ok' 2>`$null) -join ''
    if (`$probe.Trim() -eq 'ok') {
        & wsl.exe -d `$cand --exec /usr/libexec/mios/mios-configurator-launch
        exit `$LASTEXITCODE
    }
}
Write-Host '  MiOS-DEV not reachable -- run bootstrap.ps1 first to provision the dev VM' -ForegroundColor Yellow
exit 1
"@ | Set-Content -Path $cfgScript -Encoding UTF8 -Force

    $vmconnect = Join-Path $env:WINDIR 'System32\vmconnect.exe'
    @(
        @{ F="Uninstall MiOS.lnk";       T=$pwsh;      A="-ExecutionPolicy Bypass -File `"$uninstSc`"";  D="Remove MiOS (preserves per-user config)" }
        @{ F="MiOS Enhanced Session.lnk"; T=$vmconnect; A="";                                            D="Connect to a MiOS Hyper-V VM with Enhanced Session (clipboard, dynamic resolution, audio, USB)" }
    ) | ForEach-Object {
        # Only ship Enhanced Session shortcut if vmconnect.exe exists
        # (Hyper-V client tools installed). On Windows Home, Hyper-V
        # client tools aren't present; skip silently rather than
        # creating a broken shortcut.
        if ($_.F -eq 'MiOS Enhanced Session.lnk' -and -not (Test-Path -LiteralPath $vmconnect)) { return }
        New-Shortcut (Join-Path $StartMenuDir $_.F) $_.T $_.A $_.D $MiosInstallDir
    }

    $desktopDir = [Environment]::GetFolderPath('Desktop')
    foreach ($legacy in @('MiOS Setup.lnk','Build MiOS.lnk','MiOS Configurator.lnk','MiOS Terminal.lnk','MiOS Dev Shell.lnk','MiOS Podman Shell.lnk','MiOS Build.lnk','MiOS Dashboard.lnk','MiOS Update.lnk','MiOS Pull.lnk','MiOS Agents.lnk','MiOS AI.lnk','MiOS System Monitor.lnk')) {
        foreach ($dir in @($StartMenuDir, $desktopDir)) {
            if (-not $dir) { continue }
            $stale = Join-Path $dir $legacy
            if (Test-Path $stale) {
                try { Remove-Item $stale -Force -ErrorAction SilentlyContinue; Log-Ok "Removed stale shortcut: $stale" } catch {}
            }
        }
    }
    Log-Ok "Add/Remove Programs + Start Menu created (5+ native apps: MiOS, MiOS-DEV, MiOS Config, MiOS Help, Uninstall MiOS, MiOS Enhanced Session*)"

    $B = $BuilderDistro
    @"
param([switch]`$Quiet, [switch]`$Purge)
`$ErrorActionPreference = 'SilentlyContinue'
`$I='$($MiosInstallDir-replace"'","''")'
`$P='$($MiosProgramData-replace"'","''")'
`$D='$($MiosDataDir-replace"'","''")'
`$C='$($MiosConfigDir-replace"'","''")'
`$S='$($StartMenuDir-replace"'","''")'
`$K='$($UninstallRegKey-replace"'","''")'
`$B='$B'
`$M='$MiosWslDistro'
`$BIN='$($MiosBinDir-replace"'","''")'
`$DESK = [Environment]::GetFolderPath('Desktop')
`$WT='$($env:LOCALAPPDATA-replace"'","''")\Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json'
`$WT_PREVIEW='$($env:LOCALAPPDATA-replace"'","''")\Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json'
`$FONTDIR='$($env:LOCALAPPDATA-replace"'","''")\Microsoft\Windows\Fonts'
`$FONTREG='HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Fonts'

if (-not `$Quiet) {
    Write-Host ''; Write-Host '  ''MiOS'' Uninstaller' -ForegroundColor Red; Write-Host ''
    Write-Host "  Removes:"
    Write-Host "    - Podman machines (MiOS-DEV, MiOS-BUILDER, podman-MiOS-*) + podman system reset"
    Write-Host "    - WSL distros (MiOS, MiOS-DEV, podman-MiOS-*, MiOS-BUILDER, podman-MiOS-BUILDER)"
    Write-Host "    - Hyper-V VMs matching MiOS-*"
    Write-Host "    - M:\\MiOS install dir + overlay files + ProgramData (`$I, `$P, `$D)"
    Write-Host "    - Start Menu folder + Desktop shortcuts"
    Write-Host "    - WT settings.json: launchMode, profiles.defaults, MiOS scheme + profiles"
    Write-Host "    - PowerShell profile redirector blocks (pwsh 7 + WindowsPowerShell 5.1)"
    Write-Host "    - Geist + Symbols-Only Nerd Font files + registry entries"
    Write-Host "    - HKCU/HKLM Path entries pointing into MiOS bin"
    Write-Host "    - HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MiOS"
    Write-Host "    - podman-machine state symlinks"
    Write-Host "    - MIOS_* environment variables"
    if (`$Purge) {
        Write-Host "    - Per-user config at `$C (PURGE mode)" -ForegroundColor Yellow
    } else {
        Write-Host "  Preserves: `$C (per-user config -- pass -Purge to also remove)"
    }
    Write-Host ''
    if ((Read-Host "  Type 'yes' to confirm") -ne 'yes') { Write-Host '  Aborted.'; exit 0 }
}

# 1. Podman machine (every variant + global system reset). The keep-alive goes first: it would start the guest again.
`$KEEP = Join-Path `$env:LOCALAPPDATA 'MiOS\bin\mios-wsl-keepalive.ps1'
if (Test-Path -LiteralPath `$KEEP) { & powershell.exe -NoProfile -ExecutionPolicy Bypass -File `$KEEP -Uninstall -FromConfig }
Write-Host '  [1/13] Stopping + removing podman machines...' -ForegroundColor Cyan
foreach (`$mch in @(`$B, 'MiOS-DEV','MiOS-BUILDER','podman-MiOS-DEV','podman-MiOS-BUILDER')) {
    if ([string]::IsNullOrWhiteSpace(`$mch)) { continue }
    try { & podman machine stop `$mch 2>`$null } catch {}
    try { & podman machine rm -f `$mch 2>`$null } catch {}
}
try { & podman system reset --force 2>`$null } catch {}

# 2. WSL distros (every variant the install has used across revisions)
Write-Host '  [2/13] Unregistering WSL distros...' -ForegroundColor Cyan
foreach (`$d in @(`$B, `$M, 'MiOS', 'MiOS-DEV', 'podman-MiOS-DEV', 'MiOS-BUILDER', 'podman-MiOS-BUILDER')) {
    if ([string]::IsNullOrWhiteSpace(`$d)) { continue }
    try { & wsl.exe --unregister `$d 2>`$null | Out-Null } catch {}
}
try { & wsl.exe --shutdown 2>`$null | Out-Null } catch {}

# 2b. Hyper-V VMs matching MiOS-* (per feedback_mios_entry_full_reset memory)
Write-Host '  [3/13] Removing Hyper-V VMs (MiOS-*)...' -ForegroundColor Cyan
try {
    if (Get-Command Get-VM -ErrorAction SilentlyContinue) {
        Get-VM -Name 'MiOS-*' -ErrorAction SilentlyContinue | ForEach-Object {
            try { Stop-VM -Name `$_.Name -TurnOff -Force -ErrorAction SilentlyContinue } catch {}
            try { Remove-VM -Name `$_.Name -Force -ErrorAction SilentlyContinue } catch {}
        }
    }
} catch {}

# 3. Install dirs (preserve `$C unless -Purge)
Write-Host '  [4/13] Removing install dirs (M:\\MiOS + overlay)...' -ForegroundColor Cyan
`$dirsToRemove = @(`$I, `$P, `$D, `$S)
if (`$Purge) { `$dirsToRemove += `$C }
foreach (`$p in `$dirsToRemove) {
    if ([string]::IsNullOrWhiteSpace(`$p)) { continue }
    if (Test-Path -LiteralPath `$p) { Remove-Item -LiteralPath `$p -Recurse -Force -ErrorAction SilentlyContinue }
}
# M:\ root overlay files (only the ones MiOS overlaid; never wipe drive root structure)
if (Test-Path -LiteralPath 'M:\') {
    foreach (`$mRoot in @('M:\etc','M:\usr','M:\var','M:\automation','M:\config','M:\tools','M:\v1','M:\winget','M:\.devcontainer','M:\.forgejo','M:\.github','M:\.git','M:\Get-MiOS.ps1','M:\install.ps1','M:\bootstrap.ps1','M:\bootstrap.sh','M:\build-mios.ps1','M:\build-mios.sh','M:\install.sh','M:\install-mios-agents.sh','M:\seed-merge.ps1','M:\seed-merge.sh','M:\push-to-github.ps1','M:\preflight.ps1','M:\mios-pipeline.ps1','M:\mios-build-local.ps1','M:\Justfile','M:\Containerfile','M:\Containerfile.minimal','M:\manifest.json','M:\image-versions.yml','M:\renovate.json','M:\system-prompt.md','M:\identity.env.example','M:\mios.toml','M:\AGENTS.md','M:\AGREEMENTS.md','M:\CLAUDE.md','M:\GEMINI.md','M:\CONTRIBUTING.md','M:\SECURITY.md','M:\README.md','M:\LICENSE','M:\VERSION','M:\MiOS-SBOM.csv','M:\llms.txt','M:\.editorconfig','M:\.env.mios','M:\.gitattributes','M:\.gitignore','M:\podman')) {
        if (Test-Path -LiteralPath `$mRoot) { Remove-Item -LiteralPath `$mRoot -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

# 4. WT settings.json -- remove only MiOS-set keys, preserve everything else
Write-Host '  [5/13] Cleaning Windows Terminal settings.json...' -ForegroundColor Cyan
foreach (`$wtPath in @(`$WT, `$WT_PREVIEW)) {
    if (-not (Test-Path -LiteralPath `$wtPath)) { continue }
    try {
        `$raw = Get-Content -LiteralPath `$wtPath -Raw
        `$stripped = [regex]::Replace(`$raw, '(?ms)/\*.*?\*/', '')
        `$stripped = [regex]::Replace(`$stripped, '(?m)^\s*//.*$', '')
        `$stripped = [regex]::Replace(`$stripped, ',(\s*[\}\]])', '`$1')
        `$j = `$stripped | ConvertFrom-Json -ErrorAction Stop
        `$changed = `$false
        # Root-level launchMode (only remove if = 'focus' or 'maximizedFocus' -- our values)
        if (`$j.PSObject.Properties['launchMode'] -and `$j.launchMode -in @('focus','maximizedFocus','focusFullscreen')) {
            `$j.PSObject.Properties.Remove('launchMode'); `$changed = `$true
        }
        # profiles.defaults: only the keys MiOS writes
        if (`$j.profiles -and `$j.profiles.defaults) {
            foreach (`$k in @('scrollbarState','padding','useAcrylic','opacity','unfocusedAppearance','systemBackdrop','suppressApplicationTitle','disableAnimations','useAtlasEngine','experimental.detectURLs','experimental.input.forceVT','experimental.rendering.forceFullRepaint')) {
                if (`$j.profiles.defaults.PSObject.Properties[`$k]) {
                    `$j.profiles.defaults.PSObject.Properties.Remove(`$k); `$changed = `$true
                }
            }
        }
        # MiOS scheme
        if (`$j.schemes) {
            `$keepSchemes = @(`$j.schemes | Where-Object { `$_.name -ne 'MiOS' })
            if (`$keepSchemes.Count -ne `$j.schemes.Count) { `$j.schemes = [object[]]`$keepSchemes; `$changed = `$true }
        }
        # MiOS / MiOS-WIN / MiOS-DEV / podman-MiOS-* profiles
        if (`$j.profiles -and `$j.profiles.list) {
            `$keepProfiles = @(`$j.profiles.list | Where-Object {
                `$_.name -ne 'MiOS' -and `$_.name -ne 'MiOS-WIN' -and `$_.name -ne 'MiOS-DEV' -and `$_.name -ne 'MiOS-Bootstrap' -and `$_.name -notmatch '^podman-MiOS-' -and `$_.guid -ne '{a8b5c2d3-e4f5-6789-abcd-ef0123456789}' -and `$_.guid -ne '{a8b5c2d3-e4f5-6789-abcd-ef0123456790}'
            })
            if (`$keepProfiles.Count -ne `$j.profiles.list.Count) { `$j.profiles.list = [object[]]`$keepProfiles; `$changed = `$true }
        }
        if (`$changed) {
            (`$j | ConvertTo-Json -Depth 32) | Set-Content -LiteralPath `$wtPath -Encoding UTF8
        }
    } catch {}
}

# 5. PowerShell profile redirector blocks (both pwsh 7 + WindowsPowerShell 5.1)
Write-Host '  [6/13] Removing PowerShell profile redirector blocks...' -ForegroundColor Cyan
function Remove-MarkerBlock {
    param([string]`$Text, [string]`$StartMarker, [string]`$EndMarker)
    while (`$true) {
        `$si = `$Text.IndexOf(`$StartMarker)
        if (`$si -lt 0) { return `$Text }
        `$ei = `$Text.IndexOf(`$EndMarker, `$si)
        if (`$ei -lt 0) { return `$Text }
        `$endPos = `$ei + `$EndMarker.Length
        # Trim a trailing newline if present so the removal is clean.
        if (`$endPos -lt `$Text.Length -and `$Text[`$endPos] -eq "``r") { `$endPos++ }
        if (`$endPos -lt `$Text.Length -and `$Text[`$endPos] -eq "``n") { `$endPos++ }
        `$Text = `$Text.Substring(0, `$si) + `$Text.Substring(`$endPos)
    }
}
`$pwshProfileCandidates = @(
    `$PROFILE.CurrentUserAllHosts,
    `$PROFILE.CurrentUserCurrentHost,
    (Join-Path `$env:USERPROFILE 'Documents\PowerShell\profile.ps1'),
    (Join-Path `$env:USERPROFILE 'Documents\PowerShell\Microsoft.PowerShell_profile.ps1'),
    (Join-Path `$env:USERPROFILE 'Documents\WindowsPowerShell\profile.ps1'),
    (Join-Path `$env:USERPROFILE 'Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1'),
    (Join-Path `$env:USERPROFILE 'OneDrive\Documents\PowerShell\profile.ps1'),
    (Join-Path `$env:USERPROFILE 'OneDrive\Documents\PowerShell\Microsoft.PowerShell_profile.ps1'),
    (Join-Path `$env:USERPROFILE 'OneDrive\Documents\WindowsPowerShell\profile.ps1'),
    (Join-Path `$env:USERPROFILE 'OneDrive\Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1')
) | Where-Object { `$_ } | Sort-Object -Unique
foreach (`$pp in `$pwshProfileCandidates) {
    if (-not (Test-Path -LiteralPath `$pp)) { continue }
    try {
        `$body = Get-Content -LiteralPath `$pp -Raw
        `$body = Remove-MarkerBlock -Text `$body -StartMarker '# >>> MiOS oh-my-posh init >>>' -EndMarker '# <<< MiOS oh-my-posh init <<<'
        `$body = Remove-MarkerBlock -Text `$body -StartMarker '# >>> MiOS dash function >>>' -EndMarker '# <<< MiOS dash function <<<'
        `$body = `$body.Trim()
        if ([string]::IsNullOrWhiteSpace(`$body)) {
            Remove-Item -LiteralPath `$pp -Force -ErrorAction SilentlyContinue
        } else {
            Set-Content -LiteralPath `$pp -Value `$body -Encoding UTF8 -NoNewline
        }
    } catch {}
}

# 6. Fonts (Geist + Symbols-Only Nerd Font)
Write-Host '  [7/13] Removing MiOS fonts...' -ForegroundColor Cyan
if (Test-Path -LiteralPath `$FONTDIR) {
    Get-ChildItem -LiteralPath `$FONTDIR -File -ErrorAction SilentlyContinue |
        Where-Object { `$_.Name -match '^(Geist|.*NerdFontMono|.*NerdFontPropo|.*NerdFont|SymbolsOnly|.*Symbols.*)' } |
        ForEach-Object {
            `$fname = `$_.Name
            try { Remove-Item -LiteralPath `$_.FullName -Force -ErrorAction SilentlyContinue } catch {}
            # Matching reg entries (TrueType / OpenType suffixes)
            if (Test-Path -LiteralPath `$FONTREG) {
                `$face = [System.IO.Path]::GetFileNameWithoutExtension(`$fname)
                foreach (`$suffix in @(' (TrueType)',' (OpenType)')) {
                    `$regName = "`$face`$suffix"
                    try { Remove-ItemProperty -LiteralPath `$FONTREG -Name `$regName -ErrorAction SilentlyContinue } catch {}
                }
            }
        }
}

# 7. PATH env (HKCU + HKLM if admin)
Write-Host '  [8/13] Removing PATH env entries...' -ForegroundColor Cyan
foreach (`$scope in @('User','Machine')) {
    try {
        `$cur = [Environment]::GetEnvironmentVariable('Path', `$scope)
        if (-not `$cur) { continue }
        `$parts = `$cur -split ';' | Where-Object { `$_ -and `$_ -notmatch '[Mm]:\\\\?MiOS\\\\bin' -and `$_ -notmatch [regex]::Escape(`$BIN) }
        `$new = (`$parts -join ';')
        if (`$new -ne `$cur) {
            [Environment]::SetEnvironmentVariable('Path', `$new, `$scope)
        }
    } catch {}
}

# 8. HKCU uninstall reg key
Write-Host '  [9/13] Removing HKCU uninstall reg key...' -ForegroundColor Cyan
if (Test-Path -LiteralPath `$K) { Remove-Item -LiteralPath `$K -Recurse -Force -ErrorAction SilentlyContinue }

# 9. Start Menu folder + Desktop .lnk shortcuts
Write-Host '  [10/13] Removing Start Menu + Desktop shortcuts...' -ForegroundColor Cyan
`$lnkNames = @(
    'MiOS.lnk','MiOS-DEV.lnk','MiOS Config.lnk','MiOS Help.lnk','Uninstall MiOS.lnk','MiOS Enhanced Session.lnk',
    # Legacy names from prior install revisions
    'MiOS Setup.lnk','Build MiOS.lnk','MiOS Configurator.lnk','MiOS Terminal.lnk',
    'MiOS Dev Shell.lnk','MiOS Podman Shell.lnk','MiOS Build.lnk','MiOS Dashboard.lnk',
    'MiOS Update.lnk','MiOS Pull.lnk','MiOS Agents.lnk','MiOS AI.lnk','MiOS System Monitor.lnk'
)
`$shortcutDirs = @(`$DESK, `$S,
    'C:\ProgramData\Microsoft\Windows\Start Menu\Programs\MiOS',
    'C:\ProgramData\Microsoft\Windows\Start Menu\Programs\podman-MiOS-DEV',
    (Join-Path `$env:APPDATA 'Microsoft\Windows\Start Menu\Programs\MiOS'),
    (Join-Path `$env:APPDATA 'Microsoft\Windows\Start Menu\Programs\podman-MiOS-DEV'),
    (Join-Path `$env:USERPROFILE 'OneDrive\Desktop')
) | Where-Object { `$_ -and (Test-Path -LiteralPath `$_) } | Sort-Object -Unique
foreach (`$dir in `$shortcutDirs) {
    foreach (`$ln in `$lnkNames) {
        `$lp = Join-Path `$dir `$ln
        if (Test-Path -LiteralPath `$lp) {
            try { Remove-Item -LiteralPath `$lp -Force -ErrorAction SilentlyContinue } catch {}
        }
    }
    if (`$dir -match 'Start Menu\\Programs\\MiOS$') {
        `$linuxAppsSub = Join-Path `$dir 'Linux Apps'
        if (Test-Path -LiteralPath `$linuxAppsSub) {
            try { Remove-Item -LiteralPath `$linuxAppsSub -Recurse -Force -ErrorAction SilentlyContinue } catch {}
        }
    }
    # If dir is the MiOS Start Menu folder and now empty, remove it
    if (`$dir -match 'Start Menu\\Programs\\MiOS$') {
        if ((Get-ChildItem -LiteralPath `$dir -Force -ErrorAction SilentlyContinue | Measure-Object).Count -eq 0) {
            try { Remove-Item -LiteralPath `$dir -Force -ErrorAction SilentlyContinue } catch {}
        }
    }
}

# 10. AppUserModelID HKCU registrations
Write-Host '  [11/13] Removing AppUserModelID registrations...' -ForegroundColor Cyan
foreach (`$aumKey in @('HKCU:\Software\Classes\AppUserModelId\MiOS.Workstation',
                       'HKLM:\Software\Classes\AppUserModelId\MiOS.Workstation')) {
    if (Test-Path -LiteralPath `$aumKey) {
        try { Remove-Item -LiteralPath `$aumKey -Recurse -Force -ErrorAction SilentlyContinue } catch {}
    }
}

# 11. podman-machine state symlinks
Write-Host '  [12/13] Removing podman-machine state symlinks...' -ForegroundColor Cyan
foreach (`$pmLink in @(
    (Join-Path `$env:LOCALAPPDATA 'containers\podman\machine'),
    (Join-Path `$env:USERPROFILE  '.local\share\containers\podman\machine'),
    'C:\ProgramData\containers\podman\machine'
)) {
    if (Test-Path -LiteralPath `$pmLink) {
        try {
            `$item = Get-Item -LiteralPath `$pmLink -Force -ErrorAction SilentlyContinue
            if (`$item.LinkType -eq 'SymbolicLink' -or `$item.LinkType -eq 'Junction' -or `$item.Target) {
                Remove-Item -LiteralPath `$pmLink -Force -ErrorAction SilentlyContinue
            }
        } catch {}
    }
}

# 12. MIOS_* + BTOP_CONFIG_DIR environment variables
Write-Host '  [13/17] Removing MIOS_* + BTOP_CONFIG_DIR environment variables...' -ForegroundColor Cyan
foreach (`$scope in @('User','Machine')) {
    try {
        `$envKey = if (`$scope -eq 'User') { 'HKCU:\Environment' }
                   else { 'HKLM:\System\CurrentControlSet\Control\Session Manager\Environment' }
        if (Test-Path -LiteralPath `$envKey) {
            (Get-Item -LiteralPath `$envKey).Property | Where-Object { `$_ -match '^(MIOS_|MiOS_|BTOP_CONFIG_DIR$)' } |
                ForEach-Object { try { Remove-ItemProperty -LiteralPath `$envKey -Name `$_ -ErrorAction SilentlyContinue } catch {} }
        }
    } catch {}
}

# 13. HKCU\Run autostart entries (MiOS-GuiWatch background daemon) + scheduled tasks
Write-Host '  [14/17] Removing HKCU\Run autostart entries + scheduled tasks...' -ForegroundColor Cyan
foreach (`$runVal in @('MiOS-GuiWatch','MiOS','MiOSGuiWatch','MiOS-Autostart')) {
    try { Remove-ItemProperty -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name `$runVal -ErrorAction SilentlyContinue } catch {}
}
# Kill any running mios-gui-watch.ps1 pwsh process (it auto-resizes WSLg
# windows; without this it'd survive uninstall and keep polling).
try {
    Get-CimInstance Win32_Process -Filter "Name = 'pwsh.exe'" -ErrorAction SilentlyContinue |
        Where-Object { `$_.CommandLine -match 'mios-gui-watch' } |
        ForEach-Object { try { Stop-Process -Id `$_.ProcessId -Force -ErrorAction SilentlyContinue } catch {} }
} catch {}
try {
    foreach (`$proc in @('MiOS-Wallpaper','MiOS-Wallpaper-Service','MiOS-Launcher','MiOS-iGPU-Server')) {
        Get-Process -Name `$proc -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    foreach (`$svc in @('MiOS-Wallpaper-Service','MiOS-iGPU-Server')) {
        if (Get-Service -Name `$svc -ErrorAction SilentlyContinue) { Stop-Service `$svc -Force -ErrorAction SilentlyContinue; & sc.exe delete `$svc *> `$null }
    }
    if (Get-Command Unregister-ScheduledTask -ErrorAction SilentlyContinue) {
        foreach (`$tn in @('MiOS-Autostart','MiOS-Resume-Bootstrap','MiOS-WSL-KeepAlive','MiOS-WSL-Session','MiOS-iGPU-Server')) {
            Unregister-ScheduledTask -TaskName `$tn -Confirm:`$false -ErrorAction SilentlyContinue
        }
    }
    if (Get-Command Remove-NetFirewallRule -ErrorAction SilentlyContinue) {
        foreach (`$fw in @('MiOS - igpu-llm','MiOS - ai-node','MiOS')) {
            Remove-NetFirewallRule -DisplayName `$fw -ErrorAction SilentlyContinue
        }
    }
    foreach (`$rk in @('HKLM:\SOFTWARE\MiOS','HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MiOS')) {
        if (Test-Path -LiteralPath `$rk) { Remove-Item -LiteralPath `$rk -Recurse -Force -ErrorAction SilentlyContinue }
    }
    if (Test-Path -LiteralPath 'HKCU:\Control Panel\Cursors\Schemes') {
        (Get-Item -LiteralPath 'HKCU:\Control Panel\Cursors\Schemes').Property | Where-Object { `$_ -like '*Bibata*' -or `$_ -like '*MiOS*' } |
            ForEach-Object { Remove-ItemProperty -LiteralPath 'HKCU:\Control Panel\Cursors\Schemes' -Name `$_ -Force -ErrorAction SilentlyContinue }
    }
} catch {}
try {
    `$stagedAutostart = Join-Path `$env:ProgramData 'MiOS\mios-autostart.ps1'
    if (Test-Path `$stagedAutostart) {
        Remove-Item -Path `$stagedAutostart -Force -ErrorAction SilentlyContinue
    }
} catch {}

# 14. Windows Defender exclusions (added by Add-MiosDefenderExclusions)
Write-Host '  [15/17] Removing Windows Defender exclusions...' -ForegroundColor Cyan
try {
    if (Get-Command Remove-MpPreference -ErrorAction SilentlyContinue) {
        foreach (`$excPath in @('M:\','M:\MiOS','M:\MiOS\bin','M:\MiOS\repo',(Join-Path `$env:LOCALAPPDATA 'Microsoft\WinGet'),`$env:TEMP)) {
            try { Remove-MpPreference -ExclusionPath `$excPath -ErrorAction SilentlyContinue } catch {}
        }
        foreach (`$excProc in @('pwsh.exe','wsl.exe','wslservice.exe','podman.exe','msrdc.exe')) {
            try { Remove-MpPreference -ExclusionProcess `$excProc -ErrorAction SilentlyContinue } catch {}
        }
    }
} catch {}

# 15. /etc/skel and Add/Remove Programs final cleanup (any stragglers)
# (covered by step 4 + 9; explicit re-pass here in case a partial install left both states)
Write-Host '  [16/17] Final HKCU\Uninstall\MiOS sweep + stale icon dir...' -ForegroundColor Cyan
try { Remove-Item -LiteralPath `$K -Recurse -Force -ErrorAction SilentlyContinue } catch {}
try { Remove-Item -LiteralPath (Join-Path `$I 'icons') -Recurse -Force -ErrorAction SilentlyContinue } catch {}

Write-Host '  [17/17] Reformatting M:\ partition (MIOS-DEV label)...' -ForegroundColor Cyan
try {
    `$mVol = Get-Volume -DriveLetter M -ErrorAction SilentlyContinue
    if (`$mVol -and `$mVol.FileSystemLabel -match '^MIOS') {
        # Stop any process holding handles into M:\ first
        try {
            Get-Process | Where-Object {
                try { `$_.Path -and `$_.Path -like 'M:\*' } catch { `$false }
            } | ForEach-Object { try { Stop-Process -Id `$_.Id -Force -ErrorAction SilentlyContinue } catch {} }
        } catch {}
        if (-not `$Quiet) {
            `$ans = Read-Host "  M: drive will be FULLY FORMATTED (label MIOS-DEV). Type 'format' to confirm"
            if (`$ans -eq 'format') {
                Format-Volume -DriveLetter M -FileSystem NTFS -NewFileSystemLabel 'MIOS-DEV' -Force -Confirm:`$false -ErrorAction Stop | Out-Null
                Write-Host '  [+] M:\ reformatted (NTFS, label MIOS-DEV, empty).' -ForegroundColor Green
            } else {
                Write-Host '  M:\ format SKIPPED (operator did not confirm).' -ForegroundColor Yellow
            }
        } else {
            # -Quiet mode: format without prompt (called from auto-reap)
            Format-Volume -DriveLetter M -FileSystem NTFS -NewFileSystemLabel 'MIOS-DEV' -Force -Confirm:`$false -ErrorAction Stop | Out-Null
            Write-Host '  [+] M:\ reformatted (NTFS, label MIOS-DEV, empty) [-Quiet].' -ForegroundColor Green
        }
    } else {
        Write-Host '  M:\ not present or label != MIOS-DEV; skipping format (safety guard).' -ForegroundColor DarkGray
    }
} catch {
    Write-Host "  [!] M:\ format failed: `$(`$_.Exception.Message)" -ForegroundColor Yellow
}

Write-Host ''
if (`$Purge) {
    Write-Host "  'MiOS' fully removed (zero-state). Per-user config at `$C also purged." -ForegroundColor Green
} else {
    Write-Host "  'MiOS' removed. Per-user config at `$C preserved." -ForegroundColor Green
    Write-Host "  Run with -Purge to also remove per-user config." -ForegroundColor DarkGray
}
"@ | Set-Content $uninstSc -Encoding UTF8
    Log-Ok "uninstall.ps1 written (13-category cleanup, mirrors Get-MiOS.ps1 Invoke-MiOSFullReap)"
    End-Phase $script:AppRegPhaseId

    Start-Phase 9
    if ($DeployPipeline) {
        Log-Ok "Skipping Phase 9 container build (-DeployPipeline requested)"
        End-Phase 9
        Invoke-DeployPipeline -HW $HW
    } else {
        $rc = Invoke-WslBuild -Distro $BuilderDistro -BaseImage $HW.BaseImage `
                              -AiModel $MiosAiModel -EmbedModel $MiosAiEmbedModel `
                              -BakeModels $MiosBakeModels `
                              -MiosUser $MiosUser -MiosHostname $MiosHostname
        if ($rc -eq 0) {
            End-Phase 9
            Invoke-DeployPipeline -HW $HW
        } else { End-Phase 9 -Fail; $ExitCode = $rc }
    }

# end full-install branch

} catch {
    $ExitCode = 1   # set FIRST -- must be reached even if Show-Dashboard below also fails
    $errMsg = "$_"
    Write-Log "FATAL: $errMsg" "ERROR"
    $script:CurStep = "FATAL: $($errMsg.Substring(0,[math]::Min($errMsg.Length,120)))"
    if ($script:CurPhase -ge 0 -and $script:CurPhase -lt $script:PhStat.Count -and $script:PhStat[$script:CurPhase] -eq 1) {
        try { End-Phase $script:CurPhase -Fail } catch {}
    }
    Show-Dashboard -Force
} finally {
    $_installerRunning.Dispose()
    # Drain stdout + Install-MiosLauncher's still-flushing log lines
    # before the final summary writes -- avoids the success-box-rows-
    # racing-with-launcher-tails rendering issue.
    try { [Console]::Out.Flush() } catch {}
    Start-Sleep -Milliseconds 500

    $totalTime = fmtSpan ([datetime]::Now - $script:ScriptStart)
    Write-Host ""
    if ($ExitCode -eq 0) {
        if (-not $BootstrapOnly) {
            # Plain-text summary (no box drawing). The previous boxed
            # success summary was racing with Install-MiosLauncher's tail
            # log lines and producing fragmented output. Plain Write-Host
            # lines can't be partially overwritten by stragglers.
            Write-Host "  MiOS bootstrap complete." -ForegroundColor Green
            Write-Host "    Total time:   $totalTime"   -ForegroundColor DarkGray
            Write-Host "    Dev distro:   $BuilderDistro" -ForegroundColor DarkGray
            Write-Host "    Logs:         $MiosLogDir" -ForegroundColor DarkGray
            Write-Host ""
            Write-Host "  Next steps (run in any MiOS terminal):" -ForegroundColor Cyan
            Write-Host "    mios-build    full OCI image build inside MiOS-DEV" -ForegroundColor White
            Write-Host "    mios-config   open mios.toml configurator"          -ForegroundColor White
            Write-Host "    mios-dev      enter the dev distro shell"           -ForegroundColor White
            Write-Host "    mios-help     full command list"                    -ForegroundColor White
        }
    } else {
        Write-Host "  MiOS bootstrap FAILED (exit $ExitCode)" -ForegroundColor Red
        Write-Host "    Errors: $($script:ErrCount)" -ForegroundColor Yellow
        Write-Host "    Log:    $LogFile" -ForegroundColor Yellow
    }
    Write-Host ""
    Write-Log "auto-chain gate: ExitCode=$ExitCode Unattended=$Unattended MIOS_NO_AUTO_CHAIN='$($env:MIOS_NO_AUTO_CHAIN)'"
    if ($ExitCode -eq 0 -and -not $Unattended -and -not $env:MIOS_NO_AUTO_CHAIN) {
        Write-Log "auto-chain: gate open; resolving dev distro"
        $devDistro = $null
        try {
            $wslList = (& wsl.exe -l -q 2>$null) -split "`r?`n" |
                       ForEach-Object { ($_ -replace [char]0,'').Trim() } |
                       Where-Object { $_ }
            foreach ($c in @('MiOS-DEV','podman-MiOS-DEV','MiOS-BUILDER','podman-MiOS-BUILDER')) {
                if ($wslList -contains $c) { $devDistro = $c; break }
            }
        } catch {}
        Write-Log "auto-chain: resolved dev distro = '$devDistro'"
        if ($devDistro) {
            # The MiOS login (Get-MiosLinuxLogin); a guest without a usable one runs the driver as root.
            $resolvedUser = 'root'
            try { $resolvedUser = Get-MiosLinuxLogin $devDistro } catch { Write-Log "auto-chain: $($_.Exception.Message); running the driver as root" "WARN" }
            Write-Log "auto-chain: resolved user = '$resolvedUser'"
            Write-Host "  -> Launching $devDistro (--user $resolvedUser) to run mios-build-driver..." -ForegroundColor Cyan
            Write-Host "     Output streams below; the OCI build runs inside MiOS-DEV." -ForegroundColor DarkGray
            Write-Host ""

            $localDriver = Join-Path $script:MiosRepoDir 'usr\libexec\mios\mios-build-driver'
            Write-Log "auto-chain: localDriver = '$localDriver' exists=$(Test-Path -LiteralPath $localDriver)"
            if (-not (Test-Path -LiteralPath $localDriver)) {
                Write-Log "auto-chain: ABORT -- mios-build-driver not found" "WARN"
                Write-Host "  [!] mios-build-driver not found at $localDriver" -ForegroundColor Yellow
                Write-Host "      Re-run the bootstrap; Phase 2 should have cloned mios.git." -ForegroundColor DarkGray
            } else {
                # Convert drive:\path\to\file -> /mnt/<drive>/path/to/file (WSL automount).
                $wslDriver = '/mnt/' + $localDriver.Substring(0, 1).ToLower() + ($localDriver.Substring(2) -replace '\\','/')
                $automountOk = $false
                try {
                    & wsl.exe -d $devDistro --user root -- test -r $wslDriver 2>$null
                    if ($LASTEXITCODE -eq 0) { $automountOk = $true }
                } catch {}
                Write-Log "auto-chain: wslDriver = '$wslDriver' automountOk=$automountOk"
                if (-not $automountOk) {
                    Write-Log "auto-chain: ABORT -- /mnt/m/ not readable inside $devDistro" "WARN"
                    Write-Host "  [!] /mnt/m/ not readable inside $devDistro (automount disabled?)" -ForegroundColor Yellow
                    Write-Host "      Manually run inside $devDistro :  bash $wslDriver" -ForegroundColor DarkGray
                } else {
                    # Exec the driver. As root, no sudo needed (avoids
                    # PAM/sudoers edge cases inside rootful machine-os).
                    Write-Log "auto-chain: EXEC bash $wslDriver inside $devDistro as $resolvedUser"
                    if ($resolvedUser -eq 'root') {
                        & wsl.exe -d $devDistro --user root -- bash -lc "exec bash $wslDriver"
                    } else {
                        & wsl.exe -d $devDistro --user $resolvedUser -- bash -lc "exec sudo bash $wslDriver"
                    }
                    Write-Log "auto-chain: driver exited with code $LASTEXITCODE"
                }
            }
        } else {
            Write-Log "auto-chain: ABORT -- no dev distro found in WSL list" "WARN"
        }
    } else {
        Write-Log "auto-chain: SKIPPED (gate closed)"
    }
    # Stop the background heartbeat runspace cleanly before exit. There is
    # no transcript to close (the unified log is written directly via
    # [IO.File]::AppendAllText), so dashboard frames never reach the log.
    try {
        $script:DashSync.Running = $false
        [System.Threading.Thread]::Sleep(200)   # let background loop exit its Sleep(120)
        if ($script:BgPs)  { try { $script:BgPs.Stop() }    catch {}; try { $script:BgPs.Dispose() }  catch {} }
        if ($script:BgRs)  { try { $script:BgRs.Close() }   catch {} }
    } catch {}
    # Merge raw build output (BuildDetailLog) into the unified log so a
    # post-mortem reader has a single file with the full picture.
    if (Test-Path $BuildDetailLog) {
        try {
            [System.IO.File]::AppendAllText($LogFile, "`n`n---- BUILD OUTPUT ----`n", [Text.Encoding]::UTF8)
            $detail = [System.IO.File]::ReadAllText($BuildDetailLog, [Text.Encoding]::UTF8)
            [System.IO.File]::AppendAllText($LogFile, $detail, [Text.Encoding]::UTF8)
            Remove-Item $BuildDetailLog -Force -ErrorAction SilentlyContinue
        } catch {}
    }
    # Inject unified log into OCI image at /usr/share/mios/build-log.txt
    if ($ExitCode -eq 0) {
        try {
            $cid = (& podman create localhost/mios:latest 2>$null) -join ""
            if ($LASTEXITCODE -eq 0 -and $cid.Trim()) {
                $cid = $cid.Trim()
                & podman cp $LogFile "${cid}:/usr/share/mios/build-log.txt" 2>$null
                & podman commit --quiet $cid localhost/mios:latest 2>$null | Out-Null
                & podman rm -f $cid 2>$null | Out-Null
            }
        } catch {}
    }
    exit $ExitCode
}
