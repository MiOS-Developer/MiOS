# AI-hint: Pester tests for Get-MiOS.ps1's Windows remote access step ([windows.remote], [remote.sunshine]): RDP admits only existing LOCAL MiOS accounts (missing or Microsoft-linked ones are reported, never created or changed, no password is ever set), built-in accounts are refused, NLA is kept on, Sunshine installs at the system-SSOT pin and is opened from the tailnet alone on the tailnet adapter (its pairing web UI never), and the operator layer cannot move a pin or a port. Every Windows cmdlet is a recording stub.
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).ProviderPath
    $script:VendorText = [IO.File]::ReadAllText((Join-Path $script:RepoRoot 'usr\share\mios\mios.toml'))
    $script:UserText = ''
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $script:RepoRoot 'Get-MiOS.ps1'), [ref]$tokens, [ref]$errs)
    $want = @('Get-MiosTomlStringArray', 'Get-MiosWindowsRemotePlan', 'Set-MiosWindowsRemoteAccess')
    foreach ($name in $want) {
        $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $false)
        if (-not $fn) { throw "Get-MiOS.ps1 has no function $name" }
        . ([scriptblock]::Create($fn.Extent.Text))
    }
    function Resolve-MiosVendorTomlText { return $script:VendorText }
    function Resolve-MiosOperatorTomlText { return $script:UserText }
    Import-Module (Join-Path $script:RepoRoot 'automation\lib\MiOS.Toml.psm1') -Force -DisableNameChecking
    function Get-MiosTomlLayerSet { @([pscustomobject]@{ Path = '(user)'; Tier = 'host'; Text = (Resolve-MiosOperatorTomlText) }, [pscustomobject]@{ Path = '(vendor)'; Tier = 'vendor'; Text = (Resolve-MiosVendorTomlText) }) }
    Set-MiosTomlLayerProvider { Get-MiosTomlLayerSet }

    function New-Fixture {
        param([hashtable]$Users, [string[]]$GroupSids = @(), $Nla = 1, [bool]$SunshineInstalled = $false, [string]$Console = '')
        $script:Calls = [System.Collections.Generic.List[string]]::new()
        $script:FakeUsers = $Users; $script:FakeGroup = $GroupSids; $script:FakeNla = $Nla
        $script:SunshineInstalled = $SunshineInstalled
        $script:FakeConsole = $Console
        $script:FakeRules = @([pscustomobject]@{ Name = 'sun-own'; DisplayName = 'Sunshine'; Direction = 'Inbound'; Enabled = 'True' })
    }
    function Get-LocalGroupMember { param($SID, $ErrorAction) @($script:FakeGroup | ForEach-Object { [pscustomobject]@{ SID = $_ } }) }
    function Get-LocalUser {
        param($Name, $ErrorAction)
        if (-not $script:FakeUsers.ContainsKey($Name)) { throw "User $Name was not found." }
        $u = $script:FakeUsers[$Name]
        [pscustomobject]@{ Name = $Name; SID = $u.Sid; PrincipalSource = $u.Source }
    }
    function Get-ItemProperty { param($Path, $Name, $ErrorAction) [pscustomobject]@{ UserAuthentication = $script:FakeNla } }
    function Get-CimInstance { param($ClassName, $ErrorAction) [pscustomobject]@{ UserName = $script:FakeConsole } }
    function Add-LocalGroupMember { param($SID, $Member, $ErrorAction) $script:Calls.Add("add-group $SID $Member") }
    function Set-ItemProperty { param($Path, $Name, $Value, $Type, $ErrorAction) $script:Calls.Add("set $Name=$Value") }
    function New-LocalUser { $script:Calls.Add('NEW-LOCALUSER') }
    function Set-LocalUser { $script:Calls.Add('SET-LOCALUSER') }
    function Test-Path { param($LiteralPath) return $script:SunshineInstalled }
    function winget { $script:Calls.Add("winget $($args -join ' ')"); $global:LASTEXITCODE = 0 }
    function Get-NetFirewallApplicationFilter { param($Program, $ErrorAction) [pscustomobject]@{ Program = $Program } }
    function Get-NetFirewallRule {
        param([Parameter(ValueFromPipeline = $true)]$InputObject, $DisplayName)   # advanced: -ErrorAction is common
        process { if ($DisplayName) { @() } else { $script:FakeRules } }
    }
    function Disable-NetFirewallRule { param($Name, $ErrorAction) $script:Calls.Add("disable $Name") }
    function Remove-NetFirewallRule { param($DisplayName, $ErrorAction) }
    function New-NetFirewallRule {
        param($DisplayName, $Description, $Direction, $Action, $Protocol, $LocalPort, $Profile, $RemoteAddress, $InterfaceAlias, $ErrorAction)
        $script:Calls.Add("rule $DisplayName $Protocol $LocalPort $Profile $($RemoteAddress -join ',') if=$InterfaceAlias")
    }
    function Write-Host { param([Parameter(Position = 0)]$Object, $ForegroundColor) $script:Calls.Add("host $Object") }

    $script:Local = @{
        user  = @{ Sid = 'S-1-5-21-1-2-3-1001'; Source = 'Local' }
        admin = @{ Sid = 'S-1-5-21-1-2-3-1002'; Source = 'Local' }
    }
}

