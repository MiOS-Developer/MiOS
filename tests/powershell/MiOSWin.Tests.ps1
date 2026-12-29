# AI-hint: Pester characterization tests for MiOS.Win.psm1 Windows helper module.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$scriptDir = $PSScriptRoot
$winModulePath = Join-Path $scriptDir '../../automation/lib/MiOS.Win.psm1'

Describe "MiOS.Win.psm1 Module" {
    BeforeAll {
        # Pester 5 runs BeforeAll in a different scope from the
        # discovery-phase top level, so recompute paths here.
        $winModulePath = Join-Path $PSScriptRoot '../../automation/lib/MiOS.Win.psm1'
        Import-Module $winModulePath -Force -Global
    }

    $isWin = if (Get-Variable -Name IsWindows -ErrorAction SilentlyContinue) { $IsWindows } else { $true }
    # Resolving a Windows interpreter is meaningless on Linux, where CI runs
    # pwsh -- there is no pwsh.exe and no %WINDIR%. Assert the real contract on
    # Windows; on Linux only assert the function does not throw.
    It "Should resolve concrete interpreter path avoiding WindowsApps alias" -Skip:(-not $isWin) {
        $exe = Get-MiosPowerShellExe
        $exe | Should -Not -BeNullOrEmpty
        ($exe -like '*\WindowsApps\*') | Should -Be $false
    }

    It "Should not throw when no Windows interpreter exists" {
        { Get-MiosPowerShellExe } | Should -Not -Throw
    }
}

Describe 'MiOS OS-control executor verdicts' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-oscontrol-server.ps1'
        $script:oscAst = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        $droppedAst = $script:oscAst.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Test-MiosSetValueDropped' }, $true)
        . ([scriptblock]::Create($droppedAst.Extent.Text))
    }
    It 'retries a dropped SetValue as keystrokes only when the text is unchanged' {
        Test-MiosSetValueDropped "`n" "`n" 'hello' | Should -Be $true
        Test-MiosSetValueDropped '' $null 'hello' | Should -Be $true
        Test-MiosSetValueDropped '' 'hello' 'hello' | Should -Be $false
        Test-MiosSetValueDropped '' 'hel' 'hello' | Should -Be $false
        Test-MiosSetValueDropped 'x' 'x' '' | Should -Be $false
    }
}

Describe 'MiOS mirrored-network route detection' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-native-client-setup.ps1'
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        $functionAst = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Test-MiosGuestDefaultRoute' }, $true)
        . ([scriptblock]::Create($functionAst.Extent.Text))
    }
    It 'detects an empty JSON array as no route' {
        Test-MiosGuestDefaultRoute '[]' | Should -Be $false
    }
    It 'detects a real route' {
        Test-MiosGuestDefaultRoute '[{"dst":"default","gateway":"192.0.2.1","dev":"eth0"}]' | Should -Be $true
    }
    It 'rejects malformed route output' {
        { Test-MiosGuestDefaultRoute 'DEVLOOP-PLANTED-INVALID-JSON' } | Should -Throw
    }
}

Describe 'MiOS global Terminal transparency projection' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-native-client-setup.ps1'
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        $functionAst = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Set-MiosTerminalTransparency' }, $true)
        . ([scriptblock]::Create($functionAst.Extent.Text))
    }
    It 'replaces opaque profile overrides and retains unrelated appearance fields' {
        $appearance = @{ opacity=100; useAcrylic=$false; commandline='cmd.exe'; unfocusedAppearance=@{opacity=100;cursorShape='bar'} }
        $theme = '{"opacity":43,"acrylic":true,"unfocused_opacity":37,"unfocused_acrylic":false}' | ConvertFrom-Json -AsHashtable
        Set-MiosTerminalTransparency $appearance $theme
        $appearance.opacity | Should -Be 43
        $appearance.useAcrylic | Should -BeTrue
        $appearance.unfocusedAppearance.opacity | Should -Be 37
        $appearance.unfocusedAppearance.useAcrylic | Should -BeFalse
        $appearance.unfocusedAppearance.cursorShape | Should -Be 'bar'
        $appearance.commandline | Should -Be 'cmd.exe'
    }
    It 'fails on an invalid SSOT opacity before changing the profile' {
        $appearance = @{opacity=43}
        $theme = @{opacity=101;acrylic=$true;unfocused_opacity=37;unfocused_acrylic=$false}
        { Set-MiosTerminalTransparency $appearance $theme } | Should -Throw
        $appearance.opacity | Should -Be 43
    }
}

