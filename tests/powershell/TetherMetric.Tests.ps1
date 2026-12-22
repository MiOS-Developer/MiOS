# AI-hint: Pester unit tests for the USB tether task of build-mios.ps1 ([wsl2].tether_route_metric): Update-MiosTetherMetric raises the metric of phone networks only, on both address families, and changes nothing twice; Get-MiosTetherMetricTask carries that function and the SSOT value; Register-MiosTetherMetric triggers it at startup and at each network connection, and removes the task when the value is 0. Mocks only: no network interface or task of the host is read or written.
# AI-related: build-mios.ps1, usr/share/mios/mios.toml [wsl2], usr/lib/NetworkManager/conf.d/30-mios-tether-metric.conf
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput([IO.File]::ReadAllText((Join-Path $root 'build-mios.ps1')), [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    foreach ($name in 'Update-MiosTetherMetric', 'Get-MiosTetherMetricTask', 'New-MiosEventTrigger', 'Test-MiosWifiKept', 'Set-MiosWifiKept', 'Register-MiosTetherMetric') {
        $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true)
        . ([scriptblock]::Create($fn.Extent.Text.Replace("function $name", "function global:$name")))
    }
    $script:Sid = 'S-1-5-21-1-2-3-1001'
    $script:Toml = [IO.File]::ReadAllText((Join-Path $root 'usr/share/mios/mios.toml'))
    function global:Get-MiosTomlValue { param($Section, $Key, $Default) $global:TetherMetric }
    function global:Write-Log { param($M) }
    function global:Get-NetAdapter { param($ErrorAction) $global:Nics }
    function global:Get-NetIPInterface { param($InterfaceIndex, $ErrorAction) $global:Ifs | Where-Object ifIndex -EQ $InterfaceIndex }
    function global:Set-NetIPInterface {
        param($InterfaceIndex, $AddressFamily, $InterfaceMetric, $ErrorAction)
        if ($global:Refuse) { throw 'Access is denied.' }
        $i = $global:Ifs | Where-Object { $_.ifIndex -eq $InterfaceIndex -and $_.AddressFamily -eq $AddressFamily }
        $i.InterfaceMetric = $InterfaceMetric; $i.AutomaticMetric = 'Disabled'
    }
    function global:New-ScheduledTaskAction { param($Execute, $Argument) [pscustomobject]@{ Execute = $Execute; Arguments = $Argument } }
    function global:New-ScheduledTaskTrigger { param([switch]$AtStartup) [pscustomobject]@{ AtStartup = [bool]$AtStartup } }
    function global:New-ScheduledTaskPrincipal { param($UserId, $LogonType, $RunLevel) [pscustomobject]@{ UserId = $UserId } }
    function global:New-ScheduledTaskSettingsSet { param([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries, [switch]$StartWhenAvailable, $MultipleInstances, $ExecutionTimeLimit) [pscustomobject]@{} }
    function global:New-ScheduledTask { param($Action, $Trigger, $Principal, $Settings, $Description) [pscustomobject]@{ Actions = @($Action); Triggers = @($Trigger); Principal = $Principal; SecurityDescriptor = '' } }
    function global:Register-ScheduledTask { param($TaskPath, $TaskName, $InputObject, [switch]$Force, $ErrorAction) $global:TetherTasks["$TaskPath$TaskName"] = $InputObject }
    function global:Get-ScheduledTask { param($TaskPath, $TaskName, $ErrorAction) $global:TetherTasks["$TaskPath$TaskName"] }
    function global:Unregister-ScheduledTask { param($TaskPath, $TaskName, $Confirm, $ErrorAction) $global:TetherTasks.Remove("$TaskPath$TaskName") }
    function global:Get-ItemProperty { param($Path, $Name, $ErrorAction) if ($null -ne $global:Minimize) { [pscustomobject]@{ fMinimizeConnections = $global:Minimize } } }
    function global:Test-Path { param($Path) $true }
    function global:New-ItemProperty { param($Path, $Name, $PropertyType, $Value, [switch]$Force, $ErrorAction) $global:Minimize = $Value }
    function global:Remove-ItemProperty { param($Path, $Name, $ErrorAction) $global:Minimize = $null }
    function global:gpupdate.exe { $global:PolicyRefreshes++ }
    function global:Get-CimClass { param($ClassName, $Namespace) $ClassName }
    function global:New-CimInstance { param($CimClass, [switch]$ClientOnly, $Property) [pscustomobject]$Property }
}

Describe 'USB tether metric' {
    BeforeEach {
        $global:TetherMetric = 900; $global:Refuse = $false; $global:TetherTasks = @{}; $global:Minimize = $null; $global:PolicyRefreshes = 0
        $global:Nics = @(
            [pscustomobject]@{ Name = 'Wi-Fi'; ifIndex = 5; InterfaceDescription = 'Intel(R) Wi-Fi 6 AX200 160MHz' }
            [pscustomobject]@{ Name = 'Ethernet 3'; ifIndex = 13; InterfaceDescription = 'UsbNcm Host Device #2' }
        )
        $global:Ifs = @(foreach ($p in @(5, 30), @(13, 25)) { foreach ($f in 'IPv4', 'IPv6') {
            [pscustomobject]@{ ifIndex = $p[0]; AddressFamily = $f; InterfaceMetric = $p[1]; AutomaticMetric = 'Enabled' } } })
    }
    AfterAll { Remove-Item Function:Get-ItemProperty, Function:Test-Path, Function:New-ItemProperty, Function:Remove-ItemProperty, Function:gpupdate.exe, Function:Get-NetAdapter, Function:Get-NetIPInterface, Function:Set-NetIPInterface, Function:Get-CimClass, Function:New-CimInstance -ErrorAction SilentlyContinue }

    It 'puts the phone network behind Wi-Fi on both address families and leaves Wi-Fi alone' {
        (Update-MiosTetherMetric -Metric 900).Status | Should -Be 'changed'
        @($global:Ifs | Where-Object ifIndex -EQ 13).InterfaceMetric | Should -Be @(900, 900)
        @($global:Ifs | Where-Object ifIndex -EQ 5).InterfaceMetric | Should -Be @(30, 30)
        (Update-MiosTetherMetric -Metric 900).Status | Should -Be 'current'
    }

    It 'covers the drivers Windows uses for <_>' -ForEach 'Remote NDIS based Internet Sharing Device', 'Apple Mobile Device Ethernet' {
        $global:Nics[1].InterfaceDescription = $_
        (Update-MiosTetherMetric -Metric 900).Status | Should -Be 'changed'
    }

    It 'reports a refused change instead of hiding it' {
        $global:Refuse = $true
        (Update-MiosTetherMetric -Metric 900).Status | Should -Be 'failed'
    }

    It 'registers a SYSTEM task that carries the function and the SSOT value, at startup and at each connection' {
        Register-MiosTetherMetric -OperatorSid $script:Sid
        $task = $global:TetherTasks['\MiOS\MiOS-Tether-Metric']
        $task.Principal.UserId | Should -Be 'S-1-5-18'
        $task.Triggers[0].AtStartup | Should -BeTrue
        $task.Triggers[1].Subscription | Should -Match 'EventID=10000'
        $body = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String(($task.Actions[0].Arguments -split ' ')[-1]))
        $body | Should -Match '(?m)^\$r = Update-MiosTetherMetric -Metric 900$'
        $errs = $null; $null = [System.Management.Automation.Language.Parser]::ParseInput($body, [ref]$null, [ref]$errs); @($errs).Count | Should -Be 0
        @($global:Ifs | Where-Object ifIndex -EQ 13).InterfaceMetric | Should -Be @(900, 900)
    }

    It 'removes the task and touches no interface when the value is <_>' -ForEach 0, 'off', -5, 99999 {
        Register-MiosTetherMetric -OperatorSid $script:Sid
        $global:Ifs | ForEach-Object { $_.InterfaceMetric = 25 }
        $global:TetherMetric = $_
        Register-MiosTetherMetric -OperatorSid $script:Sid
        $global:TetherTasks.Count | Should -Be 0
        @($global:Ifs.InterfaceMetric | Select-Object -Unique) | Should -Be 25
    }

    It 'keeps Wi-Fi connected beside the phone, once, and gives the Windows default back when switched off' {
        Test-MiosWifiKept | Should -BeFalse
        1..2 | ForEach-Object { Register-MiosTetherMetric -OperatorSid $script:Sid }
        Test-MiosWifiKept | Should -BeTrue
        $global:PolicyRefreshes | Should -Be 1
        $global:TetherMetric = 0
        Register-MiosTetherMetric -OperatorSid $script:Sid
        $global:Minimize | Should -BeNullOrEmpty
    }

    It 'leaves an operator policy alone when MiOS never registered the task' {
        $global:TetherMetric = 0; $global:Minimize = 0
        Register-MiosTetherMetric -OperatorSid $script:Sid
        $global:Minimize | Should -Be 0
    }

    It 'refuses an account that is not a SID' { { Register-MiosTetherMetric -OperatorSid 'user' } | Should -Throw '*not an account SID*' }

    It 'ships the value Linux uses' {
        $script:Toml | Should -Match '(?m)^tether_route_metric\s*=\s*900\b'
    }
}
