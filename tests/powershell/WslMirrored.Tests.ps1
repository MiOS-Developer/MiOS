# AI-hint: Pester unit tests for MiOS-DEV under WSL mirrored networking and for where the guest is started: build-mios.ps1 Set-MiosLanPortProxy removes every forward on a MiOS port (it would hold that port on Windows, where the guest now listens itself) and leaves foreign forwards; Get-MiosLanExposureDrift reports such forwards; the keep-alive and the session task start the guest only from a Windows desktop session, never session 0 (WSLg's window client runs in the session that starts the guest). Stubs and TestDrive only: no netsh, registry, task or WSL of the host is touched.
# AI-related: build-mios.ps1, usr/share/mios/windows/mios-wsl-keepalive.ps1, usr/share/mios/windows/mios-wsl-session-task.ps1, usr/share/mios/mios.toml [wsl2]
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath
    $script:WindowsDir = Join-Path $script:RepoRoot 'usr/share/mios/windows'
    . (Join-Path $script:WindowsDir 'mios-wsl-keepalive.ps1')
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $script:RepoRoot 'build-mios.ps1'), [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    foreach ($name in 'Get-MiosOwnedPortProxyForwards', 'Set-MiosLanPortProxy', 'Get-MiosLanExposureDrift') {
        $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
        if (-not $fn) { continue }   # a missing function fails only the tests that call it
        . ([scriptblock]::Create(($fn.Extent.Text -replace "^function $name", "function script:$name")))
    }
    $script:SessionTaskText = [IO.File]::ReadAllText((Join-Path $script:WindowsDir 'mios-wsl-session-task.ps1'))

    # 8100 and 22 are MiOS [ports] values (the stub below), 3389 is somebody else's forward.
    function script:Get-MiosVendorPortSet { @{ '22' = $true; '8100' = $true; '8520' = $true } }
    function script:Write-Log([string]$T) { $script:Logs.Add($T) }
    function script:Log-Ok([string]$T) { $script:Logs.Add($T) }
    function script:Log-Info([string]$T) { $script:Logs.Add($T) }
    function script:Log-Warn([string]$T) { $script:Logs.Add($T) }
    function script:netsh {
        $line = ($args | ForEach-Object { [string]$_ }) -join ' '
        $script:Netsh.Add($line)
        if ($line -like 'interface portproxy show v4tov4*') {
            'Listen on ipv4:             Connect to ipv4:', '',
            'Address         Port        Address         Port',
            '--------------- ----------  --------------- ----------'
            foreach ($k in $script:Forwards.Keys) { '0.0.0.0         {0,-10}  {1}' -f $k, $script:Forwards[$k] }
        } elseif ($line -match 'interface portproxy delete v4tov4 listenaddress=0\.0\.0\.0 listenport=([0-9]+)') {
            $script:Forwards.Remove($Matches[1])
        }
        $global:LASTEXITCODE = 0
    }
}

Describe 'build-mios.ps1 under WSL mirrored networking' {
    BeforeEach {
        $script:Logs = New-Object System.Collections.Generic.List[string]
        $script:Netsh = New-Object System.Collections.Generic.List[string]
        $script:Forwards = [ordered]@{ '22' = '172.25.117.41   22'; '8520' = '172.25.117.41   8520'; '3389' = '10.0.0.5        3389' }
        function script:Resolve-MiosWslNetworkingMode { 'mirrored' }
    }

    It 'removes every forward on a MiOS port, which would hold that port on Windows, and leaves foreign forwards' {
        Set-MiosLanPortProxy
        @($script:Forwards.Keys) | Should -Be @('3389')
        @($script:Netsh | Where-Object { $_ -like '*portproxy add*' }).Count | Should -Be 0
        ($script:Logs -join "`n") | Should -Match 'removed 0\.0\.0\.0:22 '
    }

    It 'reports a leftover forward on a MiOS port as drift, so the installer asks to remove it' {
        function script:Get-MiosLanExposurePlan { [pscustomobject]@{ RemoteAddresses = @(); Profiles = @(); Ports = [ordered]@{}; Scopes = @{}; Interfaces = @{}; RollbackFile = '' } }
        function script:Get-NetFirewallRule { }
        function script:Get-MiosTokenSid { 'S-1-5-21-1-2-3-1001' }
        function script:Get-MiosLanPortProxyRefreshTask { [pscustomobject]@{ Path = '\MiOS\'; Name = 'MiOS-DEV-PortProxy-Refresh'; Ports = @() } }
        function script:Get-ScheduledTask { }
        $drift = @(Get-MiosLanExposureDrift -WslAddress '')
        $drift | Should -Contain 'remove forward 0.0.0.0:22'
        $drift | Should -Contain 'remove forward 0.0.0.0:8520'
        $drift | Should -Not -Contain 'remove forward 0.0.0.0:3389'
        $script:Forwards.Remove('22'); $script:Forwards.Remove('8520')
        @(Get-MiosLanExposureDrift -WslAddress '').Count | Should -Be 0
    }

    It 'keeps forwarding under NAT' {
        function script:Resolve-MiosWslNetworkingMode { 'NAT' }
        function script:Get-MiosLanExposurePlan { [pscustomobject]@{ Ports = [ordered]@{ llm_heavy = 8520 } } }
        function script:Get-MiosSsotPort { $null }
        Set-MiosLanPortProxy -WslAddress '172.25.117.41'
        @($script:Netsh | Where-Object { $_ -like '*portproxy add v4tov4 listenaddress=0.0.0.0 listenport=8520 connectaddress=172.25.117.41*' }).Count | Should -Be 1
    }
}

Describe 'MiOS-DEV starts only from a Windows desktop session' {
    It 'tells session 0 from a desktop session' {
        Test-MiosDesktopSession -SessionId 0 | Should -BeFalse
        Test-MiosDesktopSession -SessionId 1 | Should -BeTrue
    }

    It 'the keep-alive starts no guest from session 0' {
        $script:Passes = 0
        Mock Get-MiosKeepAliveGuest { if ($script:Passes++ -lt 3) { 'podman-MiOS-DEV' } }
        Mock Test-MiosInstallerRunning { $false }
        $script:Held = 0
        Invoke-MiosKeepAlive -Hold { $script:Held++ } -Wait { } -DesktopSession $false 3>$null
        $script:Held | Should -Be 0
    }

    It 'the keep-alive holds the guest from a desktop session' {
        $script:Passes = 0
        Mock Get-MiosKeepAliveGuest { if ($script:Passes++ -lt 1) { 'podman-MiOS-DEV' } }
        Mock Test-MiosInstallerRunning { $false }
        $script:Held = @()
        Invoke-MiosKeepAlive -Hold { param($Name) $script:Held += $Name } -Wait { } -DesktopSession $true
        $script:Held | Should -Be @('podman-MiOS-DEV')
    }

    It 'the session task runs at the account''s own logon in its desktop session, never as SYSTEM at startup' {
        $code = $script:SessionTaskText -replace '(?m)^\s*#.*$', ''
        $code | Should -Match '-AtLogOn'
        $code | Should -Match '-LogonType Interactive'
        $code | Should -Not -Match 'NT AUTHORITY\\SYSTEM|-AtStartup|ServiceAccount|S4U'
    }
}
