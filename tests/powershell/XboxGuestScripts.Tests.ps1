# AI-hint: Pester tests for the PowerShell scripts a MiOS-Xbox image is built with and runs: the Verify, Hydrate and Retry stages of MiOS-Xbox.Provision.ps1, the console output of the OS-control server, the no-download mode of mios-ssh-setup.ps1, and the offline steps of New-MiOSXboxImage.ps1. Fakes and temporary folders only: no registry, service or network of the host is read or written.
# AI-related: usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1, usr/share/mios/windows/build/New-MiOSXboxImage.ps1, usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1, usr/share/mios/windows/mios-ssh-setup.ps1, usr/share/mios/windows/mios-oscontrol-server.ps1
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $win = Join-Path (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath 'usr/share/mios/windows'
    $script:Text = @{}; $script:Ast = @{}
    foreach ($rel in 'build/MiOS-Xbox.Provision.ps1', 'build/New-MiOSXboxImage.ps1', 'build/MiOS-Xbox-Worker.ps1', 'mios-ssh-setup.ps1', 'mios-oscontrol-server.ps1') {
        $name = Split-Path -Leaf $rel
        $script:Text[$name] = [IO.File]::ReadAllText((Join-Path $win $rel)).Replace("`r`n", "`n")
        $errs = $null
        $script:Ast[$name] = [System.Management.Automation.Language.Parser]::ParseInput($script:Text[$name], [ref]$null, [ref]$errs)
        @($errs) -join '; ' | Should -BeNullOrEmpty
    }
    $script:SshSetup = Join-Path $win 'mios-ssh-setup.ps1'
    function Get-Functions([string]$File, [string[]]$Names) {
        foreach ($name in $Names) {
            $script:Ast[$File].Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }.GetNewClosure(), $true).Extent.Text
        }
    }
    function Get-Stage([string]$Stage) {
        $script:Ast['MiOS-Xbox.Provision.ps1'].Find({ param($n) $n -is [System.Management.Automation.Language.IfStatementAst] -and $n.Clauses[0].Item1.Extent.Text -eq "`$Stage -eq '$Stage'" -and $n.Clauses[0].Item2.Statements.Count -gt 1 }.GetNewClosure(), $true).Extent.Text
    }
    # The Verify stage has no block of its own: it is the rest of the script.
    function Get-Verify { ($script:Text['MiOS-Xbox.Provision.ps1'] -split '# Verify \(SYSTEM\)', 2)[1] }
    # Asserts that each text is in $In after the one before it.
    function Assert-Order([string]$In, [string[]]$Parts) {
        $at = 0
        foreach ($part in $Parts) {
            $found = $In.IndexOf($part, $at, [StringComparison]::Ordinal)
            $(if ($found -lt 0) { "missing or out of order: $part" }) | Should -BeNullOrEmpty
            $at = $found
        }
    }
    $script:Tmp = Join-Path ([IO.Path]::GetTempPath()) ('mios-xbox-guest-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $script:Tmp | Out-Null
    class FakeKey {
        [hashtable]$Store; [string]$Path; [hashtable]$Count
        FakeKey([hashtable]$store, [string]$path, [hashtable]$count) { $this.Store = $store; $this.Path = $path; $this.Count = $count }
        [object] OpenSubKey([string]$k, [bool]$w) { $p = "$($this.Path)\$k"; if ($this.Store.ContainsKey($p)) { return [FakeKey]::new($this.Store, $p, $this.Count) }; return $null }
        [object] CreateSubKey([string]$k) { $p = "$($this.Path)\$k"; if (-not $this.Store.ContainsKey($p)) { $this.Store[$p] = @{} }; return [FakeKey]::new($this.Store, $p, $this.Count) }
        [string[]] GetValueNames() { return @($this.Store[$this.Path].Keys) }
        [object] GetValue([string]$n, $d, $o) { return $this.Store[$this.Path][$n].V }
        [string] GetValueKind([string]$n) { return $this.Store[$this.Path][$n].K }
        [void] SetValue([string]$n, $v, [string]$kind) { $this.Store[$this.Path][$n] = @{ V = $v; K = $kind }; $this.Count.Writes++ }
        [void] DeleteValue([string]$n) { $this.Store[$this.Path].Remove($n); $this.Count.Writes++ }
        [void] Close() { }
    }
    $script:NewKey = { param($Store, $Count) [FakeKey]::new($Store, 'U', $Count) }
}

