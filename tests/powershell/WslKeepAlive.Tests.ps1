# AI-hint: Pester unit tests for the MiOS-DEV keep-alive on a Windows host ([wsl2].keep_alive): usr/share/mios/windows/mios-wsl-keepalive.ps1 installs without elevation in the calling account's own profile, registers a Run value Windows accepts (260 characters), turns the idle shutdown of a distribution off in .wslconfig and keeps every other line, starts the guest again after it stops, waits for a running installer and ends after an uninstall, which lasts; build-mios.ps1 Set-MiosGuestKeepAlive calls it, and both uninstallers remove it before the distribution. Runs against TestDrive and mocks only: no registry, WSL, .wslconfig or process of the host is read or written.
# AI-related: usr/share/mios/windows/mios-wsl-keepalive.ps1, build-mios.ps1, usr/share/mios/mios.toml [wsl2]
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath
    $script:WindowsDir = Join-Path $script:RepoRoot 'usr/share/mios/windows'
    . (Join-Path $script:WindowsDir 'mios-wsl-keepalive.ps1')
    $script:BuildText = [IO.File]::ReadAllText((Join-Path $script:RepoRoot 'build-mios.ps1'))
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($script:BuildText, [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Set-MiosGuestKeepAlive' }, $true)
    if (-not $fn) { throw 'build-mios.ps1 defines no Set-MiosGuestKeepAlive' }
    . ([scriptblock]::Create(($fn.Extent.Text -replace '^function Set-MiosGuestKeepAlive', 'function script:Set-MiosGuestKeepAlive')))
    $launcher = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Install-MiosLauncher' }, $true)
    $script:LauncherText = $launcher.Extent.Text
}

Describe 'mios-wsl-keepalive.ps1 -Install' {
    BeforeEach {
        $script:Run = @{}
        Mock Test-Path { $true }
        Mock Set-ItemProperty { $script:Run["$Path $Name"] = $Value }
    }

    It 'stages itself and its hidden launcher in the account''s own profile and starts at that account''s logon' {
        $bin = Join-Path $TestDrive 'bin'
        $null = Install-MiosKeepAlive -BinDir $bin -Source $script:WindowsDir -Distro 'podman-MiOS-DEV'
        (Get-FileHash (Join-Path $bin 'mios-wsl-keepalive.ps1')).Hash | Should -Be (Get-FileHash (Join-Path $script:WindowsDir 'mios-wsl-keepalive.ps1')).Hash
        [IO.File]::Exists((Join-Path $bin 'run-hidden.vbs')) | Should -BeTrue
        $script:Run.Keys | Should -Be 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run MiOS-Autostart'
        @($script:Run.Values)[0] | Should -Match 'run-hidden\.vbs" powershell\.exe .*-File ".*mios-wsl-keepalive\.ps1" podman-MiOS-DEV$'
        Mock Get-ItemProperty { [pscustomobject]@{ 'MiOS-Autostart' = @($script:Run.Values)[0] } }
        Get-MiosKeepAliveGuest | Should -Be 'podman-MiOS-DEV'
    }

    It 'writes a Run value Windows accepts for the longest account name, and refuses a longer one' {
        (Get-MiosKeepAliveCommand -BinDir ('C:\Users\' + ('x' * 20) + '\AppData\Local\MiOS\bin') -Distro 'podman-MiOS-DEV').Length | Should -BeLessOrEqual 260
        { Get-MiosKeepAliveCommand -BinDir ('C:\' + ('x' * 120)) -Distro 'guest' } | Should -Throw '*260*'
    }

    It 'needs no elevation and writes nothing machine-wide' {
        $text = [IO.File]::ReadAllText((Join-Path $script:WindowsDir 'mios-wsl-keepalive.ps1')) -replace '(?m)^\s*#.*$', ''
        $text | Should -Not -Match 'RunAs|ProgramData|HKLM|RunLevel|\bRegister-ScheduledTask'
    }
}

Describe 'mios-wsl-keepalive.ps1 .wslconfig idle shutdown' {
    It 'turns the idle shutdown off and keeps every other line' {
        $before = "[wsl2]`r`nmemory=16GB`r`nnetworkingMode=NAT`r`n`r`n[general]`r`ninstanceIdleTimeout=15000`r`ndistributionInstallPath=D:\\wsl`r`n"
        $after = Get-MiosKeepAliveWslConfig -Text $before -KeepAlive $true
        $after | Should -Be "[wsl2]`r`nmemory=16GB`r`nnetworkingMode=NAT`r`n`r`n[general]`r`ninstanceIdleTimeout=-1`r`ndistributionInstallPath=D:\\wsl`r`n"
        Get-MiosKeepAliveWslConfig -Text $after -KeepAlive $true | Should -Be $after
    }

    It 'writes a missing file without a BOM, and the uninstall takes out only what it wrote' {
        $cfg = Join-Path $TestDrive '.wslconfig'
        Set-MiosKeepAliveWslConfig -Path $cfg -KeepAlive $true
        $bytes = [IO.File]::ReadAllBytes($cfg)
        $bytes[0] | Should -Be ([byte][char]'[')
        [Text.Encoding]::ASCII.GetString($bytes) | Should -Be "[general]`r`ninstanceIdleTimeout=-1`r`n"
        [IO.File]::WriteAllText($cfg, "[wsl2]`r`nswap=4GB`r`n[general]`r`ninstanceIdleTimeout=-1`r`n")
        Set-MiosKeepAliveWslConfig -Path $cfg -KeepAlive $false
        [IO.File]::ReadAllText($cfg) | Should -Be "[wsl2]`r`nswap=4GB`r`n[general]`r`n"
        [IO.File]::WriteAllText($cfg, "[general]`r`ninstanceIdleTimeout=30000`r`n")
        Set-MiosKeepAliveWslConfig -Path $cfg -KeepAlive $false
        [IO.File]::ReadAllText($cfg) | Should -Be "[general]`r`ninstanceIdleTimeout=30000`r`n"
    }
}

Describe 'mios-wsl-keepalive.ps1 on, off and the owner''s choice' {
    BeforeEach {
        $script:Saved = $env:LOCALAPPDATA, $env:USERPROFILE
        $env:LOCALAPPDATA = $env:USERPROFILE = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Force -Path (Join-Path $env:LOCALAPPDATA 'MiOS')
        $script:Entry = $null
        Mock Install-MiosKeepAlive { $script:Entry = $Distro }
        Mock Remove-ItemProperty { $script:Entry = $null }
        Mock Start-Process {}
    }
    AfterEach { $env:LOCALAPPDATA, $env:USERPROFILE = $script:Saved }

    It 'an uninstall on Windows outlasts the next guest boot, until an install on Windows' {
        $null = Set-MiosKeepAlive -On $true -Distro 'guest' -FromConfig
        $script:Entry | Should -Be 'guest'
        $null = Set-MiosKeepAlive -On $false
        Set-MiosKeepAlive -On $true -Distro 'guest' -FromConfig | Should -Match '^left off'
        $script:Entry | Should -BeNullOrEmpty
        $null = Set-MiosKeepAlive -On $true -Distro 'guest'
        $null = Set-MiosKeepAlive -On $true -Distro 'other' -FromConfig
        $script:Entry | Should -Be 'other'
    }

    It '[wsl2].keep_alive turns it off and on again, and puts .wslconfig back' {
        $cfg = Join-Path $env:USERPROFILE '.wslconfig'
        [IO.File]::WriteAllText($cfg, "[wsl2]`r`nswap=4GB`r`n")
        $null = Set-MiosKeepAlive -On $true -Distro 'guest' -FromConfig
        [IO.File]::ReadAllText($cfg) | Should -Match 'instanceIdleTimeout=-1'
        $null = Set-MiosKeepAlive -On $false -FromConfig
        [IO.File]::ReadAllText($cfg) | Should -Not -Match 'instanceIdleTimeout'
        $null = Set-MiosKeepAlive -On $true -Distro 'guest' -FromConfig
        $script:Entry | Should -Be 'guest'
    }

    It 'never guesses which distribution to hold' {
        { Set-MiosKeepAlive -On $true } | Should -Throw '*-Distro*'
    }
}

Describe 'mios-wsl-keepalive.ps1 holder' {
    BeforeEach {
        $script:Holds = New-Object System.Collections.Generic.List[string]
        $script:Waits = New-Object System.Collections.Generic.List[int]
        $script:Now = [datetime]'2026-01-01'
    }

    It 'starts the guest again after it stops, waits longer while it fails at once, and ends after an uninstall' {
        Mock Get-MiosKeepAliveGuest { if ($script:Holds.Count -lt 4) { 'guest' } }
        Invoke-MiosKeepAlive -Clock { $script:Now } -Wait { param($S) $script:Waits.Add($S) } -Hold {
            param($Name)
            $script:Holds.Add($Name)
            if ($script:Holds.Count -ne 2) { $script:Now = $script:Now.AddHours(1) }   # the second pass fails at once
        }
        @($script:Holds) | Should -Be @('guest', 'guest', 'guest', 'guest')
        @($script:Waits) | Should -Be @(5, 10, 5, 5)
    }

    It 'leaves a stopped guest alone while the installer runs' {
        Mock Get-MiosKeepAliveGuest { if (-not $script:Holds.Count) { 'guest' } }
        # The installer's own statement, so that both sides keep one mutex name.
        $open = [regex]::Match($script:BuildText, '(?m)^\$_installerRunning = New-Object .*$').Value
        $_installerRunning = & ([scriptblock]::Create("$open; `$_installerRunning"))
        Invoke-MiosKeepAlive -Wait {
            param($S)
            $script:Waits.Add($S)
            $script:Holds.Count | Should -Be ([int]($script:Waits.Count -gt 2))
            if ($script:Waits.Count -eq 2) { $_installerRunning.Dispose() }
        } -Hold { param($Name) $script:Holds.Add($Name) }
        @($script:Waits) | Should -Be @(10, 10, 10)
        @($script:Holds) | Should -Be @('guest')
    }
}

Describe 'the uninstallers' {
    It 'remove the keep-alive before the distribution it would start again' {
        $uninstall = [IO.File]::ReadAllText((Join-Path $script:RepoRoot 'Uninstall-MiOS.ps1'))
        $generated = $script:BuildText.Substring($script:BuildText.IndexOf('# 1. Podman machine (every variant'))
        foreach ($text in $uninstall, $generated) {
            $at = $text.IndexOf('-Uninstall -FromConfig')
            $at | Should -BeGreaterThan 0
            $at | Should -BeLessThan $text.IndexOf('& wsl.exe --unregister')
            $at | Should -BeLessThan $text.IndexOf('machine rm -f')
        }
    }
}

Describe 'build-mios.ps1 keeps MiOS-DEV running' {
    BeforeEach {
        $script:Toml = @{}
        $script:Logs = New-Object System.Collections.Generic.List[string]
        function script:Get-MiosTomlValue { param([string]$Section, [string]$Key, $Default) $k = "$Section.$Key"; if ($script:Toml.ContainsKey($k)) { $script:Toml[$k] } else { $Default } }
        function script:Log-Ok([string]$T) { $script:Logs.Add("ok $T") }
        function script:Log-Warn([string]$T) { $script:Logs.Add("warn $T") }
        $script:Fake = Join-Path $TestDrive 'repo/usr/share/mios/windows'
        $null = New-Item -ItemType Directory -Force -Path $script:Fake
        [IO.File]::WriteAllText((Join-Path $script:Fake 'mios-wsl-keepalive.ps1'), 'param([string]$Distro, [switch]$Install, [switch]$Uninstall, [switch]$FromConfig) "install=$Install uninstall=$Uninstall config=$FromConfig $Distro"')
        function script:Resolve-MiosBuilderDistribution([string]$Machine) { "podman-$Machine" }
        $script:DevDistro = 'MyGuest'
    }

    It 'installs the keep-alive, or removes it when [wsl2].keep_alive is off' {
        Set-MiosGuestKeepAlive -Root (Join-Path $TestDrive 'repo')
        $script:Logs | Should -Match 'install=True uninstall=False config=True podman-MyGuest'
        $script:Logs.Clear()
        $script:Toml['wsl2.keep_alive'] = $false
        Set-MiosGuestKeepAlive -Root (Join-Path $TestDrive 'repo')
        $script:Logs | Should -Match 'install=False uninstall=True config=True'
    }

    It 'reports a checkout without the script and installs the launcher all the same' {
        Set-MiosGuestKeepAlive -Root (Join-Path $TestDrive 'absent')
        $script:Logs | Should -Match '^warn '
    }

    It 'runs from the launcher install, which stages nothing in %ProgramData%\MiOS for it' {
        $script:LauncherText | Should -Match 'Set-MiosGuestKeepAlive'
        $script:LauncherText | Should -Not -Match 'mios-autostart\.ps1'
    }
}
