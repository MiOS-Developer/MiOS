# AI-hint: Registers a scheduled task to boot the podman-MiOS-DEV WSL distro at interactive logon, ensuring WSLg/msrdc binds Linux GUI windows to the use...
# AI-doc: usr/share/doc/mios/manual/windows.md

param(
    [string]$Distro   = '',
    [string]$TaskName = 'MiOS-WSL-Session'
)

if (-not $Distro) {
    if (Get-Command Resolve-MiosDistro -ErrorAction SilentlyContinue) { $Distro = Resolve-MiosDistro }
    else { $Distro = 'podman-MiOS-DEV' }
}

$toolExe   = Join-Path $PSScriptRoot 'MiosServiceTool.exe'
$wslExe    = Join-Path $env:SystemRoot 'System32\wsl.exe'
$psExe     = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$inner     = "& '$wslExe' -d $Distro -- /bin/true"
$action    = New-ScheduledTaskAction -Execute $toolExe `
    -Argument "-Run `"$psExe`" -NoProfile -ExecutionPolicy Bypass -Command `"$inner`""
$account   = [Security.Principal.WindowsIdentity]::GetCurrent().Name
# At the calling account's own logon, in its desktop session. Never SYSTEM at startup: WSL runs WSLg's window client
# (msrdc.exe) in the session that starts the guest, and from session 0 no Linux window reaches the screen.
$trigger   = New-ScheduledTaskTrigger -AtLogOn -User $account
$principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel Limited
$settings  = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries `
                -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 5) `
                -MultipleInstances IgnoreNew
$desc      = "Starts the MiOS WSL VM at $account's logon, in that desktop session, so Linux windows (WSLg) reach the screen."

Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
    -Principal $principal -Settings $settings -Description $desc -Force | Out-Null

$t = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
if ($t) {
    Write-Host ("OK: {0} state={1} runAs={2}({3}) action='{4} {5}'" -f `
        $t.TaskName, $t.State, $t.Principal.UserId, $t.Principal.LogonType, `
        $t.Actions[0].Execute, $t.Actions[0].Arguments)
} else {
    Write-Error "Registration failed: task '$TaskName' not found after Register-ScheduledTask"
    exit 1
}
