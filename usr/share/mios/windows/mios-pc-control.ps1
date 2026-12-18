# AI-hint: Thin shim: forwards to the compiled mios-pc-control.exe (Win32 input, window ops, UIA read-back). All logic lives in tools/native/mios-pc-control.
# AI-doc: usr/share/doc/mios/manual/windows.md
# AI-related: tools/native/mios-pc-control, usr/libexec/mios/mios-pc-control, usr/share/mios/windows/mios-uia-dump.ps1
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true, Position=0)][string]$Action,
    [switch]$Json,
    [Parameter(ValueFromRemainingArguments=$true)][string[]]$Args
)
$exe = Join-Path $PSScriptRoot 'mios-pc-control.exe'
if (-not (Test-Path -LiteralPath $exe)) {
    [Console]::Error.WriteLine("mios-pc-control.ps1: missing $exe (install the native binaries)")
    exit 1
}
$fwd = @($Action)
if ($Json) { $fwd += '-Json' }
if ($Args) { $fwd += $Args }
& $exe @fwd
exit $LASTEXITCODE