Describe 'MiOS OS-control SSOT port projection' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-oscontrol-server.ps1'
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        $functionAst = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Read-MiosOscontrolPort' }, $true)
        . ([scriptblock]::Create($functionAst.Extent.Text))
    }
    It 'reads a changed port from the runtime projection' {
        $path = Join-Path $TestDrive 'ssot.json'
        '{"ports":{"oscontrol":23123}}' | Set-Content -LiteralPath $path
        Read-MiosOscontrolPort $path | Should -Be 23123
    }
    It 'rejects missing or invalid SSOT without a port literal fallback' {
        $path = Join-Path $TestDrive 'bad.json'
        foreach ($payload in @('{"ports":{}}','{"ports":{"oscontrol":"23123"}}','{"ports":{"oscontrol":0}}','{"ports":{"oscontrol":65536}}','{"ports":{"oscontrol":23123.5}}')) {
            $payload | Set-Content -LiteralPath $path
            { Read-MiosOscontrolPort $path } | Should -Throw
        }
    }
}

Describe 'MiOS OS-control window-op verdict' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-oscontrol-server.ps1'
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        $functionAst = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Invoke-WindowOp' }, $true)
        . ([scriptblock]::Create($functionAst.Extent.Text))
        # Private stand-ins: no window is touched. A close posts nothing real and every readback verifies.
        if (-not ('OSCW32' -as [type])) {
            Add-Type -TypeDefinition 'public static class OSCW32 { public static bool PostMessage(System.IntPtr h, int m, System.IntPtr w, System.IntPtr l) { return true; } }'
        }
        function Get-MiosWindowReadback($p) { @{ hwnd = [int64]$p } }
        function Test-MiosWindowReadback($op, $actual, $expected) { $true }
    }
    It 'confirms a verified operation on exactly one matching window' {
        # A function that returns one element unrolls it to a scalar hashtable at the call site.
        function Resolve-TargetWindows($hwnd, $title) { return @(@{ hwnd = 101; title = 'One'; proc = 'one' }) }
        $result = Invoke-WindowOp 'close' 101 '' 0 0 0 0 '' -1
        $result.count | Should -Be 1
        $result.ok | Should -BeTrue
        $result.reason | Should -Be 'readback confirmed'
    }
    It 'confirms every window when several match' {
        function Resolve-TargetWindows($hwnd, $title) {
            return @(@{ hwnd = 101; title = 'One'; proc = 'one' }, @{ hwnd = 102; title = 'Two'; proc = 'two' })
        }
        $result = Invoke-WindowOp 'close' 0 'o' 0 0 0 0 '' -1
        $result.count | Should -Be 2
        $result.ok | Should -BeTrue
    }
    It 'reports no match without a verdict' {
        function Resolve-TargetWindows($hwnd, $title) { return @() }
        $result = Invoke-WindowOp 'close' 0 'absent' 0 0 0 0 '' -1
        $result.ok | Should -BeFalse
        $result.error | Should -Be 'no visible window matches'
    }
}