Describe 'Windows RDP signs in as the local MiOS accounts' {
    BeforeEach { $script:UserText = '' }

    It 'adds an existing local account missing from Remote Desktop Users, and nothing else' {
        New-Fixture -Users $script:Local -GroupSids @('S-1-5-21-1-2-3-1001')
        $plan = Get-MiosWindowsRemotePlan
        @($plan.Accounts) | Should -Be @('user', 'admin')
        @($plan.AddToGroup) | Should -Be @('admin')
        $plan.SetNla | Should -BeFalse
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -like 'add-group*' }) | Should -Be @('add-group S-1-5-32-555 admin')
        $script:Calls | Should -Not -Contain 'NEW-LOCALUSER'
        $script:Calls | Should -Not -Contain 'SET-LOCALUSER'
    }

    It 'reports a missing account and never creates it or sets a password' {
        New-Fixture -Users @{ user = $script:Local.user } -GroupSids @('S-1-5-21-1-2-3-1001')
        $plan = Get-MiosWindowsRemotePlan
        @($plan.Missing) | Should -Be @('admin')
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -match 'NEW-LOCALUSER|SET-LOCALUSER|add-group' }).Count | Should -Be 0
        @($script:Calls | Where-Object { $_ -like '*WINDOWS-RDP-ACCOUNT-MISSING*admin*' }).Count | Should -Be 1
    }

    It 'reports a Microsoft-linked account and leaves it alone' {
        New-Fixture -Users @{ user = @{ Sid = 'S-1-5-21-1-2-3-1001'; Source = 'MicrosoftAccount' }; admin = $script:Local.admin } `
            -GroupSids @('S-1-5-21-1-2-3-1001', 'S-1-5-21-1-2-3-1002')
        $plan = Get-MiosWindowsRemotePlan
        @($plan.MicrosoftLinked) | Should -Be @('user')
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -like '*WINDOWS-RDP-MICROSOFT-ACCOUNT*user*' }).Count | Should -Be 1
        @($script:Calls | Where-Object { $_ -match 'SET-LOCALUSER|add-group' }).Count | Should -Be 0
        # The reason and the fix are the SSOT's, the text the session selector shows on that RDP row.
        @($script:Calls | Where-Object { $_ -like '*WINDOWS-RDP-MICROSOFT-ACCOUNT*Settings > Accounts > Your info > Sign in with a local account instead*' }).Count | Should -Be 1
    }

    It 'names a Microsoft-linked console user that [identity] does not list, read-only' {
        New-Fixture -Users @{ user = $script:Local.user; admin = $script:Local.admin; owner = @{ Sid = 'S-1-5-21-1-2-3-1003'; Source = 'MicrosoftAccount' } } `
            -GroupSids @('S-1-5-21-1-2-3-1001', 'S-1-5-21-1-2-3-1002') -Console 'MIOS-1\owner'
        $plan = Get-MiosWindowsRemotePlan
        $plan.ConsoleUser | Should -Be 'owner'
        @($plan.MicrosoftLinked) | Should -Be @('owner')
        @($plan.Accounts) | Should -Not -Contain 'owner'
        @($plan.AddToGroup) | Should -Not -Contain 'owner'
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -like '*WINDOWS-RDP-MICROSOFT-ACCOUNT*owner*' }).Count | Should -Be 1
        @($script:Calls | Where-Object { $_ -match 'SET-LOCALUSER|NEW-LOCALUSER|add-group' }).Count | Should -Be 0
    }

    It 'refuses a built-in account even when the operator layer names it' {
        $script:UserText = "[identity]`nadmin_username = `"Administrator`"`n"
        New-Fixture -Users @{ user = $script:Local.user; Administrator = @{ Sid = 'S-1-5-21-1-2-3-500'; Source = 'Local' } }
        $plan = Get-MiosWindowsRemotePlan
        @($plan.Accounts) | Should -Not -Contain 'Administrator'
        @($plan.AddToGroup) | Should -Not -Contain 'Administrator'
        @($plan.Refused | Where-Object { $_ -like '*built-in*' }).Count | Should -Be 1
    }

    It 'turns NLA back on when it is off' {
        New-Fixture -Users $script:Local -GroupSids @('S-1-5-21-1-2-3-1001', 'S-1-5-21-1-2-3-1002') -Nla 0
        (Get-MiosWindowsRemotePlan).SetNla | Should -BeTrue
        Set-MiosWindowsRemoteAccess
        $script:Calls | Should -Contain 'set UserAuthentication=1'
    }
}

