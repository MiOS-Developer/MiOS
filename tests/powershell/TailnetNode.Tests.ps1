# AI-hint: Pester tests for build-mios.ps1 Set-MiosTailnetNode: a Windows host is named after its mainboard on the tailnet and offers itself as an exit node. A stand-in records the call; no Tailscale is started.
# AI-related: build-mios.ps1, usr/libexec/mios/mios-tailscale-sync, usr/share/mios/mios.toml [tailscale]
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath
    $text = [IO.File]::ReadAllText((Join-Path $root 'build-mios.ps1'))
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($text, [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Set-MiosTailnetNode' }, $true)
    . ([scriptblock]::Create(($fn.Extent.Text -replace '^function Set-MiosTailnetNode', 'function script:Set-MiosTailnetNode')))
    function script:Log-Ok { }
    function script:Write-Log { }
    function script:Log-Warn([string]$Message) { $script:Warning = $Message }
    $script:BuildText = $text
    $script:PackageText = [IO.File]::ReadAllText((Join-Path $root 'usr/share/mios/mios.toml'))
}

Describe 'Set-MiosTailnetNode' {
    BeforeEach {
        $script:Warning = ''
        $script:Calls = Join-Path $TestDrive 'calls'
        $script:Fake = Join-Path $TestDrive 'tailscale.ps1'
        Set-Content -LiteralPath $script:Fake -Value "[IO.File]::WriteAllText('$script:Calls', (`$args -join ' ')); `$global:LASTEXITCODE = 0"
    }

    It 'names the node after the mainboard <Board> and offers an exit node' -ForEach @(
        @{ Board = 'X570 AORUS ELITE'; Name = 'mios-x570' }
        @{ Board = 'MAG B550 TOMAHAWK'; Name = 'mios-b550' }
        @{ Board = 'ROG STRIX X870E-E'; Name = 'mios-x870e' }
    ) {
        Set-MiosTailnetNode -Board $Board -Tailscale $script:Fake
        [IO.File]::ReadAllText($script:Calls) | Should -Be "set --advertise-exit-node --hostname=$Name"
    }

    It 'keeps the Windows name on a machine whose mainboard names no chipset' {
        Set-MiosTailnetNode -Board 'Surface' -Tailscale $script:Fake
        [IO.File]::ReadAllText($script:Calls) | Should -Be 'set --advertise-exit-node'
    }

    It 'says so when Tailscale is missing' {
        Set-MiosTailnetNode -Board 'X570' -Tailscale (Join-Path $TestDrive 'absent.exe')
        $script:Warning | Should -Match 'not on the tailnet'
    }

    It 'runs on every installation, after Tailscale is installed with the other programs' {
        $script:BuildText | Should -Match 'Install-MiosWindowsTools [^\r\n]*\r?\n    Set-MiosTailnetNode'
        ($script:PackageText -split '\[packages\.windows\]', 2)[1] -split '\n\]', 2 | Select-Object -First 1 | Should -Match '"Tailscale\.Tailscale"'
    }
}
