# AI-hint: Pester characterization tests for MiOS.Install module suite.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$scriptDir = $PSScriptRoot
$installModuleDir = Join-Path $scriptDir '../../automation/lib/MiOS.Install'

Describe "MiOS.Install Sub-modules" {
    # Import once in BeforeAll: Pester 5 isolates each It, so modules imported
    # inside one are invisible to the next.
    BeforeAll {
        # Pester 5 runs BeforeAll in a different scope from the
        # discovery-phase top level, so recompute paths here.
        $installModuleDir = Join-Path $PSScriptRoot '../../automation/lib/MiOS.Install'
        $script:installFiles = @(Get-ChildItem -Path $installModuleDir -Filter '*.psm1')
        foreach ($f in $script:installFiles) {
            Import-Module $f.FullName -Force -Global
        }
    }

    It "Should load all sub-modules" {
        $script:installFiles.Count | Should -BeGreaterThan 0
    }

    It "Should return phase name by ID" {
        $phase = Get-MiosInstallerPhaseName 0
        $phase | Should -Be 'Prerequisites'
    }

    It "Should return verb list array" {
        $verbs = Get-MiosVerbList
        ($verbs -contains 'build') | Should -Be $true
    }

    It "Should return existing target dir when sentinel exists" {
        # $scriptDir is discovery-phase and null here; $env:TEMP does not exist
        # on Linux, where CI runs pwsh; and 'field\autounattend' is not a path
        # there either.
        $common = Join-Path $PSScriptRoot '../../installation/mios-common.ps1'
        . $common
        $tempRoot = [System.IO.Path]::GetTempPath()
        $tempDir = Join-Path $tempRoot ('mios-test-sentinel-' + [Guid]::NewGuid().ToString('N'))
        $sentinelDir = Join-Path $tempDir 'field/autounattend'
        New-Item -ItemType Directory -Force -Path $sentinelDir | Out-Null
        Set-Content -Path (Join-Path $sentinelDir 'Build-MiOSXboxISO.ps1') -Value '# test sentinel'
        try {
            $res = Ensure-MiosBootstrapRepo -TargetDir $tempDir
            $res | Should -Be $tempDir
        } finally {
            Remove-Item $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}


Describe 'Monitor layout uses the resolved SSOT launch mode' {
    BeforeAll {
        $common = Join-Path $PSScriptRoot '../../installation/mios-common.ps1'
        $tokens = $null; $parseErrors = $null
        $ast = [Management.Automation.Language.Parser]::ParseFile($common, [ref]$tokens, [ref]$parseErrors)
        if ($parseErrors.Count) { throw 'Invalid production monitor source' }
        $monitor = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Start-MiosMonitor' }, $true)
        $selection = $monitor.Find({ param($node) $node -is [Management.Automation.Language.AssignmentStatementAst] -and $node.Right.Extent.Text -match "Get-MiosSsotValue -Section 'theme' -Key 'launch_mode'" }, $true)
        $layout = $monitor.Find({ param($node)
            $node -is [Management.Automation.Language.IfStatementAst] -and
            $node.Clauses[0].Item1.Extent.Text -match 'fullscreen' -and
            $node.Extent.Text -match 'split-window'
        }, $true)
        if (-not $selection -or -not $layout) { throw 'Production SSOT mode/layout statements missing' }
        $script:monitorSelection = [scriptblock]::Create($selection.Extent.Text)
        $script:monitorLayout = [scriptblock]::Create($layout.Extent.Text)
        function Get-MiosSsotValue { param($Section, $Key, $Default) $script:fixtureMode }
        function Invoke-MiosTmuxFixture {
            $script:tmuxCalls.Add(@($args))
        }
    }
    BeforeEach {
        $script:tmuxCalls = [Collections.Generic.List[object]]::new()
        $tmuxExe = 'Invoke-MiosTmuxFixture'
        $cols = 80; $rows = 20
        $interactiveShell = 'fixture-interactive'; $monRunner = 'fixture-monitor'
        # A stale caller variable must not override the resolved SSOT mode.
        $launchMode = 'fullscreen'
    }
    It 'creates the expanded four-split layout for both fullscreen SSOT values' {
        foreach ($selected in @('fullscreen', 'focusFullscreen')) {
            $script:fixtureMode = $selected
            $launchMode = 'focus'
            $script:tmuxCalls.Clear()
            . $script:monitorSelection
            . $script:monitorLayout
            @($script:tmuxCalls | Where-Object { $_[0] -eq 'split-window' }).Count | Should -Be 4
            ($script:tmuxCalls[-1] -join ' ') | Should -BeExactly 'select-pane -t mios-mon:0.1'
        }
    }
    It 'keeps the compact layout despite a stale fullscreen caller variable' {
        $script:fixtureMode = 'focus'
        . $script:monitorSelection
        . $script:monitorLayout
        @($script:tmuxCalls | Where-Object { $_[0] -eq 'split-window' }).Count | Should -Be 1
    }
    It 'places the compact portrait monitor above the interactive pane' {
        $script:fixtureMode = 'focus'
        $cols = 20; $rows = 80
        . $script:monitorSelection
        . $script:monitorLayout
        @($script:tmuxCalls | Where-Object { $_[0] -eq 'split-window' }).Count | Should -Be 1
        ($script:tmuxCalls[0] -join ' ') | Should -Match 'fixture-monitor$'
        ($script:tmuxCalls[-1] -join ' ') | Should -BeExactly 'select-pane -t mios-mon:0.0'
    }
}

Describe 'The monitor program starts, or its absence never stops an install' {
    BeforeAll {
        $script:repo = Join-Path $PSScriptRoot '../..'
        . (Join-Path $script:repo 'installation/mios-common.ps1')
        function Get-SourceAst {
            param([string]$File)
            $tokens = $null; $parseErrors = $null
            $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $script:repo $File), [ref]$tokens, [ref]$parseErrors)
            if ($parseErrors.Count) { throw "$File does not parse: $($parseErrors[0].Message)" }
            $ast
        }
        $script:starts = foreach ($file in 'Get-MiOS.ps1', 'build-mios.ps1') {
            (Get-SourceAst $file).Find({ param($node)
                $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Start-MiosBuildMonitor' }, $true).Extent.Text
        }
        $script:verb = (Get-SourceAst 'build-mios.ps1').Find({ param($node)
            $node -is [Management.Automation.Language.AssignmentStatementAst] -and $node.Left.Extent.Text -eq '$monScript' }, $true).
            Find({ param($node) $node -is [Management.Automation.Language.StringConstantExpressionAst] }, $true).Value.
            Replace('@DISTRO@', 'Written').Replace('@LOGIN@', 'login')
        $script:savedEnv = @{}
        foreach ($name in 'MIOS_NATIVE_BIN', 'MIOS_BUILD_LOG', 'MIOS_UNIFIED_LOG', 'MIOS_NO_MONITOR', 'MIOS_HEADLESS', 'SystemDrive', 'LOCALAPPDATA') {
            $script:savedEnv[$name] = [Environment]::GetEnvironmentVariable($name)
        }
        # Stand-ins for the programs of a Windows PC. A script that calls one has its own $script: variables.
        function wsl.exe {
            if ($args[0] -eq '--list') { return $global:MiosTestDistros }
            # A function never sees a bare `--`.
            $global:MiosTestCalls.Add((($args -join ' ') -replace ' -- ', ' '))
        }
        function Start-Process { [CmdletBinding()] param($FilePath, $ArgumentList) $script:launches.Add("$(Split-Path $FilePath -Leaf) $ArgumentList") }
        function Get-MiosInstalledLayout { [pscustomobject]@{ NativeBin = $env:MIOS_NATIVE_BIN } }
    }
    BeforeEach {
        $script:bin = Join-Path ([IO.Path]::GetTempPath()) ('mios-monitor-' + [Guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $script:bin
        foreach ($name in @($script:savedEnv.Keys)) { [Environment]::SetEnvironmentVariable($name, $null) }
        # An installed MiOS on this machine is not looked at.
        $env:SystemDrive = $env:LOCALAPPDATA = Join-Path $script:bin 'absent'
        $env:MIOS_NATIVE_BIN = $script:bin
        $env:MIOS_BUILD_LOG = 'the-build.log'
        $global:MiosTestCalls = [Collections.Generic.List[string]]::new()
        $script:launches = [Collections.Generic.List[string]]::new()
        $global:MiosTestDistros = @()
        $script:MiosMonitorNoted = $false
    }
    AfterEach { Remove-Item -LiteralPath $script:bin -Recurse -Force -ErrorAction SilentlyContinue }
    AfterAll {
        foreach ($name in $script:savedEnv.Keys) { [Environment]::SetEnvironmentVariable($name, $script:savedEnv[$name]) }
        Remove-Variable MiosTestDistros, MiosTestCalls -Scope Global -ErrorAction SilentlyContinue
    }
    It 'warns once with the log when a program is missing and starts the launcher when both are there' {
        $script:starts[0] | Should -BeExactly $script:starts[1]
        . ([scriptblock]::Create($script:starts[0]))
        $warnings = @(Start-MiosBuildMonitor 3>&1) + @(Start-MiosBuildMonitor 3>&1)
        $warnings.Count | Should -Be 1
        "$($warnings[0])" | Should -Match 'not installed yet \(.*mios-mon\.exe\)\. The build log is the-build\.log\.$'
        $null = New-Item -ItemType File -Path (Join-Path $script:bin 'mios-mon.exe'), (Join-Path $script:bin 'mios-launch.exe')
        Start-MiosBuildMonitor
        $env:MIOS_NO_MONITOR = '1'
        Start-MiosBuildMonitor
        @($script:launches) | Should -Be @('mios-launch.exe --build-monitor')
    }
    It 'finds the installed program and names the one that is missing' {
        Resolve-MiosMonitorProgram | Should -BeNullOrEmpty
        Get-MiosMonitorMissingText | Should -Match 'mios-mon\.exe\)\. The build log is the-build\.log\.$'
        Start-MiosMonitor | Should -BeNullOrEmpty
        $program = Join-Path $script:bin 'mios-mon.exe'
        $null = New-Item -ItemType File -Path $program
        Resolve-MiosMonitorProgram | Should -Be $program
    }
    It 'uses the monitor of the bound distro only while that runs' {
        Set-Content -LiteralPath (Join-Path $script:bin 'native-binding.json') -Value '{"distro":"Bound","linuxUser":"me"}'
        $verb = Join-Path $script:bin 'mios-mon.ps1'
        Set-Content -LiteralPath $verb -Value $script:verb
        $global:MiosTestDistros = @('Other')
        Invoke-MiosMonitor -Arguments @('--mini')
        $global:LASTEXITCODE | Should -Be 1
        & $verb
        $global:LASTEXITCODE | Should -Be 1
        $global:MiosTestCalls.Count | Should -Be 0
        # Older wsl.exe versions print UTF-16.
        $global:MiosTestDistros = @('Other', "B`0o`0u`0n`0d`0")
        Invoke-MiosMonitor -Arguments @('--mini')
        & $verb
        @($global:MiosTestCalls) | Should -Be @('-d Bound -u me /usr/bin/mios mon --mini', '-d Bound -u me /usr/bin/mios mon --monitor')
        # Before the native install there is no binding: the verb asks the distro it was written for.
        $global:MiosTestCalls.Clear()
        Remove-Item -LiteralPath (Join-Path $script:bin 'native-binding.json')
        & $verb
        $global:MiosTestCalls.Count | Should -Be 0
        $global:MiosTestDistros = @('Written')
        & $verb
        @($global:MiosTestCalls) | Should -Be @('-d Written -u login /usr/bin/mios mon --monitor')
    }
}
