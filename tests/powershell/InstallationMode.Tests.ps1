# AI-hint: Pester tests: Get-MiOS.ps1 resolves the installation mode, the WSL update channel and the -Action bootstrap repo fetch (URL and checkout path) from the SSOT.
Describe 'MiOS SSOT installation mode' {
    BeforeAll {
        $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\..\Get-MiOS.ps1'))
        $start = $source.IndexOf('$installMode = Get-MiosTomlValue')
        $end = $source.IndexOf('if ($Unattended)', $start)
        if ($start -lt 0 -or $end -le $start) { throw 'Actual installer mode dispatch is missing' }
        $script:ModeDispatch = [scriptblock]::Create($source.Substring($start, $end - $start))
        function Invoke-TestInstallationMode([string]$Mode, [bool]$ForceFull = $false, [bool]$StageBootstrap = $false, [bool]$StageBuild = $false) {
            $forwardArgs = @()
            $FullBuild = $ForceFull
            $BootstrapOnly = $StageBootstrap
            $BuildOnly = $StageBuild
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
    It 'lets -BootstrapOnly stop after the bootstrap stage even when the SSOT selects full' {
        @(Invoke-TestInstallationMode 'full' $false $true) | Should -Be @('-BootstrapOnly')
    }
    It 'lets -BuildOnly skip the bootstrap stage and run the build' {
        @(Invoke-TestInstallationMode 'bootstrap' $false $false $true) | Should -Be @('-BuildOnly')
    }
    It 'rejects invalid selections instead of claiming installation' {
        { Invoke-TestInstallationMode 'unknown-mode' } | Should -Throw '*windows_install_mode*'
    }
}

Describe 'MiOS SSOT WSL update channel' {
    BeforeAll {
        $tokens = $null; $errs = $null
        $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot '..\..\Get-MiOS.ps1'), [ref]$tokens, [ref]$errs)
        if ($errs.Count) { throw 'Get-MiOS.ps1 does not parse' }
        function Get-SourceFunction([string]$Name) {
            $found = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $Name }, $true))
            if ($found.Count -ne 1) { throw "Get-MiOS.ps1 has no single function $Name" }
            return $found[0]
        }
        $script:UpdateDefinition = (Get-SourceFunction 'Update-MiosWslPackage').Extent.Text
        $script:FeaturesAst = (Get-SourceFunction 'Enable-MiOSWindowsFeatures').Body
        # Runs the real update function against a recording wsl.exe; nothing reaches a real WSL.
        function Invoke-TestWslUpdate($PreRelease) {
            $script:WslCalls = New-Object System.Collections.Generic.List[string]
            & {
                param($Definition, $Value)
                function Get-MiosTomlValue { param($Section, $Key, $Default)
                    if ($Section -ne 'bootstrap.prereqs' -or $Key -ne 'wsl_pre_release') { throw "Unexpected SSOT lookup $Section.$Key" }
                    if ($null -eq $Value) { return $Default } else { return $Value } }
                function wsl.exe { $script:WslCalls.Add(($args -join ' ')) }
                function Write-Host {}
                . ([scriptblock]::Create($Definition))
                Update-MiosWslPackage
            } $script:UpdateDefinition $PreRelease
            return @($script:WslCalls | Where-Object { $_ -like '--update*' })
        }
    }
    It 'runs plain wsl --update when the SSOT leaves wsl_pre_release unset (default off)' {
        $updates = @(Invoke-TestWslUpdate $null)
        $updates | Should -Be @('--update')
        ($updates -join ';') | Should -Not -BeLike '*--pre-release*'
    }
    It 'runs plain wsl --update when wsl_pre_release = false' {
        @(Invoke-TestWslUpdate $false) | Should -Be @('--update')
    }
    It 'adds --pre-release only when wsl_pre_release = true' {
        @(Invoke-TestWslUpdate $true) | Should -Be @('--update --pre-release')
    }
    It 'routes the elevated feature step through the SSOT-gated update, never a literal wsl --update' {
        $calls = @($script:FeaturesAst.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] }, $true))
        @($calls | Where-Object { $_.GetCommandName() -eq 'Update-MiosWslPackage' }).Count | Should -Be 1
        @($calls | Where-Object { $_.GetCommandName() -eq 'wsl.exe' -and $_.Extent.Text -match '--update' }).Count | Should -Be 0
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

