# AI-hint: Pester tests: Get-MiOS.ps1 resolves the installation mode and the WSL update channel from the SSOT.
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