AfterAll { Remove-Item -LiteralPath $script:Tmp -Recurse -Force }

Describe 'MiOS-Xbox.Provision.ps1' {
    It 'removes the finished hydrate task as SYSTEM, never as the user' {
        $text = $script:Text['MiOS-Xbox.Provision.ps1']
        $text.Contains('Unregister-ScheduledTask -TaskPath $hydrateTask[0]') | Should -Be $true
        $text.Contains("'provision-{0}.log'") | Should -Be $true
        (Get-Stage 'Hydrate').Contains('Unregister-ScheduledTask') | Should -Be $false
    }

    It 'repairs AutoLogon and the user values before it records them' {
        $verify = Get-Verify
        Assert-Order $verify @("[string](Get-Prop `$w0 'DefaultUserName') -eq `$deskName", "Remove-ItemProperty -Path `$wlPath -Name 'AutoLogonCount'", '$autologon = [ordered]', 'user_defaults = $userDefaults')
        Assert-Order $verify @('Set-MiOSUserValue $uroot $it', 'user_defaults = $userDefaults')
        $verify.Contains('persisted_at = $persistedAt') | Should -Be $true
    }

    It 'records the listeners and cached answer files' {
        Assert-Order (Get-Verify) @("`$names += 'sshd', 'TermService', 'WinRM'", "@('rdp', ", "@('winrm', ", "@('ssh', ", 'Get-NetTCPConnection -State Listen', "'Panther\unattend.xml'", 'listening = $listen; answer_file_cache = @($answerCache)')
    }

    It 'checks a queued installer before it runs it again' {
        $retry = Get-Stage 'Retry'
        foreach ($part in 'MSDTC', 'Get-FileHash', 'Unregister-ScheduledTask', 'retry.json') { $retry.Contains($part) | Should -Be $true }
        $retry -match 'Start-Service[^\n]*SilentlyContinue' | Should -Be $false
    }

    It 'sets drifted user values once and refuses an unknown type' {
        . ([scriptblock]::Create((Get-Functions 'MiOS-Xbox.Provision.ps1' 'Get-Prop', 'Merge-MiOSKv', 'Set-MiOSUserValue') -join "`n"))
        $cv = 'Software\Microsoft\Windows\CurrentVersion'; $dx = 'Software\Microsoft\DirectX\UserGpuPreferences'
        $store = @{
            "U\$cv\Search" = @{ SearchboxTaskbarMode = @{ V = 2; K = 'DWord' } }
            "U\$cv\Themes\Personalize" = @{ AppsUseLightTheme = @{ V = 1; K = 'DWord' } }
            'U\Control Panel\Desktop' = @{ Wallpaper = @{ V = 'C:\img0.jpg'; K = 'String' } }
            "U\$dx" = @{ DirectXUserGlobalSettings = @{ V = 'SwapEffectUpgradeEnable=1;AutoHDREnable=0;'; K = 'String' } }
            "U\$cv\Run" = @{ OneDriveSetup = @{ V = 'x'; K = 'String' } }
        }
        $items = @(
            @{ key = "$cv\Search"; name = 'SearchboxTaskbarMode'; type = 'REG_DWORD'; data = 0 }
            @{ key = "$cv\Themes\Personalize"; name = 'AppsUseLightTheme'; type = 'REG_DWORD'; data = 0 }
            @{ key = 'Control Panel\Desktop'; name = 'Wallpaper'; type = 'REG_SZ'; data = '' }
            @{ key = $dx; name = 'DirectXUserGlobalSettings'; type = 'REG_SZ'; data = 1; kv_field = 'AutoHDREnable' }
            @{ key = "$cv\Run"; name = 'OneDriveSetup'; delete = $true }
            @{ key = 'Software\X'; name = 'Big'; type = 'REG_DWORD'; data = 4294967295 }
            @{ key = 'Software\X'; name = 'Absent'; type = 'REG_DWORD'; data = 1 }
        ) | ForEach-Object { [pscustomobject]$_ }
        $count = @{ Writes = 0 }
        $root = & $script:NewKey $store $count
        @($items | ForEach-Object { Set-MiOSUserValue $root $_ }) -join ' ' | Should -Be ((@('True') * 7) -join ' ')
        $count.Writes | Should -Be 7
        @($items | ForEach-Object { Set-MiOSUserValue $root $_ }) -join ' ' | Should -Be ((@('False') * 7) -join ' ')
        $count.Writes | Should -Be 7
        $store["U\$cv\Search"].SearchboxTaskbarMode.V | Should -Be 0
        $store["U\$cv\Themes\Personalize"].AppsUseLightTheme.V | Should -Be 0
        $store['U\Control Panel\Desktop'].Wallpaper.V | Should -Be ''
        $store["U\$dx"].DirectXUserGlobalSettings.V | Should -Be 'SwapEffectUpgradeEnable=1;AutoHDREnable=1;'
        $store["U\$cv\Run"].ContainsKey('OneDriveSetup') | Should -Be $false
        $store['U\Software\X'].Big.V | Should -Be -1
        $store['U\Software\X'].Big.K | Should -Be 'DWord'
        $why = try { Set-MiOSUserValue $root ([pscustomobject]@{ key = 'K'; name = 'N'; type = 'REG_BINARY'; data = 1 }) } catch { $_.Exception.Message }
        $why | Should -Be 'unsupported DEFAULT_USER value type REG_BINARY'
    }

    It 'writes nothing outside the user profile while it hydrates' {
        $state = Join-Path $script:Tmp 'state'; $local = Join-Path $script:Tmp 'local'
        New-Item -ItemType Directory -Path $state, $local | Out-Null
        $spec = Join-Path $state 'xbox-spec.json'
        [IO.File]::WriteAllText($spec, '{"projection": "guest", "spec": {"provision": {"hydrate_task": "MiOS\\MiOS-StoreHydrate"}, "store_hydrate": {"packages": [{"name": "Microsoft.GamingServices", "store_id": "9MWPM2CQNLHN"}]}}}')
        # The account name can only be read on Windows.
        $stage = $script:Text['MiOS-Xbox.Provision.ps1'].Replace('[Security.Principal.WindowsIdentity]::GetCurrent().Name', "'MIOS\user'")
        function Get-AppxPackage { param($Name, [switch]$AllUsers, $ErrorAction) }
        function Get-Command { param($Name, $ErrorAction) }
        $old = $env:LOCALAPPDATA
        try {
            $env:LOCALAPPDATA = $local
            $said = & ([scriptblock]::Create($stage)) -Stage Hydrate -SpecPath $spec -StateDir $state
        } finally { $env:LOCALAPPDATA = $old }
        ($said -join "`n").Contains('winget not available yet') | Should -Be $true
        $record = [IO.File]::ReadAllText((Join-Path $local 'MiOS/hydrate-state.json')) | ConvertFrom-Json
        @($record.pending) -join ' ' | Should -Be 'Microsoft.GamingServices'
        Test-Path -LiteralPath (Join-Path $local 'MiOS/provision-hydrate.log') | Should -Be $true
        @(Get-ChildItem -LiteralPath $state).Name -join ' ' | Should -Be 'xbox-spec.json'
    }
}

