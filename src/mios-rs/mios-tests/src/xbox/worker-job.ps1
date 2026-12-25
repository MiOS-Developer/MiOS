# AI-hint: Runs the Xbox image worker job with stand-ins for robocopy, the UUP converter, the servicing script and the volume. Fixture of the Rust row "the worker job".
# AI-related: src/mios-rs/mios-tests/src/xbox.rs, usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1
param([string]$Worker, [string]$Temp)
$ErrorActionPreference = 'Stop'
$count = 0; $bad = 0
function robocopy.exe {
    $src, $dst = $args[0], $args[1]
    New-Item -ItemType Directory -Force -Path $dst | Out-Null
    Get-ChildItem -LiteralPath $src -Force | Copy-Item -Destination $dst -Recurse -Force
    if ($args -contains '/MOV') { Get-ChildItem -LiteralPath $src -File -Recurse | Remove-Item -Force }
    $global:LASTEXITCODE = 1
}
function Start-Process {
    param($FilePath, $ArgumentList, $WorkingDirectory, [switch]$Wait, [switch]$PassThru, $WindowStyle, $RedirectStandardOutput, $RedirectStandardError)
    if ($RedirectStandardOutput) { Set-Content -LiteralPath $RedirectStandardOutput 'stdout fixture' }
    if ($RedirectStandardError) { Set-Content -LiteralPath $RedirectStandardError 'stderr fixture' }
    New-Item -ItemType Directory -Force -Path "$WorkingDirectory/ISOFOLDER/sources" | Out-Null
    Set-Content -LiteralPath "$WorkingDirectory/ISOFOLDER/sources/install.wim" 'wim'
    [pscustomobject]@{ ExitCode = $(if ($global:fault -eq 'converter') { 9 } else { 0 }) }
}
function Optimize-Volume { param($DriveLetter, [switch]$ReTrim) if ($ReTrim) { $global:trims++ } }
$servicing = @'
param($SpecPath, $MediaDir, $PayloadDir, $DriversDir, $StartAssetsDir, $WorkDir, $OutIso, $ResultPath, $IsoLabel, $FodDir, $OscdimgPath)
$global:seen = "media=$(Test-Path -LiteralPath "$MediaDir/sources/install.wim") uup=$(Test-Path -LiteralPath "$(Split-Path -Parent $MediaDir)/UUPs")"
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
Set-Content -LiteralPath "$WorkDir/install.wim" 'serviced'
if ($global:fault -eq 'servicing') { throw 'servicing failed (stub)' }
Set-Content -LiteralPath $OutIso 'iso'
Set-Content -LiteralPath $ResultPath '{"status":"done"}'
'@

# Runs the job in a new root and compares how it ended, what servicing saw, and what is left.
function Test-Job([string]$Fault, [string]$Script, [string]$Ended, [string]$Why, [string]$Seen, [string]$Left) {
    $at = "$Temp/job-$Fault"
    foreach ($dir in 'converter', 'uup', 'payload', 'drivers', 'start-assets', 'fod') { New-Item -ItemType Directory -Force -Path "$at/job/$dir" | Out-Null }
    foreach ($file in @{
        'converter/convert-UUP.cmd' = 'rem'; 'uup/professional_en-us.esd' = 'esd'; 'xbox-spec.json' = '{}'
        'New-MiOSXboxImage.ps1' = $servicing; 'MiOS-Xbox-Worker.ps1' = $Script
        'job.json' = '{"schema":"mios-xbox-job/1","converter_entry":"convert-UUP.cmd","iso_name":"MiOS-Xbox.iso","iso_label":"MIOS_XBOX"}'
    }.GetEnumerator()) { Set-Content -LiteralPath "$at/job/$($file.Key)" $file.Value }
    if ($Fault -eq 'stale') {
        New-Item -ItemType Directory -Path "$at/out" | Out-Null
        Set-Content -LiteralPath "$at/out/MiOS-Xbox.iso" 'previous'
        Set-Content -LiteralPath "$at/out/result.json" '{"status":"done"}'
    }
    $global:fault = $Fault; $global:trims = 0; $global:seen = ''
    & "$at/job/MiOS-Xbox-Worker.ps1" -Root $at | Out-Null
    $status = Get-Content -Raw "$at/out/status.json" | ConvertFrom-Json
    $iso = Get-Content -LiteralPath "$at/out/MiOS-Xbox.iso" -ErrorAction Ignore
    $logs = "$(Get-Content "$at/out/converter.std*.log" -ErrorAction Ignore)" -ceq 'stderr fixture stdout fixture'
    $got = "$($status.stage):$($status.status)|$seen|scratch=$(Test-Path "$at/work") trimmed=$($trims -gt 0) iso=$iso logs=$logs"
    $script:count++
    if ($got -cne "$Ended|$Seen|$Left" -or -not "$($status.error)".Contains($Why)) { $script:bad++; "FAIL job '$Fault': $got  $($status.error)" }
    if ($Fault -eq 'stale' -and (Get-Content -Raw "$at/out/result.json") -notmatch 'done') { $script:bad++; 'FAIL the earlier result changed' }
}
$text = Get-Content -Raw -LiteralPath $Worker
Test-Job '' $text 'done:done' '' 'media=True uup=False' 'scratch=False trimmed=True iso=iso logs=True'
Test-Job 'servicing' $text 'service:failed' 'servicing failed (stub)' 'media=True uup=False' 'scratch=True trimmed=False iso= logs=True'
Test-Job 'converter' $text 'convert:failed' 'UUP converter failed (exit 9' '' 'scratch=True trimmed=False iso= logs=True'
Test-Job 'stale' $text 'start:failed' 'refusing to reuse an earlier build' '' 'scratch=True trimmed=False iso=previous logs=False'
# Without its three cleanup lines the job is seen to keep the UUP set and the scratch.
$cleanup = '(?m)^\s*(try \{ Remove-Item -LiteralPath \$uups |Remove-Item -LiteralPath \$work |Optimize-Volume )[^\n]*\n'
if ([regex]::Matches($text, $cleanup).Count -ne 3) { $bad++; 'FAIL the job has not its three cleanup lines' }
Test-Job 'planted' ($text -replace $cleanup, "`n") 'done:done' '' 'media=True uup=True' 'scratch=True trimmed=False iso=iso logs=True'

"$count checks"
if ($bad) { exit 1 }
