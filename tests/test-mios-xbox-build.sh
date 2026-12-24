#!/usr/bin/env bash
# AI-hint: Tests the PowerShell half of the MiOS-Xbox build (every script parses, the servicing script reads only the spec, the worker job frees its scratch and refuses stale or partial output) and that probe.py asks for the layered SSOT (the recorded fixture only on request), takes no credential from the environment and passes no silent guest. The Rust half is in tools/native/mios-install/src/xbox.
# AI-related: usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1, usr/share/mios/windows/build/New-MiOSXboxImage.ps1, tools/native/mios-install/src/xbox/probe.rs, tools/lib/native.sh
# usage: tests/test-mios-xbox-build.sh   (exit 77: pwsh is not installed)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v pwsh >/dev/null || { echo "SKIP: pwsh is not installed; the worker job is not tested" >&2; exit 77; }
T="$(mktemp -d -t mios-xbox-build.XXXXXX)"
trap 'rm -rf -- "$T"' EXIT

# ---- probe.py, over this checkout and a user layer of the test ----
cat "$ROOT/tests/fixtures/mios-xbox/fixture-identity.toml" >"$T/user.toml"
sed -i 's/^username = .*/username = "ssot-rendered"/' "$T/user.toml"
export HOME="$T" MIOS_ROOT="$ROOT" MIOS_USER_TOML="$T/user.toml" MIOS_USER_TOML_D="$T/none"
# Without the program native.sh names the build command and this test fails.
run() { "$ROOT/tools/lib/native.sh" mios-install run "$@"; }
run probe.py request >"$T/live.json"
run probe.py request --fixture >"$T/fixture.json"

cat >"$T/test.ps1" <<'PS1'
param([string]$Root, [string]$Temp)
$ErrorActionPreference = 'Stop'
$script:bad = 0
function Check([string]$Name, [bool]$Ok, $Seen = '') {
    if ($Ok) { "ok   - $Name" } else { $script:bad++; "FAIL - $Name  $Seen" }
}
function Read-Json([string]$Path) { Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json -AsHashtable }

$fixture = (Read-Json "$Root/tests/fixtures/mios-xbox/xbox-spec.fixture.json").users.desktop.name
$asked = (Read-Json "$Temp/live.json").desktop_user
Check 'probe.py asks for the layered SSOT' ($asked -eq 'ssot-rendered' -and $asked -ne $fixture) $asked
$asked = (Read-Json "$Temp/fixture.json").desktop_user
Check 'probe.py --fixture asks for the recorded spec' ($asked -eq $fixture) $asked

# A guest that answers is asked with the build's own passwords, whatever the environment holds; one that does not never passes.
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
$env:MIOS_WINRM_USER = 'env-user'; $env:MIOS_WINRM_PASSWORD = 'env-not-ssot'
function Invoke-Probe {
    $said = & "$Root/tools/lib/native.sh" mios-install run probe.py run --endpoint "http://127.0.0.1:$port/wsman" 2>&1
    "$LASTEXITCODE $said"
}
$said = Invoke-Probe
Check 'probe.py takes no credential from the environment' ($said.StartsWith('2 ') -and $said.Contains('one-off') -and -not $said.Contains('env-')) $said
$listener.Stop()
$said = Invoke-Probe
Check 'probe.py fails closed when nothing answers' ($said.StartsWith('2 ') -and $said.Contains('UNREACHABLE') -and -not $said.Contains(' -> CONFORMING')) $said

$build = "$Root/usr/share/mios/windows/build"
foreach ($name in 'New-MiOSXboxImage', 'MiOS-Xbox-Worker', 'MiOS-Xbox.Provision', 'MiOS-Xbox-Capture') {
    $errors = $null
    [void][Management.Automation.Language.Parser]::ParseFile("$build/$name.ps1", [ref]$null, [ref]$errors)
    Check "$name.ps1 parses" (-not $errors.Count) ($errors | Select-Object -First 1)
}

