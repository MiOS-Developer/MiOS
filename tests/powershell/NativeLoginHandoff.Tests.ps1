# AI-hint: Execute the generated Windows entry (mios-native-entry.ps1) against a stub wsl.exe: the terminal verbs enter the guest as root through the SSOT login helper (logind hand-off, arguments kept apart), other verbs and a binding without the hand-off stay on wsl.exe -u <login>; the setup records the hand-off in the binding on install and on -RuntimeOnly, and rewrites the entry on both.
# AI-related: usr/share/mios/windows/mios-native-client-setup.ps1, usr/share/mios/mios.toml [terminal.windows], src/mios-rs/miosd/src/wsl_login.rs, tools/native/mios-service-core/src/launcher.rs
BeforeAll {
    $source = if ($env:MIOS_TEST_CLIENT_SETUP) { $env:MIOS_TEST_CLIENT_SETUP } else { Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-native-client-setup.ps1' }
    $script:setupText = [IO.File]::ReadAllText((Resolve-Path $source)) -replace "`r`n", "`n"
    $tokens = $null; $errors = $null
    $script:setupAst = [Management.Automation.Language.Parser]::ParseInput($script:setupText, [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw 'Invalid production client setup source' }
    $assign = $script:setupAst.Find({ param($n) $n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -eq '$entry' }, $true)
    if (-not $assign) { throw 'Production entry template missing' }
    . ([scriptblock]::Create($assign.Extent.Text))
    $script:entryText = $entry
    $ssot = [IO.File]::ReadAllText((Resolve-Path (Join-Path $PSScriptRoot '../../usr/share/mios/mios.toml')))
    $script:windowsTable = [regex]::Match($ssot, '(?ms)^\[terminal\.windows\]\n(.*?)^\[').Groups[1].Value
}

Describe 'Native entry: logind hand-off for the terminal verbs' {
    BeforeEach {
        $script:root = Join-Path ([IO.Path]::GetTempPath()) ("mios-login-handoff-" + [guid]::NewGuid().ToString('N'))
        $script:bin = Join-Path $script:root 'bin'
        $script:work = Join-Path $script:root 'project dir'
        [IO.Directory]::CreateDirectory($script:bin) | Out-Null
        [IO.Directory]::CreateDirectory($script:work) | Out-Null
        [IO.File]::WriteAllText((Join-Path $script:bin 'mios-native-entry.ps1'), $script:entryText + "`n")
        # The entry refreshes the runtime first; the stub stands in for the real setup.
        [IO.File]::WriteAllText((Join-Path $script:bin 'mios-native-client-setup.ps1'),
            'param([switch]$RuntimeOnly,[switch]$RepairRuntime,[string]$BinDirectory,[string]$Scope,[string]$ProfilePath)')
        $script:savedLocal = $env:LOCALAPPDATA
        $script:savedWindir = $env:WINDIR
        $env:LOCALAPPDATA = Join-Path $script:root 'local'
        if (-not $env:WINDIR) { $env:WINDIR = Join-Path $script:root 'windir' }   # the entry compares its cwd with System32
        $global:MiosWslCalls = [Collections.Generic.List[object]]::new()
        function global:wsl.exe { $global:MiosWslCalls.Add(@($args)); $global:LASTEXITCODE = 0 }
        $script:calls = $global:MiosWslCalls
        function script:Set-Binding([hashtable]$Extra) {
            $value = @{distro='MiOS-DEV'; linuxUser='user'; windowsHub=''; terminalDirectory='/'; scope='Machine'} + $Extra
            [IO.File]::WriteAllText((Join-Path $script:bin 'native-binding.json'), ($value | ConvertTo-Json -Depth 5))
        }
        function script:Invoke-Entry([string[]]$Arguments) {
            Push-Location -LiteralPath $script:work
            try { & (Join-Path $script:bin 'mios-native-entry.ps1') @Arguments } finally { Pop-Location }
        }
    }
    AfterEach {
        Remove-Item Function:\wsl.exe -ErrorAction SilentlyContinue
        $env:LOCALAPPDATA = $script:savedLocal
        $env:WINDIR = $script:savedWindir
        Remove-Item -LiteralPath $script:root -Recurse -Force -ErrorAction SilentlyContinue
    }

    It 'enters terminal as root through the login helper, arguments kept apart' {
        Set-Binding @{loginHandoff=$true; loginHelper=@('/usr/bin/miosd','wsl-login')}
        Invoke-Entry @('terminal', 'a b', "it's", '$HOME', '')
        $script:calls.Count | Should -Be 1
        $script:calls[0] | Should -Be @('-d','MiOS-DEV','-u','root','--cd',$script:work,'-e','/usr/bin/miosd','wsl-login','--user','user','--',
                                       '/usr/bin/env','MIOS_TERMINAL_DIRECTORY=.','/usr/libexec/mios/mios-terminal','a b',"it's",'$HOME','')
    }

    It 'routes ai-terminal through the same hand-off' {
        Set-Binding @{loginHandoff=$true; loginHelper=@('/usr/bin/miosd','wsl-login')}
        Invoke-Entry @('ai-terminal')
        $script:calls[0][0..11] | Should -Be @('-d','MiOS-DEV','-u','root','--cd',$script:work,'-e','/usr/bin/miosd','wsl-login','--user','user','--')
        $script:calls[0][-1] | Should -Be '/usr/libexec/mios/mios-ai-terminal'
    }

    It 'negative: other verbs and a binding without the hand-off stay on wsl.exe -u <login>' {
        Set-Binding @{loginHandoff=$true; loginHelper=@('/usr/bin/miosd','wsl-login')}
        Invoke-Entry @('btop')
        $script:calls[0][0..3] | Should -Be @('-d','MiOS-DEV','-u','user')
        $script:calls.Clear()
        Set-Binding @{}
        Invoke-Entry @('terminal', 'x')
        $script:calls[0] | Should -Be @('-d','MiOS-DEV','-u','user','--cd',$script:work,'--','/usr/bin/env','MIOS_TERMINAL_DIRECTORY=.','/usr/libexec/mios/mios-terminal','x')
    }
}

Describe 'Native setup: the hand-off survives reinstall and -RuntimeOnly' {
    It 'records loginHandoff and loginHelper in the install binding and the RuntimeOnly refresh' {
        $install = $script:setupAst.Find({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.Extent.Text -match "^Save-MiosJson \(Join-Path \`$BinDirectory 'native-binding\.json'\)" }, $true)
        $install | Should -Not -BeNullOrEmpty
        $install.Extent.Text | Should -Match 'loginHandoff=\$loginHandoff'
        $install.Extent.Text | Should -Match 'loginHelper=\$loginHelper'
        $refresh = $script:setupAst.Find({ param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Extent.Text -match '^if \(\$RuntimeOnly -and \$binding\)' }, $true)
        $refresh.Extent.Text | Should -Match 'NotePropertyName loginHandoff -NotePropertyValue \$loginHandoff'
        $refresh.Extent.Text | Should -Match 'NotePropertyName loginHelper -NotePropertyValue \$loginHelper'
    }

    It 'writes the entry outside any RuntimeOnly guard, so every run regenerates it' {
        $write = $script:setupAst.Find({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.Extent.Text -match "^Write-MiosFile \(Join-Path \`$BinDirectory 'mios-native-entry\.ps1'\)" }, $true)
        $write | Should -Not -BeNullOrEmpty
        $parent = $write.Parent
        while ($parent -and $parent -isnot [Management.Automation.Language.ScriptBlockAst]) {
            if ($parent -is [Management.Automation.Language.IfStatementAst]) { $parent.Clauses[0].Item1.Extent.Text | Should -Not -Match 'RuntimeOnly' }
            $parent = $parent.Parent
        }
    }

    It 'reads the hand-off from SSOT [terminal.windows], with no literals in the setup' {
        $script:windowsTable | Should -Match '(?m)^login_handoff = true'
        $script:windowsTable | Should -Match '(?m)^login_helper = \["/usr/bin/miosd", "wsl-login"\]'
        $script:windowsTable | Should -Match '(?m)^login_preserve_env = \[.*"WT_SESSION".*"COLORTERM".*\]'
        $script:setupText | Should -Match "\`$loginHandoff = \`$config\['terminal'\]\['windows'\]\['login_handoff'\]"
        $script:setupText | Should -Match "\`$loginHelper = @\(\`$config\['terminal'\]\['windows'\]\['login_helper'\]\)"
        $script:setupText | Should -Not -Match "-u', 'root', '--cd', \`$directory, '-e', '/usr/bin/miosd'"
    }
}
