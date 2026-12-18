#!/usr/bin/env pwsh
# AI-hint: PowerShell twin of mios-env-snapshot: dot-sources automation/lib/globals.ps1 and prints every $script:MIOS_* it defines as one escaped KEY=value per line, byte-sorted, in the exact format of reference/env-baseline.txt, so the Windows plane can be diffed against the resolved SSOT.
# AI-related: usr/libexec/mios/mios-env-snapshot, automation/lib/globals.ps1, usr/share/mios/reference/env-baseline.txt, automation/98-drift-checks.sh
# AI-functions: Format-MiosSnapshotValue
#
# globals.ps1 is a strict subset of the resolved environment, so the output is
# a subset of env-baseline.txt; check_ps_env_parity diffs the shared keys.
# Usage: pwsh -NoProfile -File mios-env-snapshot.ps1 [-Globals <path>]
param([string]$Globals = '')
$ErrorActionPreference = 'Stop'
if (-not $Globals) {
    $Globals = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../automation/lib/globals.ps1'))
}
if (-not (Test-Path -LiteralPath $Globals)) { [Console]::Error.WriteLine("[mios-env-snapshot.ps1] ERROR: $Globals not found"); exit 2 }

function Format-MiosSnapshotValue([object]$Value) {
    $s = if ($Value -is [bool]) { if ($Value) { 'true' } else { 'false' } }
         elseif ($Value -is [array]) { ($Value | ForEach-Object { "$_" }) -join ' ' }
         else { [string]$Value }
    # Same reversible escape as the native twin: backslash first, then newline.
    return ($s.Replace('\', '\\').Replace("`r", '').Replace("`n", '\n'))
}

. $Globals

$rows = foreach ($v in (Get-Variable -Scope Script -Name 'MIOS_*' -ErrorAction SilentlyContinue)) {
    if ($null -eq $v.Value) { continue }
    '{0}={1}' -f $v.Name, (Format-MiosSnapshotValue $v.Value)
}
$sorted = [string[]]@($rows)
[Array]::Sort($sorted, [StringComparer]::Ordinal)
$out = [Console]::Out
foreach ($line in $sorted) { $out.Write($line + "`n") }
