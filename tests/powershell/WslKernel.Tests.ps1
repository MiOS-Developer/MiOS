# AI-hint: Pester unit tests for build-mios.ps1 Set-MiosWslKernel -- mios.toml [wsl2.kernel] mode "kernel" on the Windows host: the MiOS WSL kernel MiOS-DEV installed is copied under %LOCALAPPDATA%\<windows_dir>\<release>\ and checked against its manifest sha256, .wslconfig kernel= / kernelModules= point at it with the prior values recorded once, -Revert (or any other mode) restores them, every other .wslconfig line is kept, a bad copy changes nothing, and mode "modules" is a no-op. Runs against TestDrive only: no .wslconfig, WSL or LOCALAPPDATA of the host is read or written.
# AI-related: build-mios.ps1, usr/share/mios/mios.toml [wsl2.kernel], tools/native/mios-gen/src/wsl_kernel.rs, usr/share/doc/mios/wsl-kms.md
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).ProviderPath
    $build = Join-Path $script:RepoRoot 'build-mios.ps1'
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($build, [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    # Only the functions under test are taken from build-mios.ps1; its top level never runs here.
    foreach ($name in 'Get-MiosWslKernelConfigValues', 'Get-MiosWslKernelConfigLines', 'Set-MiosWslKernel') {
        $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
        if (-not $fn) { throw "build-mios.ps1 defines no $name" }
        . ([scriptblock]::Create(($fn.Extent.Text -replace "^function $name", "function script:$name")))
    }
    $script:Toml = @{}
    $script:Logs = New-Object System.Collections.Generic.List[string]
    function script:Get-MiosTomlValue {
        param([string]$Section, [string]$Key, [AllowEmptyString()]$Default)
        $k = "$Section.$Key"
        if ($script:Toml.ContainsKey($k)) { return $script:Toml[$k] }
        return $Default
    }
    function script:Log-Ok([string]$T) { $script:Logs.Add($T) }
    function script:Log-Info([string]$T) { $script:Logs.Add($T) }

    $script:Release = '6.18.64.1-microsoft-standard-WSL2-mios'
    function script:New-KernelCase {
        param([string]$Name, [string]$WslConfigText = "[wsl2]`nmemory=16GB`nkernelCommandLine=page_reporting.page_reporting_order=0`n`n[experimental]`nsparseVhd=true`n", [switch]$BadSha)
        $case = Join-Path $TestDrive $Name
        $store = Join-Path $case 'store'
        $src = Join-Path $store $script:Release
        $null = New-Item -ItemType Directory -Force -Path $src, (Join-Path $case 'appdata'), (Join-Path $case 'home')
        [IO.File]::WriteAllText((Join-Path $src 'bzImage'), 'kernel-image')
        [IO.File]::WriteAllText((Join-Path $src 'modules.vhdx'), 'modules-vhd')
        $sha = { param($p) (Get-FileHash -Algorithm SHA256 -LiteralPath $p).Hash.ToLowerInvariant() }
        $manifest = [ordered]@{
            object = 'mios.wsl_kernel.build'; mode = 'kernel'; release = $script:Release
            artifacts = [ordered]@{ bzImage = (& $sha (Join-Path $src 'bzImage')); 'modules.vhdx' = (& $sha (Join-Path $src 'modules.vhdx')) }
        }
        if ($BadSha) { $manifest.artifacts.bzImage = ('0' * 64) }
        [IO.File]::WriteAllText((Join-Path $src 'manifest.json'), ($manifest | ConvertTo-Json -Depth 4))
        $cfg = Join-Path $case 'home/.wslconfig'
        if ($WslConfigText) { [IO.File]::WriteAllText($cfg, $WslConfigText) }
        [pscustomobject]@{ Store = $store; Base = (Join-Path $case 'appdata'); WslConfig = $cfg
            Root = (Join-Path (Join-Path $case 'appdata') ('MiOS/wsl-kernel' -replace '/', [IO.Path]::DirectorySeparatorChar)) }
    }
    function script:Invoke-Kernel([Parameter(Mandatory)]$Case, [switch]$Revert) {
        Set-MiosWslKernel -StoreRoot $Case.Store -Base $Case.Base -WslConfig $Case.WslConfig -Revert:$Revert
    }
}

Describe 'build-mios.ps1 Set-MiosWslKernel ([wsl2.kernel] mode "kernel" on the Windows host)' {
    BeforeEach {
        $script:Toml = @{ 'wsl2.kernel.windows_dir' = 'MiOS/wsl-kernel'; 'wsl2.kernel.mode' = 'kernel'; 'wsl2.kernel.store_dir' = '/var/lib/mios/wsl-kernel' }
        $script:Logs.Clear()
    }

    It 'leaves .wslconfig alone in mode "modules": MiOS-DEV loads vkms into Microsoft''s kernel' {
        $script:Toml['wsl2.kernel.mode'] = 'modules'
        $c = New-KernelCase -Name 'modules-noop'
        $before = [IO.File]::ReadAllText($c.WslConfig)
        $r = Invoke-Kernel -Case $c
        $r.Changed | Should -BeFalse
        [IO.File]::ReadAllText($c.WslConfig) | Should -Be $before
        Test-Path -LiteralPath $c.Root | Should -BeFalse
    }

    It 'copies the checked kernel, records the prior values once and points kernel= / kernelModules= at it, keeping every other line' {
        $c = New-KernelCase -Name 'install'
        $r = Invoke-Kernel -Case $c
        $r.Changed | Should -BeTrue
        $kernel = Join-Path (Join-Path $c.Root $script:Release) 'bzImage'
        $modules = Join-Path (Join-Path $c.Root $script:Release) 'modules.vhdx'
        [IO.File]::ReadAllText($kernel) | Should -Be 'kernel-image'
        $lines = [IO.File]::ReadAllLines($c.WslConfig)
        $lines | Should -Contain ('kernel=' + ($kernel -replace '\\', '\\'))
        $lines | Should -Contain ('kernelModules=' + ($modules -replace '\\', '\\'))
        $lines | Should -Contain 'memory=16GB'
        $lines | Should -Contain 'kernelCommandLine=page_reporting.page_reporting_order=0'
        $lines | Should -Contain 'sparseVhd=true'
        # Both keys sit in [wsl2], never in [experimental].
        $exp = [array]::IndexOf($lines, '[experimental]')
        [array]::IndexOf($lines, ('kernel=' + ($kernel -replace '\\', '\\'))) | Should -BeLessThan $exp
        # BOM-free UTF-8, as every other .wslconfig writer.
        $bytes = [IO.File]::ReadAllBytes($c.WslConfig)
        ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) | Should -BeFalse
        $rec = Get-Content -LiteralPath (Join-Path $c.Root 'wslconfig-kernel.json') -Raw | ConvertFrom-Json
        [string]$rec.kernel | Should -Be ''
        [string]$rec.kernelModules | Should -Be ''
        # A second run is idempotent and keeps the first record.
        (Invoke-Kernel -Case $c).Changed | Should -BeFalse
        $rec2 = Get-Content -LiteralPath (Join-Path $c.Root 'wslconfig-kernel.json') -Raw | ConvertFrom-Json
        [string]$rec2.kernel | Should -Be ''
        @($script:Logs | Where-Object { $_ -match 'operator''s step' }).Count | Should -Be 1
    }

    It 'restores the operator''s own kernel on -Revert and when the mode leaves "kernel"' {
        $own = "[wsl2]`nkernel=C:\\Kernels\\my-bzImage`nmemory=8GB`n"
        $c = New-KernelCase -Name 'revert' -WslConfigText $own
        (Invoke-Kernel -Case $c).Changed | Should -BeTrue
        (Get-Content -LiteralPath (Join-Path $c.Root 'wslconfig-kernel.json') -Raw | ConvertFrom-Json).kernel | Should -Be 'C:\Kernels\my-bzImage'
        $r = Invoke-Kernel -Case $c -Revert
        $r.Changed | Should -BeTrue
        $r.Kernel | Should -Be 'C:\Kernels\my-bzImage'
        $lines = [IO.File]::ReadAllLines($c.WslConfig)
        $lines | Should -Contain 'kernel=C:\\Kernels\\my-bzImage'
        @($lines | Where-Object { $_ -like 'kernelModules=*' }).Count | Should -Be 0
        $lines | Should -Contain 'memory=8GB'
        Test-Path -LiteralPath (Join-Path $c.Root 'wslconfig-kernel.json') | Should -BeFalse
        # Install again, then switch the SSOT back to modules: the record restores itself.
        (Invoke-Kernel -Case $c).Changed | Should -BeTrue
        $script:Toml['wsl2.kernel.mode'] = 'modules'
        (Invoke-Kernel -Case $c).Changed | Should -BeTrue
        [IO.File]::ReadAllLines($c.WslConfig) | Should -Contain 'kernel=C:\\Kernels\\my-bzImage'
        # Nothing recorded: a revert changes nothing.
        (Invoke-Kernel -Case $c -Revert).Changed | Should -BeFalse
    }

    It 'refuses a copy that does not match its manifest and leaves .wslconfig unchanged' {
        $c = New-KernelCase -Name 'bad-sha' -BadSha
        $before = [IO.File]::ReadAllText($c.WslConfig)
        { Invoke-Kernel -Case $c } | Should -Throw '*does not match its manifest sha256*'
        [IO.File]::ReadAllText($c.WslConfig) | Should -Be $before
        Test-Path -LiteralPath (Join-Path (Join-Path $c.Root $script:Release) 'bzImage') | Should -BeFalse
    }

    It 'refuses a windows_dir that leaves %LOCALAPPDATA% and a store with no kernel' {
        $script:Toml['wsl2.kernel.windows_dir'] = 'MiOS/../..'
        $c = New-KernelCase -Name 'escape'
        { Invoke-Kernel -Case $c } | Should -Throw '*windows_dir*'
        $script:Toml['wsl2.kernel.windows_dir'] = 'MiOS/wsl-kernel'
        $empty = Join-Path $TestDrive 'empty-store'
        $null = New-Item -ItemType Directory -Force -Path $empty
        { Set-MiosWslKernel -StoreRoot $empty -Base $c.Base -WslConfig $c.WslConfig } | Should -Throw '*no installed MiOS WSL kernel*'
    }

    It 'writes kernel= and kernelModules= into a .wslconfig that has no [wsl2] yet' {
        $out = Get-MiosWslKernelConfigLines -Lines @('[experimental]', 'sparseVhd=true') -Kernel 'C:\K\bzImage' -Modules 'C:\K\modules.vhdx'
        $out | Should -Be @('[experimental]', 'sparseVhd=true', '[wsl2]', 'kernel=C:\\K\\bzImage', 'kernelModules=C:\\K\\modules.vhdx')
        (Get-MiosWslKernelConfigValues -Lines $out).kernel | Should -Be 'C:\K\bzImage'
        $cleared = Get-MiosWslKernelConfigLines -Lines $out -Kernel '' -Modules ''
        $cleared | Should -Be @('[experimental]', 'sparseVhd=true', '[wsl2]')
    }
}