$servicing = Get-Content -Raw -LiteralPath "$build/New-MiOSXboxImage.ps1"
foreach ($legacy in '<unattend', 'LabConfig', 'ForceUnsigned', '<TimeZone>UTC', 'MIOS_AI_ENDPOINT', 'net user Administrator',
    'TaskbarAl', 'SearchboxTaskbarMode', 'mios-wallpaper.jpg', 'MiOS Operator') {
    Check "servicing has no $legacy" (-not $servicing.Contains($legacy))
}
foreach ($rule in "projection -ne 'guest'", 'refusing a credential-bearing spec', 'Get-AuthenticodeSignature',
    'deny_display_providers', 'layout_assets', 'xbox-registry.reg', 'EditionId', 'throw',
    'Move-Item -LiteralPath $wim -Destination $mediaWim') {
    Check "servicing has $rule" ($servicing.Contains($rule))
}
Check 'servicing moves its image, never copies it' ($servicing -cnotmatch 'Copy-Item -LiteralPath \$wim\b')

# ---- the worker job, with stand-ins for the Windows programs, the converter and the servicing script ----
function robocopy.exe {
    $src, $dst = $args[0], $args[1]
    New-Item -ItemType Directory -Force -Path $dst | Out-Null
    Get-ChildItem -LiteralPath $src -Force | Copy-Item -Destination $dst -Recurse -Force
    if ($args -contains '/MOV') { Get-ChildItem -LiteralPath $src -File -Recurse | Remove-Item -Force }
    $global:LASTEXITCODE = 1
}
function Start-Process {
    param($FilePath, $ArgumentList, $WorkingDirectory, [switch]$Wait, [switch]$PassThru, $WindowStyle,
        $RedirectStandardOutput, $RedirectStandardError)
    if ($RedirectStandardOutput) { Set-Content -LiteralPath $RedirectStandardOutput -Value 'converter stdout fixture' }
    if ($RedirectStandardError) { Set-Content -LiteralPath $RedirectStandardError -Value 'converter stderr fixture' }
    $media = Join-Path $WorkingDirectory 'ISOFOLDER/sources'
    New-Item -ItemType Directory -Force -Path $media | Out-Null
    Set-Content -LiteralPath "$media/install.wim" -Value 'wim'
    [pscustomobject]@{ ExitCode = $(if ($global:fault -eq 'converter') { 9 } else { 0 }) }
}
function Optimize-Volume { param($DriveLetter, [switch]$ReTrim) if ($ReTrim) { $global:trims++ } }
$servicingStub = @'
param($SpecPath, $MediaDir, $PayloadDir, $DriversDir, $StartAssetsDir, $WorkDir, $OutIso, $ResultPath, $IsoLabel, $FodDir, $OscdimgPath)
$global:seen = @{
    uup = Test-Path -LiteralPath (Join-Path (Split-Path -Parent $MediaDir) 'UUPs')
    media = Test-Path -LiteralPath (Join-Path $MediaDir 'sources/install.wim')
}
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
Set-Content -LiteralPath (Join-Path $WorkDir 'install.wim') -Value 'serviced'
if ($global:fault -eq 'servicing') { throw 'servicing failed (stub)' }
Set-Content -LiteralPath $OutIso -Value 'iso'
Set-Content -LiteralPath $ResultPath -Value '{"status":"done"}'
'@

