# AI-hint: Pester tests that run the Windows functions which export, import and configure the MiOS WSL2 system and relaunch the installer elevated. podman and wsl.exe are stand-ins; no WSL, container or profile of the host is touched.
# AI-related: build-mios.ps1, installation/mios-install.ps1, usr/libexec/mios/MiOS.Export.psm1, automation/lib/MiOS.Toml.psm1, src/mios-rs/mios-tests/src/windows_and_installer/pester.rs
# AI-doc: usr/share/doc/mios/manual/tests.md

BeforeDiscovery {
    if (-not $env:MIOS_BOOTSTRAP_ROOT) { throw 'Set MIOS_BOOTSTRAP_ROOT to the mios-bootstrap checkout.' }
    $repo = Join-Path $PSScriptRoot '../..'
    $sources = @(
        foreach ($name in 'build-mios.ps1', 'Get-MiOS.ps1', 'installation/mios-install.ps1', 'installation/mios-common.ps1', 'usr/libexec/mios/MiOS.Export.psm1') {
            @{ Name = "MiOS $name"; File = (Join-Path $repo $name) }
        }
        foreach ($name in 'build-mios.ps1', 'Get-MiOS.ps1', 'installation/mios-install.ps1', 'installation/mios-common.ps1', 'field/MiOS-Field.ps1', 'field/lib/MiOS-Field.psm1') {
            @{ Name = "mios-bootstrap $name"; File = (Join-Path $env:MIOS_BOOTSTRAP_ROOT $name) }
        }
    )
    # The mirrored files are the same bytes in mios-bootstrap (mios-gate); its own copies only have to parse.
    # The flooding podman is a sh script.
    $noSh = [Environment]::OSVersion.Platform -eq 'Win32NT'
}

BeforeAll {
    $script:Repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).ProviderPath
    $script:Builder = Join-Path $script:Repo 'build-mios.ps1'
    $script:Shell = (Get-Process -Id $PID).Path
    $script:ContainerId = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855'

    function Read-Source([string]$File) {
        $errors = $null
        $ast = [Management.Automation.Language.Parser]::ParseFile($File, [ref]$null, [ref]$errors)
        if (@($errors).Count) { throw "$File does not parse: $($errors[0].Message)" }
        return $ast
    }
    # The text of these functions, without running the script that holds them.
    function Read-Function($Ast, [string[]]$Name) {
        $text = foreach ($one in $Name) {
            $found = @($Ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $one }, $true))
            if ($found.Count -ne 1) { throw "$one is defined $($found.Count) times" }
            $found[0].Extent.Text
        }
        return $text -join "`n"
    }
    function Set-Step($Text) {}
    function Write-Log($Text, $Level) {}
    function Log-Ok($Text) {}
    function Log-Warn($Text) {}
}

