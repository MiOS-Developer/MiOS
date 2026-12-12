# AI-hint: Pester tests for build-mios.ps1 Install-MiosPrereqDirect -Cmd podman -- the Phase-0 fallback downloads and launches nothing and names the pinned [bootstrap.prereqs] Podman MSI; an AST gate requires a sha256 and Authenticode check before any Start-Process/msiexec of a downloaded file.
# AI-related: build-mios.ps1, Get-MiOS.ps1 Install-MiosPodmanClient, usr/share/mios/mios.toml [bootstrap.prereqs]
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeAll {
    $script:RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).ProviderPath
    $script:Build = Join-Path $script:RepoRoot 'build-mios.ps1'
    $tokens = $null; $errs = $null
    $script:Ast = [System.Management.Automation.Language.Parser]::ParseFile($script:Build, [ref]$tokens, [ref]$errs)
    @($errs).Count | Should -Be 0
    # Only the function under test is taken from build-mios.ps1; its top level never runs here.
    $name = 'Install-MiosPrereqDirect'
    $script:Fn = $script:Ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
    if (-not $script:Fn) { throw "build-mios.ps1 defines no $name" }
    . ([scriptblock]::Create(($script:Fn.Extent.Text -replace "^function $name", "function script:$name")))

    $script:Toml = @{
        'bootstrap.prereqs.podman_cli_msi_url'    = 'https://example.invalid/pinned/podman-installer-windows-amd64.msi'
        'bootstrap.prereqs.podman_cli_msi_sha256' = ('ab' * 32)
    }
    $script:Logs = New-Object System.Collections.Generic.List[string]
    $script:Calls = New-Object System.Collections.Generic.List[string]
    function script:Get-MiosTomlValue {
        param([string]$Section, [string]$Key, [AllowEmptyString()]$Default)
        $k = "$Section.$Key"
        if ($script:Toml.ContainsKey($k)) { return $script:Toml[$k] }
        return $Default
    }
    function script:Log-Ok([string]$T)   { $script:Logs.Add("OK: $T") }
    function script:Log-Warn([string]$T) { $script:Logs.Add("WARN: $T") }
    function script:Log-Fail([string]$T) { $script:Logs.Add("FAIL: $T") }
    # Stand-ins for every way an installer could be fetched or run. They behave like a reachable "latest" release whose
    # setup.exe does NOT match the pinned sha256, so an unverified fallback would get as far as launching it.
    function script:Invoke-RestMethod { $script:Calls.Add("Invoke-RestMethod $args"); [pscustomobject]@{ assets = @([pscustomobject]@{ name = 'podman-9.9.9-setup.exe'; browser_download_url = 'https://example.invalid/latest/podman-9.9.9-setup.exe' }) } }
    function script:Invoke-WebRequest {
        param([Parameter(Position = 0)][string]$Uri, [string]$OutFile, [switch]$UseBasicParsing)
        $script:Calls.Add("Invoke-WebRequest $Uri")
        if ($OutFile) { [IO.File]::WriteAllBytes($OutFile, [byte[]](1, 2, 3)) }
    }
    function script:Start-Process { $script:Calls.Add("Start-Process $args") }
    function script:Get-Random { 4242 }
}