Describe 'Get-MiOS.ps1 accepts what the bootstrap web door forwards' {
    BeforeAll {
        $entryPath = Join-Path $PSScriptRoot '..\..\Get-MiOS.ps1'
        $tokens = $null; $errors = $null
        $script:EntryAst = [Management.Automation.Language.Parser]::ParseFile($entryPath, [ref]$tokens, [ref]$errors)
        if (@($errors).Count -gt 0) { throw 'Get-MiOS.ps1 does not parse' }
        $script:EntryParams = @($script:EntryAst.ParamBlock.Parameters | ForEach-Object { $_.Name.VariablePath.UserPath })
        # bootstrap.ps1 (mios-bootstrap.git) forwards exactly these to Get-MiOS.ps1 on the irm | iex path.
        $script:Forwarded = @('FullBuild', 'BuildOnly', 'BootstrapOnly', 'Unattended')
        $bootstrapRoot = if ($env:MIOS_BOOTSTRAP_ROOT) { $env:MIOS_BOOTSTRAP_ROOT } else { 'C:\mios-bootstrap' }
        $bootstrapEntry = [IO.Path]::Combine($bootstrapRoot, 'bootstrap.ps1')
        if ([IO.File]::Exists($bootstrapEntry)) {
            # Also read the live forwarding side: every '-Name' literal appended to $forwardArgs.
            $bootAst = [Management.Automation.Language.Parser]::ParseFile($bootstrapEntry, [ref]$null, [ref]$null)
            $live = @($bootAst.FindAll({ param($n)
                $n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -eq '$forwardArgs' -and
                $n.Operator.ToString() -eq 'PlusEquals' -and $n.Right.Extent.Text -match "^'-\w+'$"
            }, $true) | ForEach-Object { $_.Right.Extent.Text.Trim("'").TrimStart('-') })
            $script:Forwarded = @($script:Forwarded + $live | Sort-Object -Unique)
        }
        function Get-EntryFunction([string]$Name) {
            $found = @($script:EntryAst.FindAll({ param($n)
                $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $Name }, $true))
            if ($found.Count -ne 1) { throw ('Missing or duplicate Get-MiOS.ps1 function: ' + $Name) }
            return [scriptblock]::Create($found[0].Extent.Text)
        }
        . (Get-EntryFunction 'Assert-MiosGetStageSwitches')
        . (Get-EntryFunction 'New-MiosGetChildArguments')
        # The real entry header: its param block (with attributes), the forwarded-argument
        # mapper and the actual folding statements up to the stage assertion. Nothing else runs.
        $source = $script:EntryAst.Extent.Text
        $foldStart = $source.IndexOf('$_forwardedSwitches = ConvertFrom-MiosForwardedArguments')
        $foldEnd = $source.IndexOf('Assert-MiosGetStageSwitches -Action $Action', $foldStart)
        if ($foldStart -lt 0 -or $foldEnd -le $foldStart) { throw 'Actual forwarded-switch folding is missing' }
        $header = (@($script:EntryAst.ParamBlock.Attributes | ForEach-Object { $_.Extent.Text }) -join "`n") + "`n" +
            $script:EntryAst.ParamBlock.Extent.Text + "`n" +
            (Get-EntryFunction 'ConvertFrom-MiosForwardedArguments').ToString() + "`n" +
            $source.Substring($foldStart, $foldEnd - $foldStart) + "`n" +
            '[pscustomobject]@{ Action = $Action; FullBuild = [bool]$FullBuild; BootstrapOnly = [bool]$BootstrapOnly; BuildOnly = [bool]$BuildOnly; Unattended = [bool]$Unattended }'
        $script:EntryHeader = [scriptblock]::Create($header)
    }
    It 'declares every parameter bootstrap.ps1 forwards' {
        foreach ($name in $script:Forwarded) {
            $script:EntryParams | Should -Contain $name -Because ("bootstrap.ps1 forwards -$name to Get-MiOS.ps1")
        }
    }
    It 'binds each switch the way bootstrap.ps1 splats it (string array)' {
        foreach ($name in $script:Forwarded) {
            $forwardArgs = @('-' + $name)
            $bound = & $script:EntryHeader @forwardArgs
            $bound.Action | Should -Be 'Default' -Because ("-$name must not bind positionally to -Action")
            $bound.$name | Should -BeTrue -Because ("bootstrap.ps1 forwards -$name to Get-MiOS.ps1")
        }
        $forwardArgs = @('-BuildOnly', '-Unattended')
        $bound = & $script:EntryHeader @forwardArgs
        $bound.BuildOnly | Should -BeTrue
        $bound.Unattended | Should -BeTrue
    }
    It 'refuses an unknown string-splatted argument by name' {
        $forwardArgs = @('-NoSuchStage')
        { & $script:EntryHeader @forwardArgs } | Should -Throw "*unsupported argument '-NoSuchStage'*"
    }
    It 'validates the stage switches before the web relaunch' {
        $source = $script:EntryAst.Extent.Text
        $assert = $source.IndexOf('Assert-MiosGetStageSwitches -Action $Action')
        $relaunch = $source.IndexOf('if (-not $PSCommandPath -and -not $env:MIOS_GETMIOS_FILE_RELAUNCHED)')
        $assert | Should -BeGreaterThan -1
        $assert | Should -BeLessThan $relaunch
    }
    It 'accepts each stage switch alone' {
        { Assert-MiosGetStageSwitches -BootstrapOnly } | Should -Not -Throw
        { Assert-MiosGetStageSwitches -BuildOnly } | Should -Not -Throw
        { Assert-MiosGetStageSwitches -FullBuild } | Should -Not -Throw
        { Assert-MiosGetStageSwitches -Action 'Install' } | Should -Not -Throw
    }
    It 'rejects -BootstrapOnly together with -BuildOnly' {
        { Assert-MiosGetStageSwitches -BootstrapOnly -BuildOnly } | Should -Throw '*-BootstrapOnly and -BuildOnly are mutually exclusive*'
    }
    It 'rejects a stage switch on a non-Default action' {
        { Assert-MiosGetStageSwitches -Action 'Install' -BuildOnly } | Should -Throw '*applies only to -Action Default*'
    }
    It 'carries the stage switches into the child relaunch' {
        $childArgs = New-MiosGetChildArguments -EntryPath 'x.ps1' -Action 'Default' -RepoUrl 'u' -Branch 'b' -BootstrapOnly
        $childArgs | Should -Contain '-BootstrapOnly'
        $childArgs = New-MiosGetChildArguments -EntryPath 'x.ps1' -Action 'Default' -RepoUrl 'u' -Branch 'b' -BuildOnly
        $childArgs | Should -Contain '-BuildOnly'
    }
}
