# AI-hint: Thin shim: forwards to `mios-pc-control.exe dump` (UI Automation control-view tree as compact JSON).
# AI-related: tools/native/mios-pc-control, mios-launch, mios-oscontrol-server.ps1
[CmdletBinding()]
param(
    [switch]$ForegroundWindow = $true,
    [int]$ProcessId = 0,
    [int]$MaxDepth = 15
)
$exe = Join-Path $PSScriptRoot 'mios-pc-control.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    [Console]::Error.WriteLine("mios-uia-dump.ps1: missing $exe (install the native binaries)")
    exit 1
}
$fwd = @('dump', '-ProcessId', $ProcessId, '-MaxDepth', $MaxDepth)
if (-not $ForegroundWindow) { $fwd += '--desktop' }
& $exe @fwd
exit $LASTEXITCODE