Describe 'mios-oscontrol-server.ps1' {
    It 'goes on when it has no console' {
        . ([scriptblock]::Create((Get-Functions 'mios-oscontrol-server.ps1' 'Write-MiosStatus', 'Info', 'Ok', 'Warn') -join "`n"))
        $script:Tried = 0
        function Write-Host { $script:Tried++; throw [System.Management.Automation.Host.HostException]::new('The handle is invalid') }
        $ErrorActionPreference = 'Stop'
        Info 'a'; Ok 'b'; Warn 'c'
        $script:Tried | Should -Be 3
    }
}

Describe 'mios-ssh-setup.ps1' {
    It 'never downloads the inbox server' {
        $text = $script:Text['mios-ssh-setup.ps1']
        $inbox = (($text -split 'if\(\$InboxOpenSsh\)\{\n', 2)[1] -split '\} else \{', 2)[0]
        $inbox.Contains('OpenSSH.Server') | Should -Be $true
        $inbox -match 'Invoke-WebRequest|Invoke-RestMethod|Resolve-MiOSOpenSshRelease' | Should -Be $false
        $dir = Join-Path $script:Tmp 'ssh'; New-Item -ItemType Directory -Path $dir | Out-Null
        $settings = @{ port = 8100; windows = @{ root = $dir; config_relative = 'config'; install_relative = 'bin' } }
        [IO.File]::WriteAllText("$dir/settings.json", ($settings | ConvertTo-Json))
        [IO.File]::WriteAllText("$dir/keys", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixtureOnly test`n")
        function Invoke-WebRequest { throw 'NETWORK' }
        function Invoke-RestMethod { throw 'NETWORK' }
        $old = $env:SystemRoot
        $why = try {
            $env:SystemRoot = Join-Path $dir 'Windows'
            & $script:SshSetup -SettingsPath "$dir/settings.json" -AuthorizedKeysPath "$dir/keys" -InboxOpenSsh
        } catch { $_.Exception.Message } finally { $env:SystemRoot = $old }
        $why -match 'inbox OpenSSH server is not installed' | Should -Be $true
    }

    It 'waits until the port listens' {
        $script:Text['mios-ssh-setup.ps1'] -match 'while\(-not \(Get-NetTCPConnection -State Listen -LocalPort \(\[int\]\$settings\.port\)[^\n]*Start-Sleep' | Should -Be $true
    }
}

Describe 'New-MiOSXboxImage.ps1' {
    It 'bakes the capability from the staged files and fails without it' {
        $text = $script:Text['New-MiOSXboxImage.ps1']
        foreach ($part in 'Add-WindowsCapability -Path $mount -Name $c.Name -Source $FodDir -LimitAccess', 'capability $cap not baked', 'orphan Services key') { $text.Contains($part) | Should -Be $true }
        $text.Contains('setupcomplete (online)') | Should -Be $false
        $script:Text['MiOS-Xbox-Worker.ps1'].Contains("FodDir = (Join-Path `$job 'fod')") | Should -Be $true
    }

    It 'leaves the first boot command of Windows alone' {
        $code = ($script:Text['New-MiOSXboxImage.ps1'] -split "`n" | Where-Object { $_ -notmatch '^\s*#' }) -join "`n"
        $code -match "MiOS_SYS\\Setup['`"]?\s+/v\s+(SetupType|CmdLine)" | Should -Be $false
        $code -match 'SetupType\s*=\s*2' | Should -Be $false
        $code.Contains('is hooked') | Should -Be $true
    }

    It 'sets the time zone of the spec before it loads a registry hive' {
        $text = $script:Text['New-MiOSXboxImage.ps1']
        $text -match '\$tz\s*=\s*\[string\]\(Need \$doc\.region\.timezone\b' | Should -Be $true
        Assert-Order $text @('Mount-WindowsImage', 'dism.exe /English "/Image:$mount" "/Set-TimeZone:$tz"', 'reg.exe load')
        $text.IndexOf('reg.exe load') | Should -Be $text.IndexOf('reg.exe load', $text.IndexOf('"/Set-TimeZone:$tz"'))
    }

    It 'logs to the serial port through the port class' {
        foreach ($name in 'New-MiOSXboxImage.ps1', 'MiOS-Xbox.Provision.ps1') {
            $script:Text[$name].Contains('System.IO.Ports.SerialPort') | Should -Be $true
            $script:Text[$name] -match 'AppendAllText\(\s*[''"]\\\\\.\\COM' | Should -Be $false
        }
    }
}