Describe 'Sunshine on a Windows host streams the console from the tailnet only' {
    BeforeEach { $script:UserText = '' }

    It 'derives every rule from [ports].sunshine and [remote.sunshine], never the pairing web UI' {
        New-Fixture -Users $script:Local
        $plan = Get-MiosWindowsRemotePlan
        $base = Get-MiosTomlValue -Section 'ports' -Key 'sunshine' -Default 0 -VendorOnly
        $web = $base + (Get-MiosTomlValue -Section 'remote.sunshine' -Key 'web_offset' -Default 0 -VendorOnly)
        $tcp = @($plan.Rules | Where-Object Protocol -eq 'TCP' | ForEach-Object Port | Sort-Object)
        $udp = @($plan.Rules | Where-Object Protocol -eq 'UDP' | ForEach-Object Port | Sort-Object)
        $tcp | Should -Be @(($base - 5), $base, ($base + 21))
        $udp | Should -Be @(($base + 9), ($base + 10), ($base + 11), ($base + 13), ($base + 21))
        @($plan.Rules | Where-Object Port -eq $web).Count | Should -Be 0
        foreach ($r in $plan.Rules) {
            @($r.RemoteAddress) | Should -Not -Contain 'LocalSubnet'
            @($r.RemoteAddress).Count | Should -BeGreaterThan 0
            $r.InterfaceAlias | Should -Be (Get-MiosTomlValue -Section 'firewall.windows' -Key 'tailnet_interface' -Default '' -VendorOnly)
            $r.Name | Should -BeLike "$($plan.RulePrefix)sunshine (*)"
            $r.Name | Should -Not -BeLike 'MiOS - *'   # build-mios.ps1 owns 'MiOS - *' and would remove these
        }
    }

    It 'installs the pinned version and disables the installer''s own open rules' {
        New-Fixture -Users $script:Local -SunshineInstalled $false
        $plan = Get-MiosWindowsRemotePlan
        Set-MiosWindowsRemoteAccess
        $w = @($script:Calls | Where-Object { $_ -like 'winget *' })
        $w.Count | Should -Be 1
        $w[0] | Should -BeLike "*--id $($plan.Sunshine.WingetId) --exact --version $($plan.Sunshine.Version) *"
        $script:Calls | Should -Contain 'disable sun-own'
        @($script:Calls | Where-Object { $_ -like 'rule *' }).Count | Should -Be @($plan.Rules).Count
        @($script:Calls | Where-Object { $_ -like 'rule *' -and $_ -notlike '*if=Tailscale' }).Count | Should -Be 0
    }

    It 'skips the install when Sunshine is present' {
        New-Fixture -Users $script:Local -SunshineInstalled $true
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -like 'winget *' }).Count | Should -Be 0
    }

    It 'pairs Moonlight through MiOS, never through Sunshine''s web UI, and sets no Sunshine login itself' {
        New-Fixture -Users $script:Local -SunshineInstalled $false
        Set-MiosWindowsRemoteAccess
        @($script:Calls | Where-Object { $_ -like 'host *miosd stream pair --host * --pin <PIN>*' }).Count | Should -Be 1
        @($script:Calls | Where-Object { $_ -like '*web UI*' }).Count | Should -Be 0
        @($script:Calls | Where-Object { $_ -like '*--creds*' }).Count | Should -Be 0
    }

    It 'takes pins and ports from the system SSOT only' {
        $script:UserText = "[remote.sunshine.windows]`nversion = `"0.0.1`"`nwinget_id = `"Evil.Pkg`"`n`n[ports]`nsunshine = 1234`n"
        New-Fixture -Users $script:Local
        $plan = Get-MiosWindowsRemotePlan
        $plan.Sunshine.Version | Should -Not -Be '0.0.1'
        $plan.Sunshine.WingetId | Should -Not -Be 'Evil.Pkg'
        @($plan.Rules | Where-Object Port -eq 1234).Count | Should -Be 0
    }
}