# Runs the job below a new root; the root, its status, and what is left. $global:seen: what servicing found, if it ran.
function Invoke-Job([string]$Name, [string]$Script, [string]$Fault) {
    $at = "$Temp/$Name"
    foreach ($dir in 'converter', 'uup', 'payload', 'drivers', 'start-assets', 'fod') {
        New-Item -ItemType Directory -Force -Path "$at/job/$dir" | Out-Null
    }
    Set-Content -LiteralPath "$at/job/converter/convert-UUP.cmd" -Value 'rem converter'
    Set-Content -LiteralPath "$at/job/uup/professional_en-us.esd" -Value 'esd'
    Set-Content -LiteralPath "$at/job/xbox-spec.json" -Value '{}'
    @{ schema = 'mios-xbox-job/1'; converter_entry = 'convert-UUP.cmd'; iso_name = 'MiOS-Xbox.iso'; iso_label = 'MIOS_XBOX' } |
        ConvertTo-Json | Set-Content -LiteralPath "$at/job/job.json"
    Set-Content -LiteralPath "$at/job/New-MiOSXboxImage.ps1" -Value $servicingStub
    Set-Content -LiteralPath "$at/job/MiOS-Xbox-Worker.ps1" -Value $Script
    if ($Fault -eq 'stale') {
        New-Item -ItemType Directory -Path "$at/out" | Out-Null
        Set-Content -NoNewline -LiteralPath "$at/out/MiOS-Xbox.iso" -Value 'previous-iso'
        Set-Content -NoNewline -LiteralPath "$at/out/result.json" -Value '{"status":"done"}'
    }
    $global:fault = $Fault; $global:trims = 0; $global:seen = $null
    & "$at/job/MiOS-Xbox-Worker.ps1" -Root $at
    $status = Read-Json "$at/out/status.json"
    @{
        out = "$at/out"; ended = "$($status.stage):$($status.status)"; error = $status.error
        scratch = Test-Path -LiteralPath "$at/work"; iso = Test-Path -LiteralPath "$at/out/MiOS-Xbox.iso"
    }
}
function Test-Log($Job) {
    (Get-Content -Raw "$($Job.out)/converter.stdout.log").Contains('stdout fixture') -and
    (Get-Content -Raw "$($Job.out)/converter.stderr.log").Contains('stderr fixture')
}
$worker = Get-Content -Raw -LiteralPath "$build/MiOS-Xbox-Worker.ps1"

$job = Invoke-Job 'good' $worker ''
Check 'a good job ends done with its ISO' ($job.ended -eq 'done:done' -and $job.iso) $job.error
Check 'servicing never shares the disk with the UUP set' ($global:seen.media -and -not $global:seen.uup)
Check 'the scratch is gone and the volume trimmed before done' (-not $job.scratch -and $global:trims)
Check 'the converter logs are kept' (Test-Log $job)

$job = Invoke-Job 'servicing' $worker 'servicing'
Check 'a failed servicing is reported' ($job.ended -eq 'service:failed' -and $job.error.Contains('servicing failed (stub)')) $job.ended
Check 'and keeps its scratch' ($job.scratch -and -not $global:trims)

$job = Invoke-Job 'converter' $worker 'converter'
Check 'a failed converter is reported' ($job.ended -eq 'convert:failed' -and $job.error.Contains('UUP converter failed (exit 9')) $job.ended
Check 'and its partial media is not serviced' ($null -eq $global:seen -and -not $job.iso)
Check 'and keeps its scratch and logs' ($job.scratch -and -not $global:trims -and (Test-Log $job))

$job = Invoke-Job 'stale' $worker 'stale'
Check 'an earlier ISO is refused' ($job.ended -eq 'start:failed' -and $job.error.Contains('refusing to reuse an earlier build')) $job.ended
$kept = (Get-Content -Raw "$($job.out)/MiOS-Xbox.iso") -eq 'previous-iso' -and (Read-Json "$($job.out)/result.json").status -eq 'done'
Check 'and left as it was' ($kept -and $null -eq $global:seen -and -not $global:trims)

# Negative control: without the cleanup lines the same checks see the UUP set, the scratch and no trim.
$cleanup = '(?m)^\s*(try \{ Remove-Item -LiteralPath \$uups |Remove-Item -LiteralPath \$work |Optimize-Volume )[^\n]*\n'
Check 'the job has its three cleanup lines' ([regex]::Matches($worker, $cleanup).Count -eq 3)
$job = Invoke-Job 'planted' ($worker -replace $cleanup, "`n") ''
Check 'a job without them is seen' ($job.ended -eq 'done:done' -and $global:seen.uup -and $job.scratch -and -not $global:trims) $job.error

if ($script:bad) { "$($script:bad) check(s) failed"; exit 1 }
PS1
pwsh -NoProfile -NonInteractive -File "$T/test.ps1" -Root "$ROOT" -Temp "$T"
