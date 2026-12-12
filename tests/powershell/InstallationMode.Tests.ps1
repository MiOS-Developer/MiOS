# AI-hint: Pester tests: Get-MiOS.ps1 resolves the installation mode and the -Action bootstrap repo fetch (URL and checkout path) from the SSOT.
Describe 'MiOS SSOT installation mode' {
    BeforeAll {
        $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\..\Get-MiOS.ps1'))
        $start = $source.IndexOf('$installMode = Get-MiosTomlValue')
        $end = $source.IndexOf('if ($Unattended)', $start)
        if ($start -lt 0 -or $end -le $start) { throw 'Actual installer mode dispatch is missing' }
        $script:ModeDispatch = [scriptblock]::Create($source.Substring($start, $end - $start))
        function Invoke-TestInstallationMode([string]$Mode, [bool]$ForceFull = $false) {
            $forwardArgs = @()
            $FullBuild = $ForceFull
            function Get-MiosTomlValue { param($Section,$Key,$Default) return $Mode }
            . $script:ModeDispatch
            return $forwardArgs
        }
    }
    It 'runs the full pipeline when the user SSOT selects full' {
        @(Invoke-TestInstallationMode 'full') | Should -Contain '-FullBuild'
    }
    It 'respects an explicit bootstrap-only SSOT selection' {
        @(Invoke-TestInstallationMode 'bootstrap') | Should -Contain '-BootstrapOnly'
    }
    It 'lets the explicit full-build switch override bootstrap mode' {
        @(Invoke-TestInstallationMode 'bootstrap' $true) | Should -Contain '-FullBuild'
    }
    It 'rejects invalid selections instead of claiming installation' {
        { Invoke-TestInstallationMode 'unknown-mode' } | Should -Throw '*windows_install_mode*'
    }
}

Describe 'MiOS -Action bootstrap repo fetch' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '..\..\Get-MiOS.ps1'
        $ast = [Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        foreach ($name in @('Ensure-MiosBootstrapRepo', 'Get-MiosWindowsBootstrapRoot', 'Get-MiosWindowsInstallRoot')) {
            $fn = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
            if (-not $fn) { throw ('Missing source function: ' + $name) }
            . ([scriptblock]::Create($fn.Extent.Text))
        }
        $script:SsotUrl = 'https://github.com/mios-ssot-test/mios-bootstrap.git'
        # Mirrors the real reader's contract: -Section, -Key and -Default are all mandatory.
        function Get-MiosTomlValue {
            param([Parameter(Mandatory)] [string]$Section,
                  [Parameter(Mandatory)] [string]$Key,
                  [Parameter(Mandatory)] [AllowEmptyString()] $Default)
            $script:TomlCalls += , @{ Section = $Section; Key = $Key }
            if ($Section -eq 'bootstrap' -and $Key -eq 'bootstrap_repo') { return $script:SsotUrl }
            return $Default
        }
        function git {
            $script:GitArgs = @($args)
            $target = [string]$args[-1]
            $sentinel = Join-Path $target 'field\autounattend\Build-MiOSXboxISO.ps1'
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $sentinel) | Out-Null
            Set-Content -LiteralPath $sentinel -Value '#'
        }
        function Test-MiosElevated { return $true }
        function Invoke-WebRequest { throw 'The archive fallback must not run when git clone succeeds' }
    }
    BeforeEach {
        $script:TomlCalls = @()
        $script:GitArgs = @()
        $RepoUrl = 'https://github.com/mios-param-test/mios-bootstrap.git'
        $Branch = 'main'
        $RepoDir = Join-Path $TestDrive ('checkout-' + [guid]::NewGuid().ToString('N'))
    }
    It 'reads the clone URL from [bootstrap].bootstrap_repo with an explicit -Section' {
        Ensure-MiosBootstrapRepo | Out-Null
        $calls = @($script:TomlCalls | Where-Object { $_.Key -eq 'bootstrap_repo' })
        $calls.Count | Should -Be 1 -Because 'Get-MiosTomlValue must be called with -Section bootstrap -Key bootstrap_repo'
        $calls[0].Section | Should -Be 'bootstrap'
    }
    It 'clones the SSOT URL into a filesystem path, never a URL' {
        $result = Ensure-MiosBootstrapRepo
        $script:GitArgs[0] | Should -Be 'clone'
        $script:GitArgs[-2] | Should -Be $script:SsotUrl
        $script:GitArgs[-1] | Should -Be $RepoDir
        $script:GitArgs[-1] | Should -Not -Match '://'
        $result | Should -Be $RepoDir
    }
    It 'defaults the checkout to the canonical bootstrap root when -RepoDir is empty' {
        $RepoDir = ''
        $SystemDrive = Join-Path $TestDrive ('drive-' + [guid]::NewGuid().ToString('N'))
        $env:SystemDrive, $savedDrive = $SystemDrive, $env:SystemDrive
        try {
            $result = Ensure-MiosBootstrapRepo
        } finally { $env:SystemDrive = $savedDrive }
        $result | Should -Be (Join-Path $SystemDrive 'mios-bootstrap')
        $script:GitArgs[-1] | Should -Be $result
    }
    It 'refuses a URL handed in as the checkout directory' {
        { Ensure-MiosBootstrapRepo -TargetDir $script:SsotUrl } | Should -Throw '*filesystem path, not a URL*'
        $script:GitArgs.Count | Should -Be 0
    }
}