Describe 'MiOS OS-control request body boundary' {
    BeforeAll {
        $source = Join-Path $PSScriptRoot '../../usr/share/mios/windows/mios-oscontrol-server.ps1'
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$null, [ref]$null)
        # Load only the policy, reader and dispatch loop. No listener, Win32 or installer code.
        $statements = $ast.EndBlock.Statements
        $ConfigPath = Join-Path $TestDrive 'oscontrol-policy.json'
        $Uninstall = $false
        foreach ($node in $statements) {
            # Exercise startup order and a runtime override, independent of the shipped limit.
            if ($node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left.Extent.Text -eq '$script:OscPolicy') {
                . ([scriptblock]::Create($node.Extent.Text))
                $policy = $script:OscPolicy.Clone()
                $policy.max_body_bytes = 24
                $policy.max_type_chars = 4
                @{windows=@{oscontrol=$policy}} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $ConfigPath
            }
            if ($node -is [System.Management.Automation.Language.IfStatementAst] -and
                $node.Extent.Text -match 'Import-MiosOscontrolPolicy') {
                . ([scriptblock]::Create($node.Extent.Text))
            }
            if ($node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
                $node.Name -in @('Import-MiosOscontrolPolicy','Read-JsonBody','Test-MiosAddressInCidr','Test-MiosSourceAllowed','Test-MiosTypeText')) {
                . ([scriptblock]::Create($node.Extent.Text))
            }
        }
        $loop = $statements | Where-Object { $_ -is [System.Management.Automation.Language.WhileStatementAst] -and
            $_.Condition.Extent.Text -eq '$listener.IsListening' }
        $dispatch = [scriptblock]::Create($loop.Extent.Text)

        function Invoke-TestRequest([string]$Path, [byte[]]$Bytes, [long]$Declared = -1,
                                    [string]$Address = '127.0.0.1', [hashtable]$Headers = @{}) {
            $stream = [pscustomobject]@{ Bytes=$Bytes; Offset=0; Closed=$false }
            $stream | Add-Member ScriptMethod Read {
                param($buffer, $start, $count)
                # Force short reads, including splits inside UTF-8 sequences.
                $n = [Math]::Min(2, [Math]::Min([int]$count, $this.Bytes.Length - $this.Offset))
                [Array]::Copy($this.Bytes, $this.Offset, $buffer, $start, $n)
                $this.Offset += $n
                return $n
            }
            $stream | Add-Member ScriptMethod Close { $this.Closed = $true }
            $request = @{ HttpMethod='POST'; Url=@{AbsolutePath=$Path}; Headers=$Headers
                          RemoteEndPoint=@{Address=$Address}; ContentLength64=$Declared; InputStream=$stream }
            $ctx = @{ Request=$request; Code=0; Actions=0; Value='' }
            $listener = [pscustomobject]@{ IsListening=$true; Context=$ctx }
            $listener | Add-Member ScriptMethod GetContext { $this.IsListening = $false; return $this.Context }
            function Write-JsonResponse($ctx, $code, $obj) { $ctx.Code = $code }
            function Invoke-LaunchAndVerify($app) { $ctx.Actions++; $ctx.Value = $app; @{fired=$true; launched=$true} }
            function Invoke-Click { $ctx.Actions++; @{} }
            function Invoke-TypeText($text) { $ctx.Actions++; $ctx.Value = $text; @{} }
            function Out-File { }
            $logFile = ''
            & $dispatch
            return $ctx
        }
    }
    It 'accepts an exact-limit object and forwards the parsed launch once' {
        $script:OscPolicy.max_body_bytes | Should -Be 24
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"app":"notepad"}'.PadRight(24))
        foreach ($length in @(-1, 24)) {
            $result = Invoke-TestRequest /launch $bytes $length
            $result.Code | Should -Be 200
            $result.Actions | Should -Be 1
            $result.Value | Should -Be 'notepad'
            $result.Request.InputStream.Closed | Should -BeTrue
        }
    }
    It 'rejects a declared oversize before reading or invoking an action' {
        $result = Invoke-TestRequest /launch ([byte[]]@(1)) 25
        $result.Code | Should -Be 413
        $result.Request.InputStream.Offset | Should -Be 0
        $result.Actions | Should -Be 0
    }
    It 'stops at the first extra byte before parsing or dispatching any route' {
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"app":"notepad"}'.PadRight(200))
        foreach ($path in @('/launch','/input/click','/window/close','/ui/click','/ui/set-value')) {
            $result = Invoke-TestRequest $path $bytes
            $result.Code | Should -Be 413
            $result.Request.InputStream.Offset | Should -Be 25
            $result.Request.InputStream.Closed | Should -BeTrue
            $result.Actions | Should -Be 0
        }
    }
    It 'counts bytes independently of characters and the declared length' {
        $text = [string][char]0x20ac
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"text":"' + $text + '"}')
        $result = Invoke-TestRequest /input/type $bytes
        $result.Code | Should -Be 200
        $result.Value | Should -Be $text
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"text":"' + ($text * 5) + '"}')
        foreach ($length in @(-1, 16)) {
            $result = Invoke-TestRequest /input/type $bytes $length
            $result.Code | Should -Be 413
            $result.Actions | Should -Be 0
        }
    }
    It 'rejects empty, malformed, non-object, truncated and invalid UTF-8 input before clicks' {
        foreach ($json in @('', '{"x":', 'null', '[{}]', '"text"')) {
            $result = Invoke-TestRequest /input/click ([Text.Encoding]::UTF8.GetBytes($json))
            $result.Code | Should -Be 400
            $result.Actions | Should -Be 0
        }
        $invalid = [byte[]]@(123,34,120,34,58,34,255,34,125)
        $result = Invoke-TestRequest /input/click $invalid
        $result.Code | Should -Be 400
        $result.Actions | Should -Be 0
        $result = Invoke-TestRequest /input/click ([byte[]]@(123,125)) 10
        $result.Code | Should -Be 400
        $result.Actions | Should -Be 0
    }
    It 'keeps the source and browser checks ahead of reads and the type cap ahead of input' {
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"text":"hello"}')
        $outside = Invoke-TestRequest /input/type $bytes -Address '192.0.2.5'
        $browser = Invoke-TestRequest /input/type $bytes -Headers @{ Origin='https://example.invalid' }
        foreach ($result in @($outside, $browser)) {
            $result.Code | Should -Be 403
            $result.Request.InputStream.Offset | Should -Be 0
            $result.Actions | Should -Be 0
        }
        $result = Invoke-TestRequest /input/type $bytes
        $result.Code | Should -Be 400
        $result.Actions | Should -Be 0
    }
}
