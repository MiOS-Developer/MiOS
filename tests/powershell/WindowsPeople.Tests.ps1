# AI-hint: Pester tests for Get-MiOS.ps1's people of mios.toml on Windows (SSOT ADDS USERS): a [users.<name>] entry of the host tier with os "windows" becomes a LOCAL standard account, made switched off and without a password, never a Microsoft account or an administrator; removed people are switched off, never deleted; what mios-people refuses on Linux is refused here too; accounts MiOS did not make are never taken over; no login while the login database lets every local program in; the first sign-in is opened only from the owner's own console session. Every Windows cmdlet is a recording stub.
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).ProviderPath
    $script:VendorText = [IO.File]::ReadAllText((Join-Path $script:RepoRoot 'usr\share\mios\mios.toml'))
    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $script:RepoRoot 'Get-MiOS.ps1'), [ref]$tokens, [ref]$errs)
    $want = @('Get-MiosTomlStringArray', 'ConvertFrom-MiosPeopleValue', 'Get-MiosTomlPeople',
              'Get-MiosHostOrVendorValue', 'Get-MiosWindowsPeoplePlan', 'Set-MiosWindowsPeople', 'Open-MiosPersonFirstSignIn')
    foreach ($name in $want) {
        $fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $false)
        if (-not $fn) { throw "Get-MiOS.ps1 has no function $name" }
        . ([scriptblock]::Create($fn.Extent.Text))
    }
    function Resolve-MiosVendorTomlText { return $script:VendorText }
    function Resolve-MiosOperatorTomlText { return '' }
    Import-Module (Join-Path $script:RepoRoot 'automation\lib\MiOS.Toml.psm1') -Force -DisableNameChecking
    function Get-MiosTomlLayerSet { @([pscustomobject]@{ Path = '(user)'; Tier = 'host'; Text = (Resolve-MiosOperatorTomlText) }, [pscustomobject]@{ Path = '(vendor)'; Tier = 'vendor'; Text = (Resolve-MiosVendorTomlText) }) }
    Set-MiosTomlLayerProvider { Get-MiosTomlLayerSet }
    function Get-MiosHostTomlTexts { return , [string[]]$script:HostTexts }
    function Get-MiosTailnetSelfName { return $script:SelfName }

    $script:Marker = 'MiOS person (mios.toml)'
    $script:Gaboo = "[users.gaboo]`ndisplay  = `"Gaboo`"`nuid      = 2000`nmachines = [`"*`"]`nos       = [`"linux`", `"windows`"]`n"
    $script:Open = "[accounts.people]`nlogins_before_database_closed = true`n"

    function New-Fixture {
        param([string[]]$HostTexts, [hashtable]$Users = @{}, [string[]]$UsersGroup = @(), [string]$SelfName = 'mios-x570')
        $script:Calls = [System.Collections.Generic.List[string]]::new()
        $script:HostTexts = $HostTexts; $script:FakeUsers = $Users; $script:FakeGroup = $UsersGroup; $script:SelfName = $SelfName
    }
    function New-FakeUser {
        param([string]$Rid, [string]$Description = '', [bool]$Enabled = $false, $PasswordLastSet = $null, [string]$Source = 'Local', [string]$FullName = '')
        @{ Sid = "S-1-5-21-1-2-3-$Rid"; Description = $Description; Enabled = $Enabled; PasswordLastSet = $PasswordLastSet; Source = $Source; FullName = $FullName }
    }
    function Get-LocalUser {
        param($Name, $ErrorAction)
        $all = foreach ($k in $script:FakeUsers.Keys) {
            $u = $script:FakeUsers[$k]
            [pscustomobject]@{ Name = $k; SID = $u.Sid; Description = $u.Description; Enabled = $u.Enabled
                               PasswordLastSet = $u.PasswordLastSet; PrincipalSource = $u.Source; FullName = $u.FullName }
        }
        if ($PSBoundParameters.ContainsKey('Name')) {
            $one = @($all | Where-Object { $_.Name -eq $Name })
            if (-not $one.Count) { throw "User $Name was not found." }
            return $one[0]
        }
        return @($all)
    }
    function Get-LocalGroupMember { param($SID, $ErrorAction) @($script:FakeGroup | ForEach-Object { [pscustomobject]@{ SID = $_ } }) }
    function New-LocalUser {
        param($Name, $FullName, $Description, [switch]$NoPassword, $Password, [switch]$AccountNeverExpires, [switch]$Disabled, $ErrorAction)
        $script:Calls.Add("new $Name full=$FullName desc=$Description nopassword=$NoPassword password=$([bool]$Password) disabled=$Disabled")
    }
    function Set-LocalUser { param($Name, $FullName, $Password, $ErrorAction) $script:Calls.Add("set $Name full=$FullName password=$([bool]$Password)") }
    function Add-LocalGroupMember { param($SID, $Member, $ErrorAction) $script:Calls.Add("add-group $SID $Member") }
    function Enable-LocalUser { param($Name, $ErrorAction) $script:Calls.Add("enable $Name") }
    function Disable-LocalUser { param($Name, $ErrorAction) $script:Calls.Add("disable $Name") }
    function Remove-LocalUser { $script:Calls.Add('REMOVE-LOCALUSER') }
    function net.exe { $script:Calls.Add("net $($args -join ' ')"); $global:LASTEXITCODE = 0 }
    function Write-Host { param([Parameter(Position = 0)]$Object, $ForegroundColor) $script:Calls.Add("host $Object") }
}