Describe 'Phase-0 Podman fallback obeys the pinned-MSI policy' {
    BeforeAll { $script:SavedEnv = @{ LOCALAPPDATA = $env:LOCALAPPDATA; TEMP = $env:TEMP } }
    AfterAll { $env:LOCALAPPDATA = $script:SavedEnv.LOCALAPPDATA; $env:TEMP = $script:SavedEnv.TEMP }
    BeforeEach {
        $script:Logs.Clear(); $script:Calls.Clear()
        $env:LOCALAPPDATA = Join-Path $TestDrive 'LocalAppData'
        $env:TEMP = $TestDrive
    }

    It 'never downloads or launches a mismatched-hash installer, and names the pinned MSI' {
        $result = Install-MiosPrereqDirect -Cmd 'podman' -Label 'Podman'
        $result | Should -BeFalse
        $script:Calls | Should -BeNullOrEmpty -Because "the fallback fetched or ran an unverified installer: $($script:Calls -join '; ')"
        @(Get-ChildItem -LiteralPath $TestDrive -Filter '*.exe' -File).Count | Should -Be 0
        $fail = @($script:Logs | Where-Object { $_ -like 'FAIL: *' }) -join "`n"
        $fail | Should -Match ([regex]::Escape($script:Toml['bootstrap.prereqs.podman_cli_msi_url']))
        $fail | Should -Match ([regex]::Escape($script:Toml['bootstrap.prereqs.podman_cli_msi_sha256']))
        $fail | Should -Match 'Get-MiOS\.ps1'
    }

    It 'the podman clause of Install-MiosPrereqDirect contains no download or launch command' {
        $switch = $script:Fn.Find({ param($n) $n -is [System.Management.Automation.Language.SwitchStatementAst] }, $true)
        $clause = @($switch.Clauses | Where-Object { $_.Item1.Extent.Text -match "^'podman'$" })
        $clause.Count | Should -Be 1
        $bad = @($clause[0].Item2.FindAll({ param($n)
            $n -is [System.Management.Automation.Language.CommandAst] -and (
                $n.GetCommandName() -in @('Invoke-WebRequest', 'Invoke-RestMethod', 'Start-Process', 'Start-BitsTransfer', 'iwr', 'irm', 'curl', 'wget') -or
                $n.InvocationOperator -eq [System.Management.Automation.Language.TokenKind]::Ampersand -or
                $n.Extent.Text -match 'msiexec')
        }, $true) | ForEach-Object { "line $($_.Extent.StartLineNumber): $($_.Extent.Text)" })
        $bad | Should -BeNullOrEmpty -Because "unverified installer path(s) in the podman fallback: $($bad -join '; ')"
    }

    It 'every Start-Process/msiexec of a downloaded file in build-mios.ps1 is preceded by its sha256 and Authenticode check' {
        $violations = New-Object System.Collections.Generic.List[string]
        $scopes = @($script:Ast) + @($script:Ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true))
        foreach ($scope in $scopes) {
            $owned = { param($n) $p = $n.Parent; while ($p -and $p -isnot [System.Management.Automation.Language.FunctionDefinitionAst]) { $p = $p.Parent }; if ($scope -is [System.Management.Automation.Language.FunctionDefinitionAst]) { $p -eq $scope } else { $null -eq $p } }.GetNewClosure()
            $commands = @($scope.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true) | Where-Object { & $owned $_ })
            $downloads = foreach ($c in $commands) {
                if ($c.GetCommandName() -notin @('Invoke-WebRequest', 'iwr')) { continue }
                for ($i = 0; $i -lt $c.CommandElements.Count - 1; $i++) {
                    $e = $c.CommandElements[$i]
                    if ($e -is [System.Management.Automation.Language.CommandParameterAst] -and $e.ParameterName -eq 'OutFile') { $c.CommandElements[$i + 1].Extent.Text }
                }
            }
            foreach ($file in @($downloads | Where-Object { $_ -match '^\$\w+$' } | Select-Object -Unique)) {
                $rx = [regex]::Escape($file) + '\b'
                foreach ($launch in @($commands | Where-Object { ($_.GetCommandName() -eq 'Start-Process' -or $_.Extent.Text -match 'msiexec') -and $_.Extent.Text -match $rx })) {
                    $before = @($commands | Where-Object { $_.Extent.EndOffset -le $launch.Extent.StartOffset -and $_.Extent.Text -match $rx })
                    $hashed = @($before | Where-Object { $_.GetCommandName() -eq 'Get-FileHash' }).Count
                    $signed = @($before | Where-Object { $_.GetCommandName() -eq 'Get-AuthenticodeSignature' }).Count
                    if (-not ($hashed -and $signed)) { $violations.Add("line $($launch.Extent.StartLineNumber): $($launch.Extent.Text) launches downloaded $file without a prior Get-FileHash and Get-AuthenticodeSignature") }
                }
            }
        }
        $violations | Should -BeNullOrEmpty -Because ($violations -join '; ')
    }
}
