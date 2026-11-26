# AI-hint: Per-user interactive CMD startup reuses the native SSOT terminal route.
# AI-related: mios-native-client-setup.ps1, mios-launch, terminal.sessions.selector.
[CmdletBinding()]
param([Parameter(Mandatory=$true)][string]$BinDirectory)
$ErrorActionPreference = 'Stop'
$clink = @((Join-Path ${env:ProgramFiles(x86)} 'clink\clink_x64.exe'),(Join-Path $env:ProgramFiles 'clink\clink_x64.exe')) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $clink) {
    Write-Warning 'MiOS CMD startup awaits the configured Clink package; native terminal profiles remain available.'
    return
}
$launcher = Join-Path $BinDirectory 'mios-launch.exe'
if (-not (Test-Path -LiteralPath $launcher)) { throw "MiOS native launcher is absent: $launcher" }
$state = Join-Path $env:LOCALAPPDATA 'clink'
[IO.Directory]::CreateDirectory($state) | Out-Null
$lua = @'
-- MiOS only enters the SSOT session selector when CMD asks for interactive input.
-- cmd /c never reaches onbeginedit; cmd /d skips Clink AutoRun entirely.
local launched = false
local launcher = __LAUNCHER__
clink.onbeginedit(function()
    if launched then return end
    launched = true
    if os.getenv("MIOS_HOST_TMUX") or os.getenv("TMUX") or os.getenv("CLINK_NOAUTORUN") or os.getenv("MIOS_SKIP_MOTD") then return end
    local prior = os.getenv("CLINK_NOAUTORUN")
    os.setenv("CLINK_NOAUTORUN", "1")
    os.execute('call "' .. launcher .. '" --host-terminal')
    os.setenv("CLINK_NOAUTORUN", prior)
end)
'@
$lua = $lua.Replace('__LAUNCHER__', ($launcher | ConvertTo-Json -Compress))
$luaPath = Join-Path $state 'mios-selector.lua'
if (-not (Test-Path -LiteralPath $luaPath) -or [IO.File]::ReadAllText($luaPath) -ne $lua) { [IO.File]::WriteAllText($luaPath,$lua,[Text.UTF8Encoding]::new($false)) }
$registryPath = 'HKCU:\Software\Microsoft\Command Processor'
$current = [string](Get-ItemProperty -LiteralPath $registryPath -Name AutoRun -ErrorAction SilentlyContinue).AutoRun
if ($current -notmatch '(?i)clink(?:\.bat|_x64\.exe).*inject') {
    & $clink autorun install
    if ($LASTEXITCODE -ne 0) { throw 'MiOS could not register per-user Clink startup.' }
}