Describe 'People of mios.toml on Windows' {
    It 'makes no login while the login database lets every local program in' {
        New-Fixture -HostTexts @($script:Gaboo)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Create.Count | Should -Be 0
        ($plan.Refused -join ' ') | Should -Match 'not create gaboo'
    }

    It 'makes a local standard account, switched off and without a password' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open)
        Set-MiosWindowsPeople
        $script:Calls | Should -Contain "new gaboo full=Gaboo desc=$($script:Marker) nopassword=True password=False disabled=True"
        $script:Calls | Should -Contain 'add-group S-1-5-32-545 gaboo'
        @($script:Calls | Where-Object { $_ -match 'S-1-5-32-544|REMOVE|enable ' }).Count | Should -Be 0
    }

    It 'only prints with -Check' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open)
        Set-MiosWindowsPeople -Check
        @($script:Calls | Where-Object { $_ -notmatch '^host ' }).Count | Should -Be 0
        ($script:Calls -join "`n") | Should -Match "would make the local account 'gaboo'"
    }

    It 'changes nothing on a second run' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker -FullName 'Gaboo') } -UsersGroup @('S-1-5-21-1-2-3-2000')
        Set-MiosWindowsPeople
        @($script:Calls | Where-Object { $_ -notmatch '^host ' }).Count | Should -Be 0
    }

    It 'switches off a removed person and never deletes the account' {
        New-Fixture -HostTexts @($script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker -Enabled $true -PasswordLastSet (Get-Date)) }
        Set-MiosWindowsPeople
        $script:Calls | Should -Contain 'disable gaboo'
        $script:Calls | Should -Not -Contain 'REMOVE-LOCALUSER'
    }

    It 'never takes over or switches off an account MiOS did not make' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 1001 'Someone else'); kabu = (New-FakeUser 1002 '' -Enabled $true) }
        $plan = Get-MiosWindowsPeoplePlan
        ($plan.Refused -join ' ') | Should -Match "'gaboo' exists that MiOS did not make"
        $plan.Disable.Count | Should -Be 0
        $plan.Create.Count | Should -Be 0
    }

    It 'refuses an administrator''s group without admin = true, the owner''s number and a long name' {
        $bad = "[users.anna]`nuid = 2001`nos = [`"windows`"]`ngroups = [`"S-1-5-32-544`"]`n" +
               "[users.bert]`nuid = 1000`nos = [`"windows`"]`n" +
               "[users.abcdefghijklmnopqrstu]`nuid = 2003`nos = [`"windows`"]`n"
        New-Fixture -HostTexts @($bad, $script:Open)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Create.Count | Should -Be 0
        $plan.Refused.Count | Should -Be 3
    }

    It 'refuses what mios-people refuses on Linux, so a refused entry changes nothing anywhere' {
        $bad = "[users.anna]`nuid = 2001`nos = [`"windows`"]`ndispaly = `"Anna`"`n" +             # a mistyped key
               "[users.mios-editor]`nuid = 2002`nos = [`"windows`"]`n" +                       # [accounts].keep
               "[users.operator]`nuid = 2003`nos = [`"windows`"]`n" +                          # a database role's account
               "[users.carl]`nuid = 2004`nos = [`"windows`"]`n" +
               "[users.dora]`nuid = 2004`nos = [`"windows`"]`n" +                              # one number for two
               "[users.emil]`nuid = 2005`nos = [`"windows`"]`nservices = [`"code-server`"]`n" + # an administrator's service
               "[users.fritz]`nuid = 2006`nos = [`"windows`", `"macos`"]`n" +
               "[users.greta]`nuid = 2007`nos = [`"windows`"]`nenabled = `"yes`"`n" +
               "[users.hans]`nuid = 2008`nos = [`"windows`"]`nservices = [`"nowhere`"]`n"
        New-Fixture -HostTexts @($bad, $script:Open) -Users @{ anna = (New-FakeUser 2001 $script:Marker -Enabled $true -PasswordLastSet (Get-Date)) }
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Create.Count | Should -Be 0
        $plan.Disable.Count | Should -Be 0 -Because 'a refused entry keeps its account as it is'
        ($plan.Refused -join "`n") | Should -Match 'anna\]: unknown keys dispaly'
        foreach ($n in 'mios-editor', 'operator', 'carl', 'dora', 'emil', 'fritz', 'greta', 'hans') {
            ($plan.Refused -join "`n") | Should -Match ([regex]::Escape("[users.$n]"))
        }
        $plan.Refused.Count | Should -Be 9
    }

    It 'takes an administrator''s service with admin = true' {
        New-Fixture -HostTexts @(($script:Gaboo + "admin = true`nservices = [`"portal`", `"code-server`"]`n"), $script:Open)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Refused.Count | Should -Be 0
        $plan.Create.Name | Should -Be 'gaboo'
    }

    It 'reads past the person''s MiOS AI rules, over several lines too' {
        $rules = $script:Gaboo + "allowed_verbs = [`n  `"web_search`",`n]`nrpm_limit = 30`ndaily_budget = 1.5`n"
        New-Fixture -HostTexts @($rules, $script:Open)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Refused.Count | Should -Be 0
        $plan.Create.Name | Should -Be 'gaboo'
    }

    It 'refuses a value of who the person is that is not on one line' {
        New-Fixture -HostTexts @("[users.anna]`nuid = 2001`nos = [`n  `"windows`",`n]`n", $script:Open)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Create.Count | Should -Be 0
        ($plan.Refused -join ' ') | Should -Match 'users.anna'
    }

    It 'leaves the owner to [identity]' {
        New-Fixture -HostTexts @("[users.user]`nuid = 2005`nos = [`"windows`"]`n", $script:Open)
        $plan = Get-MiosWindowsPeoplePlan
        $plan.Create.Count | Should -Be 0
    }

    It 'follows machines, and keeps the account while this machine''s name is unknown' {
        $b550 = $script:Gaboo.Replace('machines = ["*"]', 'machines = ["mios-b550"]')
        New-Fixture -HostTexts @($b550, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker -Enabled $true -PasswordLastSet (Get-Date)) }
        (Get-MiosWindowsPeoplePlan).Disable | Should -Contain 'gaboo'
        New-Fixture -HostTexts @($b550, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker -Enabled $true -PasswordLastSet (Get-Date)) } -SelfName ''
        (Get-MiosWindowsPeoplePlan).Disable.Count | Should -Be 0
    }
}

Describe 'The first sign-in' {
    BeforeEach { $script:SessionBefore = $env:SESSIONNAME }
    AfterEach { $env:SESSIONNAME = $script:SessionBefore }

    It 'opens only from the owner''s session at the screen' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker) }
        $env:SESSIONNAME = 'RDP-Tcp#3'
        { Open-MiosPersonFirstSignIn -Name gaboo } | Should -Throw
        $env:SESSIONNAME = $null
        { Open-MiosPersonFirstSignIn -Name gaboo } | Should -Throw
        @($script:Calls | Where-Object { $_ -match '^(net|enable)' }).Count | Should -Be 0
    }

    It 'lets Windows ask the person for their own password, and sets none itself' {
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker) }
        $env:SESSIONNAME = 'Console'
        Open-MiosPersonFirstSignIn -Name gaboo
        $script:Calls | Should -Contain 'net user gaboo /passwordreq:yes /logonpasswordchg:yes'
        $script:Calls | Should -Contain 'enable gaboo'
        @($script:Calls | Where-Object { $_ -match 'password=True' }).Count | Should -Be 0
    }

    It 'works once: not for a person who has a password, nor for an account MiOS did not make' {
        $env:SESSIONNAME = 'Console'
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 $script:Marker -PasswordLastSet (Get-Date)) }
        { Open-MiosPersonFirstSignIn -Name gaboo } | Should -Throw
        New-Fixture -HostTexts @($script:Gaboo, $script:Open) -Users @{ gaboo = (New-FakeUser 2000 'Someone else') }
        { Open-MiosPersonFirstSignIn -Name gaboo } | Should -Throw
    }
}
