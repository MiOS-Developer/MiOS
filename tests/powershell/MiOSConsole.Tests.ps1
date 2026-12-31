# AI-hint: Pester characterization tests for MiOS.Console.psm1 console formatting module.
# AI-related: automation/lib/MiOS.Console.psm1, automation/lib/MiOS.Toml.psm1
Describe "MiOS.Console.psm1 Module" {
    BeforeAll {
        $script:Lib = Join-Path $PSScriptRoot '../../automation/lib'
        # Another suite may have left its own settings reader behind.
        Remove-Module MiOS.Console, MiOS.Toml -Force -ErrorAction SilentlyContinue
        Import-Module (Join-Path $Lib 'MiOS.Console.psm1') -Force -Global
    }
    AfterAll { Remove-Module MiOS.Console, MiOS.Toml -Force -ErrorAction SilentlyContinue }

    It "Should resolve palette RGB tuples" {
        $pal = Get-MiosPalette
        ($pal.Keys -contains 'accent') | Should -Be $true
        $pal.accent.Count | Should -Be 3
    }

    It "Should format bold text" {
        $b = B "test"
        $b | Should -Match "test"
    }

    It "Should take a colour from the settings its caller registered" {
        Remove-Module MiOS.Console, MiOS.Toml -Force -ErrorAction SilentlyContinue
        Import-Module (Join-Path $Lib 'MiOS.Toml.psm1') -Force -Global -DisableNameChecking
        Set-MiosTomlLayerProvider { [pscustomobject]@{ Path = 'case'; Tier = 'user'; Text = "[colors]`naccent = `"0A0B0C`"`n" } }
        Import-Module (Join-Path $Lib 'MiOS.Console.psm1') -Force -Global
        $pal = Get-MiosPalette
        $pal.accent | Should -Be @(10, 11, 12)
        $pal.error | Should -Be @(220, 39, 27)
    }
}