Describe 'PowerShell sources parse' {
    It '<Name>' -ForEach $sources {
        (Read-Source $File).EndBlock.Statements.Count | Should -BeGreaterThan 0
    }
    It 'refuses <Broken>' -ForEach @(
        @{ Broken = 'an unclosed brace'; Text = "function A { if (`$true) { 'x'" }
        @{ Broken = 'an unclosed param list'; Text = "function A { param([string]`$x, [int]`$y Write-Host `$x }" }
        @{ Broken = 'an unclosed type'; Text = '[System.Collections.Generic.List[string] $list = @()' }
        @{ Broken = 'an open single quote'; Text = "`$a = 'open" }
        @{ Broken = 'an open double quote'; Text = '$a = "open' }
        @{ Broken = 'an open here-string'; Text = "`$a = @`"`nopen`n" }
        @{ Broken = 'a pipe to nothing'; Text = 'Get-Process | ' }
        @{ Broken = 'three pipes'; Text = 'Get-Process ||| Out-Null' }
        @{ Broken = 'a parameter without a name'; Text = "function A { param([string]) 'x' }" }
    ) {
        $file = Join-Path $TestDrive 'broken.ps1'
        [IO.File]::WriteAllText($file, $Text)
        { Read-Source $file } | Should -Throw '*does not parse*'
    }
}

Describe 'Export-WslTar' {
    BeforeAll {
        if (-not $env:MIOS_TEST_PODMAN_BIN -or -not (Test-Path -LiteralPath $env:MIOS_TEST_PODMAN_BIN)) { throw 'Set MIOS_TEST_PODMAN_BIN; run it as: cargo test -p mios-tests pester' }
        $script:ExportText = Read-Function (Read-Source $script:Builder) 'Export-WslTar'
        . ([scriptblock]::Create($script:ExportText))
        $script:OldPath = $env:PATH
        $script:MockPath = (Split-Path -Parent $env:MIOS_TEST_PODMAN_BIN) + [IO.Path]::PathSeparator + $env:PATH
        $script:Calls = Join-Path $TestDrive 'podman.log'
        $env:MOCK_PODMAN_LOG = $script:Calls
        function Get-Calls { @(if (Test-Path -LiteralPath $script:Calls) { Get-Content -LiteralPath $script:Calls }) }
    }
    BeforeEach {
        $env:PATH = $script:MockPath
        $env:MOCK_PODMAN_MODE = 'success'
        Remove-Item -LiteralPath $script:Calls -Force -ErrorAction SilentlyContinue
        $tar = Join-Path $TestDrive 'mios.tar'
    }
    AfterAll {
        $env:PATH = $script:OldPath
        Remove-Item Env:MOCK_PODMAN_LOG, Env:MOCK_PODMAN_MODE -ErrorAction SilentlyContinue
    }

    It 'writes the exported bytes unchanged into a new folder and removes the container' {
        $tar = Join-Path $TestDrive 'new/folder/mios.tar'
        Export-WslTar -OutFile $tar -Image 'localhost/mios:latest' | Should -BeTrue
        $want = [byte[]](0..32767 | ForEach-Object { $_ % 256 })
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($tar)) | Should -BeExactly ([Convert]::ToBase64String($want))
        # Nothing but podman handles the archive: no unpacking and no compression.
        Get-Calls | Should -Be @('create localhost/mios:latest', "export $ContainerId", "rm -f $ContainerId")
        Remove-Item -LiteralPath (Join-Path $TestDrive 'new') -Recurse -Force
    }

    It 'throws on <Mode>, leaves no archive and removes the container' -ForEach @(
        @{ Mode = 'export_fail'; Message = '*podman export exited 125*simulated storage corruption*' }
        @{ Mode = 'empty'; Message = '*empty or missing output file*' }
    ) {
        $env:MOCK_PODMAN_MODE = $Mode
        { Export-WslTar -OutFile $tar -Image 'localhost/mios:latest' } | Should -Throw $Message
        Test-Path -LiteralPath $tar | Should -BeFalse
        Get-Calls | Should -Contain "rm -f $ContainerId"
    }

    # The second row takes the stderr reader away: without it the same podman hangs.
    It 'an export with 128 KB on stderr <Case>' -ForEach @(
        @{ Case = 'ends'; Drained = $true; Seconds = 60 }
        @{ Case = 'hangs when nothing reads stderr'; Drained = $false; Seconds = 6 }
    ) {
        $env:MOCK_PODMAN_MODE = 'deadlock'
        $text = $script:ExportText
        if (-not $Drained) {
            $text = $text.Replace('$stderrTask = $proc.StandardError.ReadToEndAsync()', '$stderrTask = $null')
            $text | Should -Not -BeExactly $script:ExportText
        }
        $run = Join-Path $TestDrive 'export.ps1'
        $answer = Join-Path $TestDrive 'answer.txt'
        Remove-Item -LiteralPath $answer -Force -ErrorAction SilentlyContinue
        Set-Content -LiteralPath $run -Encoding UTF8 -Value @"
function Set-Step(`$Text) {}
function Write-Log(`$Text, `$Level) {}
$text
try { Export-WslTar -OutFile '$tar' -Image x } catch { [IO.File]::WriteAllText('$answer', `$_.Exception.Message) }
"@
        $start = New-Object Diagnostics.ProcessStartInfo -Property @{ FileName = $Shell; Arguments = "-NoProfile -File `"$run`""; UseShellExecute = $false }
        $child = [Diagnostics.Process]::Start($start)
        try {
            $child.WaitForExit($Seconds * 1000) | Should -Be $Drained
        } finally {
            if (-not $child.HasExited) { $child.Kill() }
            $child.WaitForExit()
            $child.Dispose()
        }
        Get-Calls | Should -Contain "export $ContainerId"
        if ($Drained) { [IO.File]::ReadAllText($answer).Length | Should -BeGreaterThan 131072 }
    }

    Context 'podman floods both pipes' -Skip:$noSh {
        BeforeAll {
            $bin = Join-Path $TestDrive 'flood'
            New-Item -ItemType Directory -Force -Path $bin | Out-Null
            # create floods stderr as well. A flood nobody reads is given up, so it fails the case and does not hang the run.
            [IO.File]::WriteAllText((Join-Path $bin 'podman'), (@'
#!/bin/sh
echo "$*" >> "$MOCK_PODMAN_LOG"
flood() { head -c "$1" /dev/zero | timeout 9 tr '\0' "$2"; }
both() { i=0; while [ $i -lt 32 ]; do flood "$1" E >&2; flood "$2" O; i=$((i+1)); done; }
case "$1 $MOCK_PODMAN_MODE" in
    'create refused') flood 131072 E >&2; exit 125 ;;
    create*) flood 131072 E >&2 || exit 9; echo CONTAINER ;;
    'export first') flood 1048576 E >&2; flood 2097152 O ;;
    'export mixed') both 65536 65536 ;;
    'export fail') both 4096 32; exit 127 ;;
    'export stall') echo $$ > "$MOCK_PODMAN_LOG.pid"; flood 65536 O; sleep 2.2; flood 65536 O; exec sleep 60 ;;
esac
'@ -replace "`r", '' -replace 'CONTAINER', $ContainerId))
            & chmod 755 (Join-Path $bin 'podman')
            $script:FloodPath = $bin + ':' + $script:OldPath
        }
        BeforeEach { $env:PATH = $script:FloodPath }

        It 'reads 2 MB of output beside a stderr that comes <Mode>' -ForEach @(@{ Mode = 'first' }, @{ Mode = 'mixed' }) {
            $env:MOCK_PODMAN_MODE = $Mode
            Export-WslTar -OutFile $tar -Image x | Should -BeTrue
            (Get-Item -LiteralPath $tar).Length | Should -Be 2097152
        }

        It 'reports the exit code with the whole stderr and removes the partial archive' {
            $env:MOCK_PODMAN_MODE = 'fail'
            $thrown = { Export-WslTar -OutFile $tar -Image x } | Should -Throw -PassThru
            $thrown.Exception.Message | Should -BeExactly ('podman export exited 127: ' + ('E' * 131072))
            Test-Path -LiteralPath $tar | Should -BeFalse
        }

        It 'names the image when podman create refuses it, and starts no export' {
            $env:MOCK_PODMAN_MODE = 'refused'
            $thrown = { Export-WslTar -OutFile $tar -Image 'localhost/none:9' } | Should -Throw -PassThru
            $thrown.Exception.Message | Should -BeExactly ('podman create failed for localhost/none:9: ' + ('E' * 131072))
            Get-Calls | Should -Be @('create localhost/none:9')
        }

        It 'kills podman and removes the partial archive when the copy itself fails' {
            $env:MOCK_PODMAN_MODE = 'stall'
            function Set-Step($Text) { if ($Text -like 'Exporting*') { throw 'copy failed' } }
            { Export-WslTar -OutFile $tar -Image x } | Should -Throw 'copy failed'
            Test-Path -LiteralPath $tar | Should -BeFalse
            Get-Calls | Should -Contain "rm -f $ContainerId"
            $podman = [int](Get-Content -LiteralPath "$script:Calls.pid")
            for ($i = 0; $i -lt 50 -and (Get-Process -Id $podman -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 100 }
            Get-Process -Id $podman -ErrorAction SilentlyContinue | Should -BeNullOrEmpty
        }
    }

    Context 'image from mios.toml [image].local_tag' {
        BeforeAll {
            Import-Module (Join-Path $Repo 'automation/lib/MiOS.Toml.psm1') -Force -Global -DisableNameChecking
            Set-MiosTomlLayerProvider { [pscustomobject]@{ Path = 'case'; Tier = 'vendor'; Text = $env:MIOS_TEST_TOML } }
        }
        AfterAll {
            Remove-Item Env:MIOS_TEST_TOML -ErrorAction SilentlyContinue
            Remove-Module MiOS.Toml -Force -ErrorAction SilentlyContinue
        }

        It 'exports <Want> for <Case>' -ForEach @(
            @{ Case = 'a private registry'; Toml = "[image]`nref = `"r`"`nlocal_tag = `"registry.internal/mios:2.0.0-rc1`"`n"; Want = 'registry.internal/mios:2.0.0-rc1' }
            @{ Case = 'the default tag'; Toml = "[image]`nlocal_tag = `"localhost/mios:latest`"`n"; Want = 'localhost/mios:latest' }
            @{ Case = 'no local_tag'; Toml = "[image]`nref = `"ghcr.io/custom:v1`"`n"; Want = 'localhost/mios:latest' }
            @{ Case = 'no [image]'; Toml = "[system]`nhostname = `"mios`"`n"; Want = 'localhost/mios:latest' }
            @{ Case = 'an empty file'; Toml = ''; Want = 'localhost/mios:latest' }
            @{ Case = 'a broken file'; Toml = '<<<NOT TOML>>> [[section] = ???'; Want = 'localhost/mios:latest' }
            @{ Case = 'an explicit -Image'; Toml = "[image]`nlocal_tag = `"internal/app:3.0`"`n"; Image = 'explicit:pinned'; Want = 'explicit:pinned' }
        ) {
            $env:MIOS_TEST_TOML = $Toml
            Export-WslTar -OutFile $tar -Image ([string]$_.Image) | Should -BeTrue
            (Get-Calls)[0] | Should -BeExactly "create $Want"
        }

        It 'exports the tag of the shipped mios.toml' {
            $env:MIOS_TEST_TOML = ''
            Set-MiosTomlLayerProvider { [pscustomobject]@{ Path = 'shipped'; Tier = 'vendor'; Text = [IO.File]::ReadAllText($env:MIOS_TEST_TOML_FILE) } }
            $env:MIOS_TEST_TOML_FILE = Join-Path $Repo 'usr/share/mios/mios.toml'
            try { Export-WslTar -OutFile $tar | Should -BeTrue } finally { Remove-Item Env:MIOS_TEST_TOML_FILE }
            (Get-Calls)[0] | Should -Match '^create [a-z0-9][a-z0-9./_-]*:[A-Za-z0-9._-]+$'
        }

        It 'exports the default tag when the settings cannot be read' {
            function Get-MiosTomlValue { throw 'unreadable' }
            Export-WslTar -OutFile $tar | Should -BeTrue
            (Get-Calls)[0] | Should -BeExactly 'create localhost/mios:latest'
        }
    }
}

Describe 'Import-MiosWsl' {
    BeforeAll {
        . ([scriptblock]::Create((Read-Function (Read-Source $script:Builder) 'Import-MiosWsl')))
        function Start-Sleep {}
        function wsl.exe {
            $script:WslCalls.Add(($args -join '|'))
            $global:LASTEXITCODE = 0
            if ($args[0] -eq '-l') { "  NAME      STATE           VERSION`0"; "* Taken     Stopped         2`0" }
            if ($args[0] -eq '--import') { $global:LASTEXITCODE = $script:ImportExit }
        }
    }
    BeforeEach {
        $script:WslCalls = New-Object System.Collections.Generic.List[string]
        $script:ImportExit = 0
        $place = Join-Path $TestDrive ([Guid]::NewGuid().ToString('N'))
        $distro = Join-Path $place 'distro'
        New-Item -ItemType Directory -Force -Path $place | Out-Null
        $archive = Join-Path $place 'mios.tar'
        Set-Content -LiteralPath $archive -Value 'archive'
    }

    It 'stops before WSL is called when <Case>' -ForEach @(
        @{ Case = 'wsl.exe is missing'; NoWsl = $true; Name = 'mios.tar'; Message = 'WSL is not installed or wsl.exe was not found in PATH.' }
        @{ Case = 'the archive is missing'; NoWsl = $false; Name = 'missing.tar'; Message = 'WSL2 archive not found: *missing.tar' }
    ) {
        if ($NoWsl) { function Get-Command {} }
        { Import-MiosWsl -Archive (Join-Path $place $Name) -InstallDir $distro } | Should -Throw $Message
        $script:WslCalls.Count | Should -Be 0
    }

    It 'refuses a name that is already registered' {
        { Import-MiosWsl -Archive $archive -InstallDir $distro -DistroName Taken } | Should -Throw "*'Taken' already exists*"
        $script:WslCalls | Should -Be @('-l|-v')
    }

    It 'throws when wsl --import fails' {
        $script:ImportExit = 7
        { Import-MiosWsl -Archive $archive -InstallDir $distro } | Should -Throw 'wsl --import exited 7'
    }

    It 'keeps two copies of an ext4.vhdx in the way and frees its place' {
        New-Item -ItemType Directory -Force -Path $distro | Out-Null
        Set-Content -LiteralPath (Join-Path $distro 'ext4.vhdx') -Value 'old disk'
        Import-MiosWsl -Archive $archive -InstallDir $distro | Should -BeTrue
        $script:WslCalls | Should -Contain "--import|MiOS|$distro|$archive|--version|2"
        Test-Path -LiteralPath (Join-Path $distro 'ext4.vhdx') | Should -BeFalse
        $copies = @(Get-ChildItem -LiteralPath $distro)
        $copies.Count | Should -Be 2
        $copies[0].Name | Should -Be 'ext4.vhdx.bak'
        $copies[1].Name | Should -Match '^ext4\.vhdx\.bak_\d{8}_\d{6}$'
        $copies | ForEach-Object { Get-Content -LiteralPath $_.FullName | Should -Be 'old disk' }
    }

    It 'moves an archive that is itself the ext4.vhdx of the target' {
        New-Item -ItemType Directory -Force -Path $distro | Out-Null
        $archive = Join-Path $distro 'ext4.vhdx'
        Set-Content -LiteralPath $archive -Value 'source disk'
        Import-MiosWsl -Archive $archive -InstallDir $distro | Should -BeTrue
        Test-Path -LiteralPath $archive | Should -BeFalse
        $moved = @(Get-ChildItem -LiteralPath $distro)
        $moved.Count | Should -Be 1
        $moved[0].Name | Should -Match '^source_\d{8}_\d{6}\.vhdx$'
        Get-Content -LiteralPath $moved[0].FullName | Should -Be 'source disk'
        $script:WslCalls | Should -Contain "--import|MiOS|$distro|$($moved[0].FullName)|--vhd"
    }

    Context 'wsl.conf cleanup' {
        BeforeAll {
            $python = Get-Command python3, python -CommandType Application -ErrorAction SilentlyContinue |
                Where-Object { $_.Source -notlike '*\WindowsApps\*' } | Select-Object -First 1
            if (-not $python) { throw 'Python 3 is required for the wsl.conf cleanup.' }
            $script:Python = $python.Source
        }
        BeforeEach {
            # The program Import-MiosWsl sends into the new system, on files of this test and with a fixed login.
            $null = Import-MiosWsl -Archive $archive -InstallDir $distro
            $sent = @($script:WslCalls | Where-Object { $_ -match "echo '([A-Za-z0-9+/=]+)' \| base64 -d \| python3" })
            $sent.Count | Should -Be 1
            $null = $sent[0] -match "echo '([A-Za-z0-9+/=]+)'"
            $program = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Matches[1]))
            $vendor = Join-Path $place 'vendor.conf'
            $live = Join-Path $place 'live.conf'
            $cleaner = Join-Path $place 'clean.py'
            function Invoke-Cleaner([string]$Login) {
                $guard = if ($Login) { "print('$Login')" } else { "import sys; sys.exit('no login')" }
                $text = $program -replace '(?m)^GUARD = .*$', ('GUARD = "' + $guard + '"')
                $text = $text.Replace('/usr/lib/wsl.conf', $vendor.Replace('\', '/')).Replace('/etc/wsl.conf', $live.Replace('\', '/'))
                $text | Should -Not -Match '(/etc|/usr/lib)/wsl\.conf|mios_toml'
                [IO.File]::WriteAllText($cleaner, $text)
                & $script:Python $cleaner | Out-Null
                $LASTEXITCODE | Should -Be 0
            }
        }

        It '<Case>' -ForEach @(
            @{ Case = 'merges repeated sections and keeps the first default login'; Login = 'mios'
                Text = "[boot]`nsystemd=false`n[user]`ndefault=first`n[interop]`nenabled=true`n[user]`ndefault=second`n[user]`ndefault=mios`n[boot]`nsystemd=true`n"
                Want = "[boot]`nsystemd=true`n[user]`ndefault=first`n[interop]`nenabled=true`n" }
            @{ Case = 'fills in systemd and the login'; Login = 'mios'; Text = "[user]`n[boot]`n"; Want = "[user]`ndefault=mios`n[boot]`nsystemd=true`n" }
            @{ Case = 'adds the missing sections'; Login = 'mios'; Text = "[interop]`nenabled=true`n"; Want = "[interop]`nenabled=true`n[boot]`nsystemd=true`n[user]`ndefault=mios`n" }
            @{ Case = 'sets no default login when none is usable'; Login = ''; Text = "[interop]`nenabled=true`n"; Want = "[interop]`nenabled=true`n[boot]`nsystemd=true`n" }
            @{ Case = 'turns systemd on although a byte order mark hides the first section'; Login = ''
                Text = "$([char]0xFEFF)[boot]`nsystemd=false`n"; Want = "$([char]0xFEFF)[boot]`nsystemd=false`n[boot]`nsystemd=true`n" }
        ) {
            [IO.File]::WriteAllText($vendor, $Text)
            [IO.File]::WriteAllText($live, 'replaced by the cleaned copy')
            Invoke-Cleaner $Login
            foreach ($file in $vendor, $live) {
                [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($file)).Replace("`r", '') | Should -BeExactly $Want
            }
        }

        It 'writes a new file when there is none' {
            Invoke-Cleaner 'mios'
            Test-Path -LiteralPath $vendor | Should -BeFalse
            [IO.File]::ReadAllText($live).Replace("`r", '') | Should -BeExactly "[boot]`nsystemd=true`n`n[user]`ndefault=mios`n"
        }
    }
}

Describe 'Set-MiosWslConfig' {
    BeforeAll {
        # The Windows build is a number of the case, not of this host.
        $text = Read-Function (Read-Source $script:Builder) 'Set-MiosWslConfig', 'Resolve-MiosWslNetworkingMode', 'Get-MiosWslExperimentalLines'
        $fixed = $text.Replace('[Environment]::OSVersion.Version.Build', '$script:Build')
        $fixed | Should -Not -BeExactly $text
        . ([scriptblock]::Create($fixed))
        function Get-MiosTomlValue($Section, $Key, $Default) { if ("$Section.$Key" -eq 'wsl2.networking_mode') { $script:Mode } else { $Default } }
        function Get-MiosCpuMinimum { 4 }
        function Resolve-MiosCpuAllocation($AvailableCpus, $RequestedCpus) { $RequestedCpus }
        function Write-Host {}
        $script:OldProfile = $env:USERPROFILE
        $env:USERPROFILE = $TestDrive
        $script:Config = Join-Path $TestDrive '.wslconfig'
        # Writes $Text, runs the function and returns the lines of the [wsl2] file; every result must be plain UTF-8.
        function Get-Config([string]$Text, [int]$RamGB = 8, [int]$Cpus = 4, [switch]$Force, [int]$Times = 1) {
            Remove-Item -LiteralPath $script:Config -Force -ErrorAction SilentlyContinue
            if ($Text) { [IO.File]::WriteAllText($script:Config, $Text) }
            for ($i = 0; $i -lt $Times; $i++) { Set-MiosWslConfig -RamGB $RamGB -Cpus $Cpus -Force:$Force -NoShutdown }
            [IO.File]::ReadAllBytes($script:Config)[0] | Should -BeIn ([byte[]][char[]]'[#')
            return [IO.File]::ReadAllLines($script:Config)
        }
    }
    BeforeEach { $script:Build = 22631; $script:Mode = 'NAT' }
    AfterAll { $env:USERPROFILE = $script:OldProfile }

    It 'creates the file with the requested limits' {
        $lines = Get-Config '' -RamGB 16 -Cpus 8
        foreach ($want in '[wsl2]', 'memory=16GB', 'processors=8', 'networkingMode=NAT', 'localhostForwarding=true') { $lines | Should -Contain $want }
    }

    It 'keeps the limits of the user: <Memory>, <Processors>' -ForEach @(
        @{ Memory = 'memory=32GB'; Processors = 'processors=16' }
        @{ Memory = 'memory = 48GB'; Processors = 'processors = 24' }
        @{ Memory = 'MEMORY=64gb'; Processors = 'Processors=12' }
    ) {
        $lines = Get-Config "[wsl2]`n$Memory`n$Processors`nswap=8GB`n"
        $lines | Should -Contain ($Memory -replace ' ', '')
        $lines | Should -Contain ($Processors -replace ' ', '')
        @($lines -match '^(memory|processors)=').Count | Should -Be 2
    }

    It 'replaces the limits of the user with -Force' {
        $lines = Get-Config "[wsl2]`nmemory=32GB`nprocessors=16`n" -Force
        @($lines -match '^(memory|processors)=') | Sort-Object | Should -Be @('memory=8GB', 'processors=4')
    }

    It 'writes networkingMode=<Want> for setting <Setting> on Windows build <WindowsBuild>' -ForEach @(
        @{ WindowsBuild = 22621; Setting = 'NAT'; Want = 'NAT' }
        @{ WindowsBuild = 26100; Setting = 'NAT'; Want = 'NAT' }
        @{ WindowsBuild = 26100; Setting = 'mirrored'; Want = 'mirrored' }
        @{ WindowsBuild = 22621; Setting = 'mirrored'; Want = 'mirrored' }
        @{ WindowsBuild = 22000; Setting = 'mirrored'; Want = 'NAT' }
        @{ WindowsBuild = 19045; Setting = 'mirrored'; Want = 'NAT' }
        @{ WindowsBuild = 19045; Setting = 'NAT'; Want = 'NAT' }
        @{ WindowsBuild = 22000; Setting = 'NAT'; Want = 'NAT' }
    ) {
        $script:Build = $WindowsBuild
        $script:Mode = $Setting
        foreach ($text in '', "[wsl2]`nnetworkingMode=mirrored`n", "[wsl2]`nnetworkingMode=NAT`n") {
            @((Get-Config $text) -match '^networkingMode=') | Should -Be @("networkingMode=$Want")
        }
    }

    It 'removes the wsl.conf keys from [wsl2] and turns the firewall back on' {
        $wrong = 'systemd=true', 'appendWindowsPath=false', 'command=init', 'default=mios', 'options=none', 'mountFsTab=true',
            'generateHosts=true', 'generateResolvConf=true', 'hostname=mios'
        $lines = Get-Config ("[wsl2]`n" + ($wrong -join "`n") + "`nfirewall=false`nmemory=16GB`nprocessors=8`n")
        foreach ($line in $wrong) { $lines | Should -Not -Contain $line }
        foreach ($want in 'memory=16GB', 'processors=8', 'firewall=true') { $lines | Should -Contain $want }
        $lines | Should -Not -Contain 'firewall=false'
    }

    It 'changes nothing more when it runs five times' {
        $once = Get-Config '' -RamGB 12 -Cpus 6
        $lines = Get-Config '' -RamGB 12 -Cpus 6 -Times 5
        $lines | Should -Be $once
        foreach ($one in '\[wsl2\]', 'memory=', 'processors=', 'networkingMode=') { @($lines -match "^$one").Count | Should -Be 1 }
    }

    It 'keeps the other sections' {
        $lines = Get-Config "[experimental]`nautoMemoryReclaim=gradual`nsparseVhd=true`n`n[wsl2]`nmemory=20GB`nprocessors=10`n"
        $lines[0..4] | Should -Be @('[experimental]', 'autoMemoryReclaim=gradual', 'sparseVhd=true', '', '[wsl2]')
    }
}

Describe 'Invoke-DeployPipeline' {
    BeforeAll {
        . ([scriptblock]::Create((Read-Function (Read-Source $script:Builder) 'Invoke-DeployPipeline')))
        function Start-Phase([int]$i) {}
        function End-Phase([int]$i, [switch]$Fail, [switch]$Warn) { $script:Phases[$i] = if ($Fail) { 'fail' } elseif ($Warn) { 'warn' } else { 'ok' } }
        function Export-WslTar($OutFile) {
            $script:Exported = $OutFile
            if ($script:ExportFails) { throw 'disk full' }
            Set-Content -LiteralPath $OutFile -Value 'tar'
            return $true
        }
        function Import-MiosWsl($TarFile, $InstallDir) { $script:Imported = $TarFile; if ($script:ImportFails) { throw 'refused' } }
        function Invoke-BibBuild { $false }
    }

    It 'export fails: <ExportFails>, import fails: <ImportFails> gives export <Export>, import <Import>, exit <Exit>' -ForEach @(
        @{ ExportFails = $false; ImportFails = $false; Export = 'ok'; Import = 'ok'; Exit = 0 }
        @{ ExportFails = $true; ImportFails = $false; Export = 'fail'; Import = 'fail'; Exit = 1 }
        @{ ExportFails = $false; ImportFails = $true; Export = 'ok'; Import = 'fail'; Exit = 1 }
    ) {
        $script:Phases = @{}
        $script:ExitCode = 0
        $script:Exported = $script:Imported = $null
        $script:ExportFails = $ExportFails
        $script:ImportFails = $ImportFails
        $MiosDistroDir = Join-Path $TestDrive 'pipeline'
        Invoke-DeployPipeline -HW @{ RamGB = 8 }
        $script:Phases[10] | Should -Be $Export
        $script:Phases[11] | Should -Be $Import
        $script:ExitCode | Should -Be $Exit
        $script:Exported | Should -Be (Join-Path (Join-Path $MiosDistroDir 'artifacts') 'mios-wsl2.tar')
        $script:Imported | Should -Be $(if ($ExportFails) { $null } else { $script:Exported })
    }
}

Describe '-BootstrapOnly' {
    BeforeAll {
        $script:Ast = Read-Source $script:Builder
        $top = $script:Ast.EndBlock.Statements
        # The parameters, the statements that settle the switch, and the phase heading that reads it.
        $override = @($top | Where-Object { $_ -is [Management.Automation.Language.IfStatementAst] -and $_.Extent.Text -match '^if[^{]+\{\s*\$BootstrapOnly = ' })
        $settled = @($top | Where-Object { $_.Extent.Text -match '^\$(script:BootstrapOnly|_phaseSection) = ' })
        $override.Count | Should -Be 1
        $settled.Count | Should -Be 2
        $script:Settle = [scriptblock]::Create((@($script:Ast.ParamBlock.Extent.Text, $override[0].Extent.Text) + $settled.Extent.Text +
            (Read-Function $script:Ast 'Start-Phase') + @'
$script:DashboardMode = 'log'; $script:TotalPhases = 14
$script:PhStat = @(0) * 14; $script:PhStart = @($null) * 14; $script:PhaseNames = @('name') * 14
$shown = New-Object System.Collections.Generic.List[string]
function Write-Host($Object) { $shown.Add([string]$Object) }
Start-Phase 3
[pscustomobject]@{ Only = [bool]$BootstrapOnly; Script = $script:BootstrapOnly; Section = $_phaseSection; Heading = $shown[-1] }
'@) -join "`n")
        # Assignments that switch it on whatever was asked.
        function Get-Forced($Ast) {
            $Ast.FindAll({ param($n) $n -is [Management.Automation.Language.AssignmentStatementAst] -and
                $n.Left.Extent.Text -match '^\$(script:)?BootstrapOnly$' -and $n.Right.Extent.Text -eq '$true' }, $true)
        }
    }

    It 'with <Asked> is <Only>' -ForEach @(
        @{ Asked = 'no switch'; Switches = @{}; Only = $false }
        @{ Asked = '-BootstrapOnly'; Switches = @{ BootstrapOnly = $true }; Only = $true }
        @{ Asked = '-BootstrapOnly -FullBuild'; Switches = @{ BootstrapOnly = $true; FullBuild = $true }; Only = $false }
        @{ Asked = '-BootstrapOnly -BuildOnly'; Switches = @{ BootstrapOnly = $true; BuildOnly = $true }; Only = $false }
        @{ Asked = '-BootstrapOnly -DeployPipeline'; Switches = @{ BootstrapOnly = $true; DeployPipeline = $true }; Only = $false }
    ) {
        $got = & $script:Settle @Switches
        $got.Only | Should -Be $Only
        $got.Script | Should -Be $Only
        $got.Section | Should -Be $(if ($Only) { 'install_phases.bootstrap' } else { 'install_phases.full' })
        $got.Heading | Should -Match $(if ($Only) { '>> Phase 3 -- name$' } else { '>> Phase 3/13 -- name$' })
    }

    It 'is never switched on by the script itself' {
        @(Get-Forced $script:Ast).Count | Should -Be 0
        $planted = [Management.Automation.Language.Parser]::ParseInput('$BootstrapOnly = $true; if ($x) { $script:BootstrapOnly = $true }', [ref]$null, [ref]$null)
        @(Get-Forced $planted).Count | Should -Be 2
    }

    It 'returns before the build and the deployment' {
        $stop = @($script:Ast.FindAll({ param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Clauses[0].Item1.Extent.Text -eq '$BootstrapOnly' -and
            $n.Clauses[0].Item2.Statements[-1] -is [Management.Automation.Language.ReturnStatementAst] }, $true))
        $stop.Count | Should -Be 1
        $later = @($script:Ast.FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] -and $n.GetCommandName() -in 'Invoke-WslBuild', 'Invoke-DeployPipeline' }, $true))
        $later.GetCommandName() | Sort-Object -Unique | Should -Be @('Invoke-DeployPipeline', 'Invoke-WslBuild')
        foreach ($call in $later) { $call.Extent.StartOffset | Should -BeGreaterThan $stop[0].Extent.EndOffset }
    }
}

Describe 'mios-install.ps1 target and elevated relaunch' {
    BeforeAll {
        $script:Installer = Join-Path $Repo 'installation/mios-install.ps1'
        $ast = Read-Source $script:Installer
        . ([scriptblock]::Create((Read-Function $ast 'Get-MiosElevateArgs')))
        # A script with the parameters of the installer that prints what they hold.
        $script:Child = Join-Path $TestDrive 'child.ps1'
        Set-Content -LiteralPath $script:Child -Encoding UTF8 -Value ('[CmdletBinding()]' + $ast.ParamBlock.Extent.Text +
            "`n@{ Target = `$Target; Type = `$Type; DryRun = [bool]`$DryRun; Unattended = [bool]`$Unattended; Passthrough = `$Passthrough } | ConvertTo-Json -Compress")
        # Passed on without a name, so every named position is taken first.
        $script:Asked = [ordered]@{ Target = 'wsl'; Type = 'oci'; Stage = 's'; DriveLetter = 'D'; MinDiskGB = 1; SimulatedDiskSizeGB = 1
            SimulatedFreeSpaceGB = 1; ArchivePath = 'a'; DryRun = [switch]$false; Unattended = [switch]$true }
    }

    It 'plans <Name> as an elevated WSL import of the archive' -ForEach @(@{ Name = 'wsl' }, @{ Name = 'import' }) {
        $got = & $script:Installer -Target $Name -DryRun -Unattended -Passthrough 'rootfs archive.tar' 6>$null
        $got.NeedsAdmin | Should -BeTrue
        $got.Plan.NeedsAdmin | Should -BeTrue
        $got.Plan.Exe | Should -Be (Join-Path $Repo 'build-mios.ps1')
        $got.Plan.Args | Should -Be @('-ImportWsl', '-Unattended', 'rootfs archive.tar')
        ($got.ElevateArgs -join '|') | Should -Match "-Target\|$Name(\||$)"
    }

    It 'keeps names, switches that are on and every passed value' {
        $got = Get-MiosElevateArgs -Target 'wsl' -BoundParameters @{ Target = 'wsl'; Force = [switch]$true; Unattended = $true; DryRun = $false
            Extract = [switch]$false; Passthrough = @('--custom-flag', 'value with spaces', '--port=8080', 'C:\Program Files\MiOS\rootfs archive.tar') }
        foreach ($want in '-Force', '-Unattended', '--custom-flag', 'value with spaces', '--port=8080', 'C:\Program Files\MiOS\rootfs archive.tar') { $got | Should -Contain $want }
        foreach ($not in '-DryRun', '-Extract', '-Passthrough') { $got | Should -Not -Contain $not }
        $got[$got.IndexOf('-Target') + 1] | Should -Be 'wsl'
        $got.Count | Should -Be 8
    }

    It 'adds the target <Chosen> that was chosen in the menu' -ForEach @(@{ Chosen = 'import' }, @{ Chosen = 'flash' }) {
        $got = Get-MiosElevateArgs -BoundParameters @{ Force = [switch]$true } -Target $Chosen
        $got | Should -Be @('-Target', $Chosen, '-Force')
    }

    It 'the relaunched process binds the same parameters' {
        $bound = @{} + $script:Asked
        $bound.Passthrough = @('C:\Program Files\MiOS\export.tar', '--custom-flag', 'value with spaces')
        $again = Get-MiosElevateArgs -BoundParameters $bound -Target 'wsl'
        $got = & $Shell -NoProfile -File $script:Child @again | ConvertFrom-Json
        $got.Target | Should -Be 'wsl'
        $got.Type | Should -Be 'oci'
        $got.DryRun | Should -BeFalse
        $got.Unattended | Should -BeTrue
        $got.Passthrough | Should -Be $bound.Passthrough
    }

    It 'the values without their names would lose the switch' {
        $values = @($script:Asked.Values | ForEach-Object { [string]$_ })
        $got = & $Shell -NoProfile -File $script:Child @values | ConvertFrom-Json
        $got.Unattended | Should -BeFalse
        $got.Passthrough | Should -Contain 'True'
    }
}

Describe 'MiOS-Field.ps1 import verbs' {
    BeforeAll {
        # The bootstrap checkout has no automation/lib/MiOS.Toml.psm1, which installation/mios-common.ps1 loads: it comes from this one.
        foreach ($part in 'field/lib', 'installation', 'automation/lib') { New-Item -ItemType Directory -Force -Path (Join-Path $TestDrive $part) | Out-Null }
        foreach ($name in 'field/MiOS-Field.ps1', 'field/lib/MiOS-Field.psm1', 'installation/mios-common.ps1', 'installation/mios-install.ps1') {
            Copy-Item -LiteralPath (Join-Path $env:MIOS_BOOTSTRAP_ROOT $name) -Destination (Join-Path $TestDrive $name)
        }
        Copy-Item -LiteralPath (Join-Path $Repo 'automation/lib/MiOS.Toml.psm1') -Destination (Join-Path $TestDrive 'automation/lib')
    }
    It 'hands <Verb> and its arguments to the installer' -ForEach @(@{ Verb = 'wsl' }, @{ Verb = 'import' }) {
        $field = (Join-Path $TestDrive 'field/MiOS-Field.ps1').Replace("'", "''")
        $out = & $Shell -NoProfile -Command ("function global:pwsh.exe { 'RUN ' + (`$args -join '|') }; & '$field' -NoElevate $Verb 'C:\Program Files\mios.tar' '--flag'")
        $run = @($out | Where-Object { $_ -like 'RUN *' })
        $run.Count | Should -Be 1
        $run[0] | Should -Match ('mios-install\.ps1\|-Target\|' + $Verb + '\|C:\\Program Files\\mios\.tar\|--flag$')
    }
}
